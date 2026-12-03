use crate::{Choice, media::{AUDIO_RATE, Pixels, Sound}, settings::{self, Settings, Source}};
use anyhow::{Context, Result, bail, ensure};
use ashpd::desktop::{PersistMode, screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType}};
use ffmpeg_next::format::Pixel;
use futures_util::StreamExt;
use pipewire::{self as pw, spa};
use spa::{param::{ParamType, audio::{AudioFormat, AudioInfoRaw}, format::{FormatProperties, MediaSubtype, MediaType}, video::{VideoFormat, VideoInfoRaw}}, pod::{Object, Pod, Property, Value, serialize::PodSerializer}, utils::{Direction, Id, SpaTypes}};
use std::{cell::{Cell, RefCell}, io::Cursor, rc::Rc, sync::{atomic::{AtomicBool, Ordering}, mpsc::SyncSender}, time::{Duration, Instant}};

const LOOP_WAIT: pw::loop_::Timeout = pw::loop_::Timeout::Finite(Duration::from_millis(100));

fn elapsed(epoch: Instant) -> i64 { epoch.elapsed().as_micros() as i64 }

pub(crate) fn sources(_source: Source) -> Result<Vec<Choice>> { Ok(Vec::new()) }

pub(crate) fn video(settings: &Settings, stop: &AtomicBool, epoch: Instant, output: SyncSender<Pixels>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let token_path = settings::config_dir()?.join(match settings.source {
        Source::Monitor => "monitor-token.json",
        Source::Window => "window-token.json",
    });
    let token: Option<String> = settings::read_json(&token_path)?;
    let granted = runtime.block_on(async {
        tokio::select! {
            result = async {
                let portal = Screencast::new().await?;
                let session = portal.create_session(Default::default()).await?;
                let source = match settings.source { Source::Monitor => SourceType::Monitor, Source::Window => SourceType::Window };
                let mut options = SelectSourcesOptions::default().set_sources(Some(source.into()))
                    .set_multiple(false).set_persist_mode(PersistMode::ExplicitlyRevoked).set_restore_token(token.as_deref());
                if portal.available_cursor_modes().await?.contains(CursorMode::Embedded) {
                    options = options.set_cursor_mode(CursorMode::Embedded);
                }
                portal.select_sources(&session, options).await?.response()?;
                let details = portal.start(&session, None, Default::default()).await?.response()?;
                let node = details.streams().first().context("The portal returned no capture source")?.pipe_wire_node_id();
                settings::write_json(&token_path, &details.restore_token())?;
                let fd = portal.open_pipe_wire_remote(&session, Default::default()).await?;
                Ok::<_, anyhow::Error>((session, fd, node))
            } => result.map(Some),
            _ = async {
                while !stop.load(Ordering::Acquire) { tokio::time::sleep(Duration::from_millis(100)).await; }
            } => Ok(None)
        }
    })?;
    let Some((session, fd, node)) = granted else { return Ok(()) };
    let result = pipewire_video(fd, node, settings.fps, stop, epoch, output);
    let _ = runtime.block_on(session.close());
    result
}

fn serialize_format(properties: Vec<Property>) -> Result<Vec<u8>> {
    let object = Value::Object(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties,
    });
    Ok(PodSerializer::serialize(Cursor::new(Vec::new()), &object)?.0.into_inner())
}

fn pipewire_video(fd: std::os::fd::OwnedFd, node: u32, fps: u32, stop: &AtomicBool, epoch: Instant,
                  output: SyncSender<Pixels>) -> Result<()> {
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
    let mut last_time = None;
    let _listener = stream.add_local_listener_with_user_data(VideoInfoRaw::new())
        .param_changed(|_, info, id, pod| {
            if id == ParamType::Format.as_raw() && let Some(pod) = pod { let _ = info.parse(pod); }
        })
        .process(move |stream, info| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return; };
            let time = elapsed(epoch);
            let frame_number = time * i64::from(fps) / 1_000_000;
            if last_time == Some(frame_number) { return; }
            let size = info.size();
            if !(2..=16384).contains(&size.width) || !(2..=16384).contains(&size.height) { return; }
            let pixel = match info.format() {
                VideoFormat::BGRx => Pixel::BGRZ, VideoFormat::RGBx => Pixel::RGBZ,
                VideoFormat::BGRA => Pixel::BGRA, VideoFormat::RGBA => Pixel::RGBA,
                _ => return,
            };
            let Some(data) = buffer.datas_mut().first_mut() else { return };
            let offset = data.chunk().offset() as usize;
            let row = size.width as usize * 4;
            let stride = data.chunk().stride().unsigned_abs() as usize;
            let needed = (size.height as usize - 1) * stride + row;
            if stride < row || needed > data.chunk().size() as usize || data.chunk().stride() < 0 { return; }
            let Some(bytes) = data.data().and_then(|bytes| bytes.get(offset..offset + needed)) else { return };
            last_time = Some(frame_number);
            let _ = output.try_send(Pixels { width: size.width, height: size.height, stride,
                format: pixel, data: bytes.to_vec(), timestamp_us: time });
        }).register()?;
    let formats = [VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBx, VideoFormat::RGBA]
        .into_iter().map(|format| serialize_format(vec![
            Property::new(FormatProperties::MediaType.as_raw(), Value::Id(Id(MediaType::Video.as_raw()))),
            Property::new(FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(MediaSubtype::Raw.as_raw()))),
            Property::new(FormatProperties::VideoFormat.as_raw(), Value::Id(Id(format.as_raw()))),
        ])).collect::<Result<Vec<_>>>()?;
    let mut pods = formats.iter().filter_map(|bytes| Pod::from_bytes(bytes)).collect::<Vec<_>>();
    stream.connect(Direction::Input, Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS, &mut pods)?;
    drive(mainloop.loop_(), &stream, stop)
}

fn drive(loop_: &pw::loop_::Loop, stream: &pw::stream::Stream, stop: &AtomicBool) -> Result<()> {
    let mut connected = false;
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        loop_.iterate(LOOP_WAIT);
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

pub(crate) fn audio(settings: &Settings, target: Option<String>, stop: &AtomicBool, epoch: Instant, output: SyncSender<Sound>) -> Result<()> {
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
    if settings.source == Source::Monitor {
        properties.insert("stream.capture.sink", "true");
    } else {
        let target = target.context("Choose the captured application's audio stream")?;
        ensure!(audio_targets()?.iter().any(|choice| choice.id == target), "The selected application audio stream is gone");
        properties.insert("target.object", target);
        properties.insert("node.dont-fallback", "true");
        properties.insert("node.dont-reconnect", "true");
    }
    let stream = pw::stream::StreamBox::new(&core, "SOCS Replay Audio", properties)?;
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
    let _listener = stream.add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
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
    drive(mainloop.loop_(), &stream, stop)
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

pub(crate) fn shortcut(mut save: impl FnMut() + Send + 'static, mut status: impl FnMut(String) + Send + 'static) {
    std::thread::spawn(move || {
        let mut run = || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            runtime.block_on(async {
                use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
                let portal = GlobalShortcuts::new().await?;
                let session = portal.create_session(Default::default()).await?;
                let mut signals = portal.receive_activated().await?;
                let request = portal.bind_shortcuts(&session, &[NewShortcut::new("save-replay", "Save SOCS replay")
                    .preferred_trigger("CTRL+SHIFT+F10")], None, Default::default()).await?;
                let bindings = request.response()?;
                let session_path = serde_json::to_value(&session)?;
                let binding = bindings.shortcuts().first().context("No replay shortcut was assigned")?;
                status(binding.trigger_description().to_string());
                while let Some(signal) = signals.next().await {
                    if session_path.as_str() == Some(signal.session_handle().as_str()) && signal.shortcut_id() == "save-replay" { save(); }
                }
                Ok(())
            })
        };
        if let Err(error) = run() { status(format!("Shortcut unavailable: {error:#}")); }
    });
}
