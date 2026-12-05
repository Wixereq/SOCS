use crate::{Choice, audio_mix::AudioInput, linux_dma, media::{AUDIO_RATE, Pixels, Sound}, settings::{self, Settings, Source}};
use anyhow::{Context, Result, bail, ensure};
use ashpd::desktop::{PersistMode, screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType}};
use ffmpeg_next::format::Pixel;
use futures_util::{FutureExt, StreamExt};
use pipewire::{self as pw, spa};
use spa::{param::{ParamType, audio::{AudioFormat, AudioInfoRaw}, format::{FormatProperties, MediaSubtype, MediaType}, video::{VideoFormat, VideoInfoRaw}}, pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value, serialize::PodSerializer}, utils::{Choice as SpaChoice, ChoiceEnum, ChoiceFlags, Direction, Id, SpaTypes}};
use std::{cell::{Cell, RefCell}, collections::HashMap, io::Cursor, rc::Rc, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, SyncSender}}, time::{Duration, Instant}};

const LOOP_WAIT: pw::loop_::Timeout = pw::loop_::Timeout::Finite(Duration::from_millis(100));

fn elapsed(epoch: Instant) -> i64 { epoch.elapsed().as_micros() as i64 }

pub(crate) fn sources(_source: Source) -> Result<Vec<Choice>> { Ok(Vec::new()) }

pub(crate) fn video(settings: &Settings, stop: &AtomicBool, prefer_dma: &AtomicBool, epoch: Instant,
                    output: SyncSender<Pixels>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    // The PipeWire loop polls and drops the portal's D-Bus signal stream between
    // block_on calls. zbus needs a Tokio handle for that stream's cleanup.
    let _runtime_guard = runtime.enter();
    let token_path = settings::config_dir()?.join(match settings.source {
        Source::Monitor => "monitor-token.json",
        Source::Window => "window-token.json",
    });
    let token: Option<String> = settings::read_json(&token_path).unwrap_or(None);
    let (portal, session) = runtime.block_on(async {
        // ashpd's default connection is process-wide. Its Tokio I/O stops when
        // the runtime that opened it shuts down, so each worker owns a connection.
        let portal = tokio::time::timeout(Duration::from_secs(8), async {
            let connection = zbus::Connection::session().await.context("Failed to connect to the desktop session bus")?;
            Screencast::with_connection(connection).await.context("Failed to open the desktop capture portal")
        }).await.context("Timed out connecting to the desktop capture portal")??;
        let session = tokio::time::timeout(Duration::from_secs(8), portal.create_session(Default::default()))
            .await.context("Timed out creating a desktop capture session")?
            .context("The desktop capture portal could not create a session")?;
        Ok::<_, anyhow::Error>((portal, session))
    })?;
    let result = (|| {
        let mut closed = Box::pin(runtime.block_on(session.receive_closed())?);
        let granted = runtime.block_on(async {
            tokio::select! {
                result = async {
                    let source = match settings.source { Source::Monitor => SourceType::Monitor, Source::Window => SourceType::Window };
                    let mut options = SelectSourcesOptions::default().set_sources(Some(source.into())).set_multiple(false);
                    if portal.version() >= 4 {
                        options = options.set_persist_mode(PersistMode::ExplicitlyRevoked).set_restore_token(token.as_deref());
                    }
                    if portal.available_cursor_modes().await?.contains(CursorMode::Embedded) {
                        options = options.set_cursor_mode(CursorMode::Embedded);
                    }
                    portal.select_sources(&session, options).await?.response()?;
                    let details = portal.start(&session, None, Default::default()).await?.response()?;
                    let node = details.streams().first().context("The portal returned no capture source")?.pipe_wire_node_id();
                    let fd = portal.open_pipe_wire_remote(&session, Default::default()).await?;
                    if let Err(error) = settings::write_json(&token_path, &details.restore_token()) {
                        eprintln!("Could not store the desktop capture restore token: {error:#}");
                    }
                    Ok::<_, anyhow::Error>((fd, node))
                } => result.map(Some),
                _ = closed.next() => bail!("The desktop closed the capture session"),
                _ = async {
                    while !stop.load(Ordering::Acquire) { tokio::time::sleep(Duration::from_millis(100)).await; }
                } => Ok(None)
            }
        })?;
        let Some((fd, node)) = granted else { return Ok(()) };
        let mut validate = || {
            ensure!(closed.next().now_or_never().is_none(), "The desktop closed the capture session");
            Ok(())
        };
        let mut video = VideoStream { fps: settings.fps, stop, prefer_dma, epoch, output, validate: &mut validate };
        let offer_dma = prefer_dma.load(Ordering::Acquire);
        match video.run(fd, node, offer_dma) {
            Err(error) if offer_dma && !stop.load(Ordering::Acquire) => {
                (video.validate)()?;
                prefer_dma.store(false, Ordering::Release);
                eprintln!("Retrying desktop capture with shared memory: {error:#}");
                let fd = runtime.block_on(portal.open_pipe_wire_remote(&session, Default::default()))?;
                video.run(fd, node, false)
            }
            result => result,
        }
    })();
    let _ = runtime.block_on(async { tokio::time::timeout(Duration::from_secs(2), session.close()).await });
    result
}

fn serialize_format(properties: Vec<Property>) -> Result<Vec<u8>> {
    serialize_pod(SpaTypes::ObjectParamFormat, ParamType::EnumFormat, properties)
}

fn serialize_pod(kind: SpaTypes, param: ParamType, properties: Vec<Property>) -> Result<Vec<u8>> {
    let object = Value::Object(Object {
        type_: kind.as_raw(),
        id: param.as_raw(),
        properties,
    });
    Ok(PodSerializer::serialize(Cursor::new(Vec::new()), &object)?.0.into_inner())
}

struct VideoStream<'a> {
    fps: u32,
    stop: &'a AtomicBool,
    prefer_dma: &'a AtomicBool,
    epoch: Instant,
    output: SyncSender<Pixels>,
    validate: &'a mut dyn FnMut() -> Result<()>,
}

impl VideoStream<'_> {
    fn run(&mut self, fd: std::os::fd::OwnedFd, node: u32, offer_dma: bool) -> Result<()> {
        pw::init();
        let mainloop = pw::main_loop::MainLoopBox::new(None)?;
        let context = pw::context::ContextBox::new(mainloop.loop_(), None)?;
        let core = context.connect_fd(fd, None)?;
        let stream = pw::stream::StreamBox::new(&core, "SOCS ScreenCast", pw::properties::properties! {
            "media.type" => "Video",
            "media.category" => "Capture",
            "media.role" => "Screen",
            "stream.dont-remix" => "true",
            "node.dont-reconnect" => "true",
        })?;
        let fps = self.fps;
        let epoch = self.epoch;
        let output = self.output.clone();
        let mut last_time = None;
        let ready = Rc::new(Cell::new(false));
        let ready_for_capture = ready.clone();
        let error = Rc::new(RefCell::new(None));
        let negotiate_error = error.clone();
        let capture_error = error.clone();
        let leases = Rc::new(RefCell::new(HashMap::new()));
        let removed = leases.clone();
        let capture_leases = leases.clone();
        let (release, releases) = mpsc::channel();
        let mut generation = 0u64;
        let _listener = stream.add_local_listener_with_user_data((VideoInfoRaw::new(), false))
            .param_changed(move |stream, (info, dma), id, pod| {
                if id != ParamType::Format.as_raw() { return; }
                let Some(pod) = pod else { return; };
                let result = (|| {
                    info.parse(pod)?;
                    *dma = pod.as_object()?.find_prop(Id(FormatProperties::VideoModifier.as_raw())).is_some();
                    let memory_types = if *dma { 1 << spa::sys::SPA_DATA_DmaBuf }
                        else { (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr) };
                    let values = serialize_pod(SpaTypes::ObjectParamBuffers, ParamType::Buffers, vec![
                        Property::new(spa::sys::SPA_PARAM_BUFFERS_dataType,
                            Value::Choice(ChoiceValue::Int(SpaChoice(ChoiceFlags::empty(), ChoiceEnum::Flags {
                                default: memory_types, flags: vec![memory_types],
                            })))),
                    ])?;
                    stream.update_params(&mut [Pod::from_bytes(&values).context("Invalid PipeWire buffer parameters")?])?;
                    Ok::<_, anyhow::Error>(())
                })();
                if let Err(failure) = result { *negotiate_error.borrow_mut() = Some(failure); }
            })
            .remove_buffer(move |_, _, buffer| { removed.borrow_mut().remove(&(buffer as usize)); })
            .process(move |stream, (info, dma)| {
                let time = elapsed(epoch);
                let frame_number = time * i64::from(fps) / 1_000_000;
                if last_time == Some(frame_number) || capture_error.borrow().is_some() {
                    drop(stream.dequeue_buffer());
                    return;
                }
                let size = info.size();
                if !(2..=16384).contains(&size.width) || !(2..=16384).contains(&size.height) {
                    drop(stream.dequeue_buffer());
                    return;
                }
                let pixel = match info.format() {
                    VideoFormat::BGRx => Pixel::BGRZ, VideoFormat::RGBx => Pixel::RGBZ,
                    VideoFormat::BGRA => Pixel::BGRA, VideoFormat::RGBA => Pixel::RGBA,
                    _ => { drop(stream.dequeue_buffer()); return; }
                };
                if *dma {
                    // PipeWire is the only thread allowed to return these leased buffers.
                    let buffer = unsafe { stream.dequeue_raw_buffer() };
                    if buffer.is_null() { return; }
                    generation = generation.wrapping_add(1);
                    let address = buffer as usize;
                    capture_leases.borrow_mut().insert(address, generation);
                    let lease = linux_dma::Release { address, generation, released: release.clone() };
                    let plane = (|| {
                        let data = unsafe {
                            let spa = (*buffer).buffer.as_ref().context("Missing SPA buffer")?;
                            ensure!(spa.n_datas == 1, "Unsupported DMA-BUF plane layout");
                            spa.datas.as_ref().context("Missing DMA-BUF data")?
                        };
                        ensure!(data.type_ == spa::sys::SPA_DATA_DmaBuf, "PipeWire supplied a non-DMA buffer");
                        // This data belongs to the dequeued buffer represented by the lease.
                        unsafe { linux_dma::Plane::from_pipewire(data, pixel, info.modifier(), lease, size.width, size.height) }
                    })();
                    match plane {
                        Ok(Some(plane)) => {
                            last_time = Some(frame_number);
                            ready_for_capture.set(true);
                            let _ = output.try_send(Pixels { width: size.width, height: size.height, stride: 0,
                                format: pixel, data: Vec::new(), timestamp_us: time, dma: Some(Arc::new(plane)) });
                        }
                        Ok(None) => {}
                        Err(failure) => *capture_error.borrow_mut() = Some(failure),
                    }
                    return;
                }
                let Some(mut buffer) = stream.dequeue_buffer() else { return; };
                let Some(data) = buffer.datas_mut().first_mut() else { return };
                let offset = data.chunk().offset() as usize;
                let row = size.width as usize * 4;
                let stride = data.chunk().stride().unsigned_abs() as usize;
                let needed = (size.height as usize - 1) * stride + row;
                if stride < row || needed > data.chunk().size() as usize || data.chunk().stride() < 0 { return; }
                let Some(bytes) = data.data().and_then(|bytes| bytes.get(offset..offset + needed)) else { return };
                last_time = Some(frame_number);
                ready_for_capture.set(true);
                let _ = output.try_send(Pixels { width: size.width, height: size.height, stride,
                    format: pixel, data: bytes.to_vec(), timestamp_us: time, dma: None });
            }).register()?;
        let format = |format: VideoFormat, dma| {
            let mut properties = vec![
                Property::new(FormatProperties::MediaType.as_raw(), Value::Id(Id(MediaType::Video.as_raw()))),
                Property::new(FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(MediaSubtype::Raw.as_raw()))),
                Property::new(FormatProperties::VideoFormat.as_raw(), Value::Id(Id(format.as_raw()))),
            ];
            if dma {
                properties.push(Property {
                    key: FormatProperties::VideoModifier.as_raw(),
                    flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
                    value: Value::Choice(ChoiceValue::Long(SpaChoice(ChoiceFlags::empty(), ChoiceEnum::Enum {
                        default: linux_dma::LINEAR as i64,
                        alternatives: vec![linux_dma::LINEAR as i64, linux_dma::IMPLICIT as i64],
                    }))),
                });
            }
            serialize_format(properties)
        };
        let mut formats = Vec::new();
        if offer_dma {
            for pixel in [VideoFormat::BGRx, VideoFormat::BGRA] { formats.push(format(pixel, true)?); }
        }
        for pixel in [VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBx, VideoFormat::RGBA] {
            formats.push(format(pixel, false)?);
        }
        let mut pods = formats.iter().filter_map(|bytes| Pod::from_bytes(bytes)).collect::<Vec<_>>();
        stream.connect(Direction::Input, Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut pods)?;
        let started = Instant::now();
        drive(mainloop.loop_(), &stream, self.stop, || {
            (self.validate)()?;
            for (address, generation) in releases.try_iter() {
                let valid = {
                    let mut active = leases.borrow_mut();
                    active.get(&address) == Some(&generation) && active.remove(&address).is_some()
                };
                if valid {
                    unsafe { stream.queue_raw_buffer(address as *mut pw::sys::pw_buffer) };
                }
            }
            if let Some(error) = error.borrow_mut().take() { return Err(error); }
            ensure!(!offer_dma || self.prefer_dma.load(Ordering::Acquire), "DMA-BUF import was rejected");
            ensure!(ready.get() || started.elapsed() < Duration::from_secs(8),
                "The screen capture stream delivered no usable video frames");
            Ok(())
        })
    }
}

fn drive(loop_: &pw::loop_::Loop, stream: &pw::stream::Stream, stop: &AtomicBool,
         mut validate: impl FnMut() -> Result<()>) -> Result<()> {
    let mut connected = false;
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        loop_.iterate(LOOP_WAIT);
        if stop.load(Ordering::Acquire) { break; }
        validate()?;
        match stream.state() {
            pw::stream::StreamState::Error(message) => bail!("PipeWire: {message}"),
            pw::stream::StreamState::Streaming => connected = true,
            pw::stream::StreamState::Unconnected if connected => bail!("The PipeWire capture source disconnected"),
            _ => {}
        }
        ensure!(connected || start.elapsed() < Duration::from_secs(8), "PipeWire could not connect to the capture source");
    }
    Ok(())
}

pub(crate) fn audio_targets() -> Result<Vec<Choice>> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopBox::new(None)?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)?;
    let core = context.connect(None)?;
    let registry = core.get_registry()?;
    let results = Rc::new(RefCell::new(Vec::new()));
    let results_clone = results.clone();
    let _registry = registry.add_listener_local().global(move |global| {
        let Some(properties) = &global.props else { return; };
        if properties.get("media.class") != Some("Stream/Output/Audio") { return; }
        if let (Some(serial), Some(label)) = (properties.get("object.serial"),
            properties.get("application.name").or_else(|| properties.get("node.description")))
        {
            if label != "SOCS" {
                let description = properties.get("media.name").filter(|name| *name != label);
                let label = description.map_or_else(|| label.to_owned(), |media| format!("{label} · {media}"));
                results_clone.borrow_mut().push(Choice { id: serial.to_owned(), label });
            }
        }
    }).register();
    let done = Rc::new(Cell::new(false));
    let done_clone = done.clone();
    let pending = core.sync(0)?;
    let _listener = core.add_listener_local().done(move |id, seq| {
        if id == pw::core::PW_ID_CORE && seq == pending { done_clone.set(true); }
    }).register();
    let start = Instant::now();
    while !done.get() && start.elapsed() < Duration::from_secs(2) { mainloop.loop_().iterate(LOOP_WAIT); }
    ensure!(done.get(), "PipeWire audio enumeration timed out");
    let mut choices = std::mem::take(&mut *results.borrow_mut());
    choices.sort_by(|first, second| first.label.cmp(&second.label));
    Ok(choices)
}

#[derive(Default)]
struct AudioLinks {
    selected_node: Option<u32>,
    links: HashMap<u32, (u32, u32)>,
}

impl AudioLinks {
    fn remove(&mut self, id: u32) {
        self.links.remove(&id);
        if self.selected_node == Some(id) {
            self.selected_node = None;
        }
    }

    fn verified(&self, capture_node: u32) -> bool {
        let Some(source) = self.selected_node else { return false };
        let mut incoming = self.links.values().filter(|(_, input)| *input == capture_node);
        incoming.next().is_some_and(|(output, _)| *output == source)
            && incoming.all(|(output, _)| *output == source)
    }
}

pub(crate) fn audio(settings: &Settings, input: AudioInput, target: Option<String>, stop: &AtomicBool,
                    epoch: Instant, output: SyncSender<Sound>) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopBox::new(None)?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)?;
    let core = context.connect(None)?;
    let mut properties = pw::properties::properties! {
        "application.name" => "SOCS",
        "media.type" => "Audio",
        "media.category" => "Capture",
        "media.role" => "Screen",
    };
    let target = if input == AudioInput::Microphone {
        None
    } else if settings.playback_source() == Source::Monitor {
        properties.insert("stream.capture.sink", "true");
        None
    } else {
        let target = target.context("Choose the captured application's audio stream")?;
        ensure!(target.parse::<u64>().is_ok(), "Invalid PipeWire application stream identifier");
        properties.insert("target.object", target.as_str());
        properties.insert("node.dont-fallback", "true");
        properties.insert("node.dont-reconnect", "true");
        properties.insert("node.dont-move", "true");
        Some(target)
    };
    let graph = Rc::new(RefCell::new(AudioLinks::default()));
    let registry = target.as_ref().map(|_| core.get_registry()).transpose()?;
    let _graph_listener = registry.as_ref().zip(target).map(|(registry, serial)| {
        let added = graph.clone();
        let removed = graph.clone();
        registry.add_listener_local()
            .global(move |global| {
                let Some(properties) = &global.props else { return };
                let mut graph = added.borrow_mut();
                if global.type_ == pw::types::ObjectType::Node
                    && properties.get("media.class") == Some("Stream/Output/Audio")
                    && properties.get("object.serial") == Some(serial.as_str())
                {
                    graph.selected_node = Some(global.id);
                }
                if global.type_ == pw::types::ObjectType::Link
                    && let (Some(output), Some(input)) = (properties.get("link.output.node"), properties.get("link.input.node"))
                    && let (Ok(output), Ok(input)) = (output.parse(), input.parse())
                {
                    graph.links.insert(global.id, (output, input));
                }
            })
            .global_remove(move |id| removed.borrow_mut().remove(id))
            .register()
    });
    let name = match input {
        AudioInput::Playback => "SOCS Replay Audio",
        AudioInput::Microphone => "SOCS Microphone",
    };
    let stream = pw::stream::StreamBox::new(&core, name, properties)?;
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(AUDIO_RATE);
    info.set_channels(2);
    let mut positions = [0; 64];
    positions[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    positions[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(positions);
    let values = serialize_format(info.into())?;
    let mut pods = [Pod::from_bytes(&values).context("Could not build the PipeWire audio format")?];
    let verify_graph = registry.is_some();
    let graph_for_capture = graph.clone();
    let was_verified = Rc::new(Cell::new(false));
    let verified_for_capture = was_verified.clone();
    let _listener = stream.add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            if verify_graph {
                if !graph_for_capture.borrow().verified(stream.node_id()) { return; }
                verified_for_capture.set(true);
            }
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let offset = data.chunk().offset() as usize;
            let size = data.chunk().size() as usize;
            let Some(bytes) = data.data().and_then(|bytes| bytes.get(offset..offset + size)) else { return };
            if bytes.len() < 8 { return; }
            let data: Vec<_> = bytes.chunks_exact(8).map(|samples| [
                f32::from_le_bytes(samples[..4].try_into().unwrap()),
                f32::from_le_bytes(samples[4..].try_into().unwrap()),
            ]).collect();
            let timestamp_us = elapsed(epoch) - data.len() as i64 * 1_000_000 / i64::from(AUDIO_RATE);
            let _ = output.try_send(Sound { data, timestamp_us });
        }).register()?;
    stream.connect(Direction::Input, None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut pods)?;
    let connected_at = Instant::now();
    drive(mainloop.loop_(), &stream, stop, || {
        if verify_graph && !graph.borrow().verified(stream.node_id()) {
            ensure!(!was_verified.get(), "The selected application audio link was lost. Select the app again.");
            ensure!(connected_at.elapsed() < Duration::from_secs(8),
                "Could not verify an audio link to the selected application stream");
        }
        Ok(())
    })
}

pub(crate) fn notify(message: &str) {
    let message = message.to_owned();
    std::thread::spawn(move || {
        let Ok(connection) = zbus::blocking::Connection::session() else { return };
        let Ok(proxy) = zbus::blocking::Proxy::new(&connection, "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications", "org.freedesktop.Notifications") else { return };
        let hints = std::collections::HashMap::<&str, zbus::zvariant::Value<'_>>::new();
        let _: zbus::Result<u32> = proxy.call("Notify", &("SOCS", 0_u32, "camera-video",
            "SOCS Replay", message, Vec::<String>::new(), hints, -1_i32));
    });
}

const REPLAY_SHORTCUT_ID: &str = "save-replay";

fn replay_binding(shortcuts: &[ashpd::desktop::global_shortcuts::Shortcut]) -> Option<String> {
    let trigger = shortcuts.iter().find(|shortcut| shortcut.id() == REPLAY_SHORTCUT_ID)?.trigger_description();
    Some(if trigger.is_empty() { "Unassigned".into() } else { trigger.into() })
}

async fn bind_replay_shortcut(
    portal: &ashpd::desktop::global_shortcuts::GlobalShortcuts,
    session: &ashpd::desktop::Session<ashpd::desktop::global_shortcuts::GlobalShortcuts>,
) -> Result<String> {
    use ashpd::desktop::{ResponseError, global_shortcuts::NewShortcut};
    let request = portal.bind_shortcuts(session, &[NewShortcut::new(REPLAY_SHORTCUT_ID, "Save SOCS replay")
        .preferred_trigger("CTRL+SHIFT+F10")], None, Default::default()).await?;
    let binding = match request.response() {
        Ok(bindings) => replay_binding(bindings.shortcuts()),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => {
            // KDE can keep the action available in System Settings without a key.
            let listed = portal.list_shortcuts(session, Default::default()).await?.response()?;
            replay_binding(listed.shortcuts())
        }
        Err(error) => return Err(error.into()),
    };
    binding.context("The desktop portal did not register the replay shortcut")
}

async fn kde_shortcut_component(connection: &zbus::Connection) -> bool {
    let Ok(proxy) = zbus::Proxy::new(connection, "org.kde.kglobalaccel", "/kglobalaccel", "org.kde.KGlobalAccel").await
        else { return false };
    matches!(proxy.call_with_flags::<_, _, zbus::zvariant::OwnedObjectPath>(
        "getComponent", zbus::proxy::MethodFlags::NoAutoStart.into(), &(crate::LINUX_APP_ID,),
    ).await, Ok(Some(_)))
}

pub(crate) fn shortcut(
    mut save: impl FnMut() + Send + 'static,
    mut status: impl FnMut(String, bool) + Send + 'static,
    mut requests: tokio::sync::mpsc::Receiver<std::sync::mpsc::Sender<Result<()>>>,
) {
    std::thread::spawn(move || {
        let mut run = || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            runtime.block_on(async {
                use ashpd::desktop::global_shortcuts::GlobalShortcuts;
                let connection = zbus::Connection::session().await?;
                // A recorder started from a terminal may have no desktop identity.
                // Register before the portal associates this connection with its caller.
                let registration = ashpd::register_host_app_with_connection(
                    connection.clone(), crate::LINUX_APP_ID.try_into()?,
                ).await;
                let existing_component = kde_shortcut_component(&connection).await;
                let portal = GlobalShortcuts::with_connection(connection.clone()).await?;
                let mut session = portal.create_session(Default::default()).await.map_err(|error| {
                    if let Err(registration) = registration {
                        anyhow::Error::from(error).context(format!("Could not register the SOCS app ID: {registration}"))
                    } else {
                        error.into()
                    }
                })?;
                let mut signals = portal.receive_activated().await?;
                let mut changes = portal.receive_shortcuts_changed().await?;
                let mut binding = bind_replay_shortcut(&portal, &session).await?;
                if !existing_component && kde_shortcut_component(&connection).await {
                    // KDE can connect its activation signals only after the component exists.
                    session.close().await?;
                    session = portal.create_session(Default::default()).await?;
                    binding = bind_replay_shortcut(&portal, &session).await?;
                }
                let session_path = serde_json::to_value(&session)?;
                let can_configure = portal.version() >= 2;
                status(binding, can_configure);
                loop {
                    tokio::select! {
                        signal = signals.next() => {
                            let signal = signal.context("Shortcut portal disconnected")?;
                            if session_path.as_str() == Some(signal.session_handle().as_str()) && signal.shortcut_id() == REPLAY_SHORTCUT_ID {
                                save();
                            }
                        }
                        change = changes.next() => {
                            let change = change.context("Shortcut portal disconnected")?;
                            if session_path.as_str() == Some(change.session_handle().as_str()) {
                                status(replay_binding(change.shortcuts()).unwrap_or_else(|| "Unassigned".into()), can_configure);
                            }
                        }
                        reply = requests.recv() => {
                            let Some(reply) = reply else { return Ok(()) };
                            let result = tokio::time::timeout(std::time::Duration::from_secs(2),
                                portal.configure_shortcuts(&session, None, Default::default())).await
                                .context("Shortcut portal did not respond")
                                .and_then(|result| result.context("Could not open desktop shortcut settings"));
                            let _ = reply.send(result);
                        }
                    }
                }
            })
        };
        let result = run();
        drop(requests);
        if let Err(error) = result { status(format!("Shortcut unavailable: {error:#}"), false); }
    });
}

#[cfg(test)]
mod tests {
    use super::AudioLinks;

    #[test]
    fn application_audio_rejects_mixed_and_reused_links() {
        let mut graph = AudioLinks { selected_node: Some(20), ..Default::default() };
        assert!(!graph.verified(30));
        graph.links.insert(1, (20, 30));
        graph.links.insert(2, (20, 30));
        graph.links.insert(3, (31, 32));
        assert!(graph.verified(30));
        graph.links.insert(4, (21, 30));
        assert!(!graph.verified(30));
        graph.remove(4);
        assert!(graph.verified(30));
        graph.remove(20);
        graph.links.insert(5, (20, 30));
        assert!(!graph.verified(30));
    }
}
