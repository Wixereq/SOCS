use crate::{Choice, audio_mix::AudioInput, hotkey::Hotkey, media::{AUDIO_RATE, Candidate, Pixels, Sound}, settings::{Codec, Settings, Source}};
use anyhow::{Context as _, Result, ensure};
use ffmpeg_next::format::Pixel;
use std::{sync::{atomic::{AtomicBool, Ordering}, mpsc::{self, SyncSender}}, thread, time::{Duration, Instant}};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HLOCAL, LPARAM, LocalFree, WPARAM},
    Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1},
    Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::{RemoteDesktop::ProcessIdToSessionId, Threading::{GetCurrentProcess, GetCurrentThreadId, OpenProcessToken}},
    UI::{Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey},
        WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY}},
};
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::{ColorFormat, DirtyRegionSettings, DrawBorderSettings, CursorCaptureSettings,
        GraphicsCaptureItemType, MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings as CaptureSettings},
    window::Window,
};

pub(crate) fn sources(source: Source) -> Result<Vec<Choice>> {
    Ok(match source {
        Source::Monitor => Monitor::enumerate()?.into_iter().filter_map(|monitor|
            Some(Choice { id: monitor.device_name().ok()?, label: monitor.name().ok()? })
        ).collect(),
        Source::Window => Window::enumerate()?.into_iter().filter_map(|window| window_identity(window).ok())
            .map(|(_, choice)| choice).collect(),
    })
}

fn window_identity(window: Window) -> Result<(Window, Choice)> {
    let title = window.title()?;
    ensure!(!title.trim().is_empty(), "Window has no title");
    let id = format!("{}:{:x}:{}", window.process_id()?, window.as_raw_hwnd() as usize, title);
    Ok((window, Choice { id, label: title }))
}

fn selected_window(settings: &Settings) -> Result<Window> {
    let expected = settings.capture_target.as_deref().context("Select a window before starting recording")?;
    Window::enumerate()?.into_iter().filter_map(|window| window_identity(window).ok())
        .find(|(_, option)| option.id == expected).map(|(window, _)| window)
        .context("The saved capture window is no longer available. Select it again.")
}

pub(crate) fn video(settings: &Settings, stop: &AtomicBool, _prefer_dma: &AtomicBool, epoch: Instant, output: SyncSender<Pixels>) -> Result<()> {
    let flags = (epoch, settings.fps, output);
    match settings.source {
        Source::Window => capture(selected_window(settings)?, flags, stop),
        Source::Monitor => {
            let monitor = if let Some(expected) = &settings.capture_target {
                Monitor::enumerate()?.into_iter().find(|monitor| monitor.device_name().is_ok_and(|name| &name == expected))
                    .context("The saved monitor is no longer available")?
            } else { Monitor::primary()? };
            capture(monitor, flags, stop)
        }
    }
}

type CaptureFlags = (Instant, u32, SyncSender<Pixels>);

fn capture<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(
    source: T, flags: CaptureFlags, stop: &AtomicBool,
) -> Result<()> {
    // The border checks are WinRT calls, which fail on a thread without a COM apartment.
    struct Com(bool);
    impl Drop for Com { fn drop(&mut self) { if self.0 { unsafe { wasapi::deinitialize(); } } } }
    let _com = Com(wasapi::initialize_mta().is_ok());
    let border = if borderless_capture() { DrawBorderSettings::WithoutBorder } else { DrawBorderSettings::Default };
    let settings = CaptureSettings::new(source, CursorCaptureSettings::Default, border,
        SecondaryWindowSettings::Default, MinimumUpdateIntervalSettings::Default, DirtyRegionSettings::Default,
        ColorFormat::Bgra8, flags);
    let control = Capture::start_free_threaded(settings).map_err(|error| anyhow::anyhow!("{error:?}"))?;
    while !control.is_finished() && !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(40));
    }
    if control.is_finished() { control.wait() } else { control.stop() }
        .map_err(|error| anyhow::anyhow!("{error:?}"))
}

/// Whether the yellow capture border can be turned off: Windows 10 build 20348+ and Windows 11.
/// Older systems reject any non-default border setting, so they keep the border.
fn borderless_capture() -> bool {
    use windows::{Graphics::Capture::{GraphicsCaptureAccess, GraphicsCaptureAccessKind},
        Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus};
    if !GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false) { return false; }
    // Windows 11 ignores IsBorderRequired = false until borderless access is granted; desktop apps
    // that are not packaged get it without a prompt. Windows 10 has the setting but not this API.
    match GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).and_then(|request| request.join()) {
        Ok(status) => status == AppCapabilityAccessStatus::Allowed,
        Err(_) => true,
    }
}

struct Capture {
    flags: CaptureFlags,
    latest: Option<i64>,
}

impl GraphicsCaptureApiHandler for Capture {
    type Flags = CaptureFlags;
    type Error = anyhow::Error;

    fn new(context: Context<Self::Flags>) -> Result<Self> { Ok(Self { flags: context.flags, latest: None }) }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _: InternalCaptureControl) -> Result<()> {
        let (epoch, fps, output) = &self.flags;
        let timestamp_us = epoch.elapsed().as_micros() as i64;
        let tick = timestamp_us * i64::from(*fps) / 1_000_000;
        if self.latest == Some(tick) { return Ok(()); }
        self.latest = Some(tick);
        let (width, height) = (frame.width(), frame.height());
        let mut buffer = frame.buffer()?;
        let _ = output.try_send(Pixels { width, height, stride: buffer.row_pitch() as usize,
            format: Pixel::BGRA, data: buffer.as_raw_buffer().to_vec(), timestamp_us });
        Ok(())
    }
}

pub(crate) fn encoder_candidates(codec: Codec) -> Vec<Candidate> {
    let mut result = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return result };
    for index in 0.. {
        let Ok(device) = (unsafe { factory.EnumAdapters1(index) }) else { break };
        let Ok(description) = (unsafe { device.GetDesc1() }) else { continue };
        if description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { continue; }
        let name = String::from_utf16_lossy(&description.Description).trim_end_matches('\0').to_owned();
        let ordinal = index.to_string();
        let identifier = format!("{:x}:{:x}", description.AdapterLuid.HighPart, description.AdapterLuid.LowPart);
        let candidate = match description.VendorId {
            0x10de => Some(("nvenc", "d3d11va", Pixel::D3D11)),
            0x1002 => Some(("amf", "d3d11va", Pixel::D3D11)),
            0x8086 => Some(("qsv", "qsv", Pixel::QSV)),
            _ => None,
        };
        if let Some((encoder, device, pixel)) = candidate {
            result.push(Candidate::hardware(format!("{}_{encoder}", codec.prefix()), &identifier, &name,
                Some((device, ordinal, pixel))));
        }
    }
    result
}

pub(crate) fn audio_targets() -> Result<Vec<Choice>> { Ok(Vec::new()) }

pub(crate) fn audio(settings: &Settings, input: AudioInput, _: Option<String>, stop: &AtomicBool,
                    epoch: Instant, output: SyncSender<Sound>) -> Result<()> {
    use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
    struct Com;
    impl Drop for Com { fn drop(&mut self) { unsafe { wasapi::deinitialize(); } } }
    wasapi::initialize_mta().ok()?;
    let _com = Com;
    let mut client = match (input, settings.playback_source()) {
        (AudioInput::Microphone, _) => DeviceEnumerator::new()?.get_default_device(Direction::Capture)?.get_iaudioclient()?,
        (AudioInput::Playback, Source::Window) => AudioClient::new_application_loopback_client(selected_window(settings)?.process_id()?, true)?,
        (AudioInput::Playback, Source::Monitor) => DeviceEnumerator::new()?.get_default_device(Direction::Render)?.get_iaudioclient()?,
    };
    let format = WaveFormat::new(32, 32, SampleType::Float, AUDIO_RATE as usize, 2, None);
    client.initialize_client(&format, Direction::Capture, StreamMode::EventsShared {
        autoconvert: true, buffer_duration_hns: 0,
    }, None)?;
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;
    let mut bytes = Vec::new();
    while !stop.load(Ordering::Acquire) {
        let _ = event.wait_for_event(100);
        loop {
            let count = capture.get_next_packet_size()?.unwrap_or(0) as usize;
            if count == 0 { break; }
            bytes.resize(count * 8, 0);
            let (read, _) = capture.read_from_device(&mut bytes)?;
            let data: Vec<_> = bytes[..read as usize * 8].chunks_exact(8).map(|frame| [
                f32::from_le_bytes(frame[..4].try_into().unwrap()),
                f32::from_le_bytes(frame[4..].try_into().unwrap()),
            ]).collect();
            let timestamp_us = epoch.elapsed().as_micros() as i64 - data.len() as i64 * 1_000_000 / i64::from(AUDIO_RATE);
            let _ = output.try_send(Sound { data, timestamp_us });
        }
    }
    client.stop_stream()?;
    Ok(())
}

type HotkeyChange = (Hotkey, mpsc::Sender<Result<()>>);
const WM_CHANGE_HOTKEY: u32 = WM_APP + 1;

/// Changes the replay hotkey on the thread that registered it, which Win32 requires.
#[derive(Clone)]
pub(crate) struct HotkeyControl {
    thread: u32,
    changes: mpsc::Sender<HotkeyChange>,
}

impl HotkeyControl {
    pub(crate) fn change(&self, hotkey: Hotkey) -> Result<()> {
        let (reply, result) = mpsc::channel();
        self.changes.send((hotkey, reply)).ok().context("The replay shortcut thread has stopped")?;
        unsafe { PostThreadMessageW(self.thread, WM_CHANGE_HOTKEY, WPARAM(0), LPARAM(0)) }
            .context("The replay shortcut thread has stopped")?;
        result.recv_timeout(Duration::from_secs(3)).context("The replay shortcut did not respond")?
    }
}

fn register(hotkey: Hotkey) -> Result<()> {
    unsafe { RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(hotkey.modifiers) | MOD_NOREPEAT, hotkey.key) }
        .with_context(|| format!("{} is already used by another application", crate::hotkey::format(hotkey)))
}

pub(crate) fn shortcut(initial: Hotkey, mut save: impl FnMut() + Send + 'static,
                       mut status: impl FnMut(String) + Send + 'static) -> HotkeyControl {
    let (changes, requests) = mpsc::channel::<HotkeyChange>();
    let (started, thread_id) = mpsc::channel();
    thread::spawn(move || unsafe {
        // Create this thread's message queue before anyone posts to it.
        let mut message = MSG::default();
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = started.send(GetCurrentThreadId());
        let mut current = match register(initial) {
            Ok(()) => { status(crate::hotkey::format(initial)); Some(initial) }
            Err(error) => { status(format!("Shortcut unavailable: {error:#}")); None }
        };
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            match message.message {
                WM_HOTKEY => save(),
                WM_CHANGE_HOTKEY => while let Ok((hotkey, reply)) = requests.try_recv() {
                    if current == Some(hotkey) { let _ = reply.send(Ok(())); continue; }
                    if current.is_some() { let _ = UnregisterHotKey(None, 1); }
                    let result = register(hotkey);
                    if result.is_ok() {
                        current = Some(hotkey);
                        status(crate::hotkey::format(hotkey));
                    } else if let Some(previous) = current && register(previous).is_err() {
                        current = None;
                        status("Shortcut unavailable".into());
                    }
                    let _ = reply.send(result);
                },
                _ => {}
            }
        }
    });
    HotkeyControl { thread: thread_id.recv().unwrap_or(0), changes }
}

pub(crate) fn notify(message: &str) {
    use windows::{Data::Xml::Dom::XmlDocument, UI::Notifications::{ToastNotification, ToastNotificationManager}, core::HSTRING};
    let message = message.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    thread::spawn(move || {
        let result = || -> windows::core::Result<()> {
            let xml = XmlDocument::new()?;
            xml.LoadXml(&HSTRING::from(format!("<toast><visual><binding template=\"ToastGeneric\"><text>SOCS Replay</text><text>{message}</text></binding></visual></toast>")))?;
            let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("io.socs.desktop"))?;
            notifier.Show(&ToastNotification::CreateToastNotification(&xml)?)
        };
        let _ = result();
    });
}

fn user_sid() -> Result<String> {
    struct Token(HANDLE);
    impl Drop for Token { fn drop(&mut self) { let _ = unsafe { CloseHandle(self.0) }; } }
    unsafe {
        let mut token = Token(HANDLE::default());
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token.0)?;
        let mut size = 0;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
        ensure!(size as usize >= std::mem::size_of::<TOKEN_USER>(), "Cannot read the session user token");
        let mut data = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        GetTokenInformation(token.0, TokenUser, Some(data.as_mut_ptr().cast()), size, &mut size)?;
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        let mut text = windows::core::PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let result = text.to_string();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(result?)
    }
}

pub(crate) fn session_identity() -> Result<String> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session)? };
    Ok(format!("{}-{session}", user_sid()?))
}

pub(crate) fn private_listener(options: interprocess::local_socket::ListenerOptions<'static>) ->
    Result<interprocess::local_socket::ListenerOptions<'static>>
{
    use interprocess::os::windows::{local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor};
    let acl = widestring::U16CString::from_str(format!("D:P(A;;GA;;;{})", user_sid()?))?;
    Ok(options.security_descriptor(SecurityDescriptor::deserialize(&acl)?))
}
