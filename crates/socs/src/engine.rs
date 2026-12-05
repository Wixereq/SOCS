use crate::{Choice, audio_mix::{AudioInput, AudioMixer}, media::{self, AudioEncoder, Pixels, Sound, VideoEncoder}, ring::Ring,
    settings::{EncoderChoice, Settings, Source}};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}, mpsc}, thread, time::{Duration, Instant}};

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: &'static str,
    pub source: Option<Source>,
    pub replay_ms: u64,
    pub replay_bytes: usize,
    pub encoder: Option<String>,
    pub adapter: Option<String>,
    pub frame_path: Option<&'static str>,
    pub shortcut: String,
    pub can_configure_shortcut: bool,
    /// The shortcut can be changed with `set_shortcut` (Windows).
    pub can_change_shortcut: bool,
    pub audio: &'static str,
    pub microphone: &'static str,
    pub message: Option<String>,
    pub audio_notice: Option<String>,
    pub microphone_notice: Option<String>,
    pub app_audio_picker: bool,
    /// The running window recording takes all desktop audio, so no application stream is picked.
    pub desktop_audio: bool,
    pub audio_target: Option<String>,
    pub saving: bool,
}

struct State {
    status: Status,
    settings: Settings,
    ring: Option<Ring>,
    capture_stop: Option<Arc<AtomicBool>>,
    cancel_export: Arc<AtomicBool>,
    memory: Arc<AtomicUsize>,
    quitting: bool,
    #[cfg(target_os = "linux")]
    shortcut_requests: Option<tokio::sync::mpsc::Sender<mpsc::Sender<Result<()>>>>,
    #[cfg(target_os = "windows")]
    hotkey: Option<crate::platform::HotkeyControl>,
}

#[derive(Clone)]
pub struct Engine(Arc<Mutex<State>>);

impl Engine {
    pub fn new() -> Result<Self> {
        ffmpeg_next::init()?;
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);
        Ok(Self(Arc::new(Mutex::new(State {
            status: Status {
                state: "idle", source: None, replay_ms: 0, replay_bytes: 0, encoder: None, adapter: None,
                frame_path: None, shortcut: "Registering…".into(), can_configure_shortcut: false,
                can_change_shortcut: cfg!(target_os = "windows"), audio: "off", message: None,
                audio_notice: None, microphone: "off", microphone_notice: None,
                app_audio_picker: cfg!(target_os = "linux"), desktop_audio: false,
                audio_target: None, saving: false,
            },
            settings: Settings::load()?, ring: None, capture_stop: None,
            cancel_export: Default::default(), memory: Default::default(), quitting: false,
            #[cfg(target_os = "linux")]
            shortcut_requests: None,
            #[cfg(target_os = "windows")]
            hotkey: None,
        }))))
    }

    pub fn settings(&self) -> Settings { self.0.lock().unwrap().settings.clone() }

    pub fn update_settings(&self, mut settings: Settings) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        // The shortcut changes only through set_shortcut, so a stale copy cannot undo it.
        settings.shortcut = state.settings.shortcut.clone();
        settings.store()?;
        state.settings = settings;
        Ok(())
    }

    pub fn status(&self) -> Status {
        let state = self.0.lock().unwrap();
        let mut status = state.status.clone();
        if let Some(ring) = &state.ring {
            status.replay_ms = ring.milliseconds();
            status.replay_bytes = ring.bytes();
        }
        status
    }

    pub fn start(&self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        ensure!(!state.quitting, "SOCS is shutting down");
        ensure!(state.capture_stop.is_none(), "Recording is already starting or running");
        ensure!(!state.status.saving, "Wait for the current export before starting another recording");
        let settings = state.settings.clone();
        let stop = Arc::new(AtomicBool::new(false));
        state.capture_stop = Some(stop.clone());
        state.ring = None;
        state.status.state = "starting";
        state.status.source = Some(settings.source);
        state.status.message = None;
        state.status.audio_notice = None;
        state.status.microphone_notice = None;
        state.status.encoder = None;
        state.status.adapter = None;
        state.status.audio_target = None;
        state.status.desktop_audio = settings.desktop_audio;
        state.status.audio = if settings.audio { "connecting" } else { "off" };
        state.status.microphone = if settings.microphone { "connecting" } else { "off" };
        state.status.frame_path = None;
        let engine = self.clone();
        thread::spawn(move || {
            let result = engine.capture(&settings, &stop);
            let mut state = engine.0.lock().unwrap();
            state.capture_stop = None;
            state.status.audio = "off";
            state.status.microphone = "off";
            state.status.audio_target = None;
            state.status.audio_notice = None;
            state.status.microphone_notice = None;
            if let Err(error) = result {
                let message = format!("{error:#}");
                state.status.state = "error";
                state.status.message = Some(message.clone());
                crate::platform::notify(&message);
            } else {
                state.status.state = "idle";
            }
        });
        Ok(())
    }

    pub fn stop(&self) {
        let mut state = self.0.lock().unwrap();
        if let Some(stop) = &state.capture_stop {
            stop.store(true, Ordering::Release);
            state.status.state = "stopping";
        }
    }

    pub fn quit(&self) {
        self.0.lock().unwrap().quitting = true;
        self.stop();
    }

    pub fn finished(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.quitting && state.capture_stop.is_none() && !state.status.saving
    }

    pub fn save(&self) -> Result<PathBuf> {
        let (snapshot, directory, cancel) = {
            let mut state = self.0.lock().unwrap();
            ensure!(!state.quitting, "SOCS is shutting down");
            ensure!(!state.status.saving, "A replay is already being saved");
            let snapshot = state.ring.as_ref().context("No replay is buffered")?.snapshot()?;
            state.cancel_export.store(false, Ordering::Release);
            state.status.saving = true;
            (snapshot, state.settings.clips.clone(), state.cancel_export.clone())
        };
        let result = snapshot.write(&directory, &cancel);
        self.0.lock().unwrap().status.saving = false;
        result
    }

    pub fn enable_shortcut(&self) {
        let save_engine = self.clone();
        let status_engine = self.clone();
        let save = move || {
            let engine = save_engine.clone();
            thread::spawn(move || match engine.save() {
                Ok(path) => crate::platform::notify(&format!("Saved {}", path.file_name().unwrap_or_default().to_string_lossy())),
                Err(error) => crate::platform::notify(&format!("{error:#}")),
            });
        };
        #[cfg(target_os = "linux")]
        {
            let (requests, receiver) = tokio::sync::mpsc::channel(1);
            {
                let mut state = self.0.lock().unwrap();
                if state.shortcut_requests.as_ref().is_some_and(|sender| !sender.is_closed()) {
                    return;
                }
                state.shortcut_requests = Some(requests.clone());
                state.status.shortcut = "Registering…".into();
                state.status.can_configure_shortcut = false;
            }
            crate::platform::shortcut(save, move |shortcut, can_configure| {
                let mut state = status_engine.0.lock().unwrap();
                if state.shortcut_requests.as_ref().is_some_and(|sender| sender.same_channel(&requests)) {
                    state.status.shortcut = shortcut;
                    state.status.can_configure_shortcut = can_configure;
                }
            }, receiver);
        }
        #[cfg(target_os = "windows")]
        {
            let mut state = self.0.lock().unwrap();
            if state.hotkey.is_some() { return; }
            let hotkey = crate::hotkey::parse(&state.settings.shortcut)
                .unwrap_or_else(|_| crate::hotkey::parse(crate::hotkey::DEFAULT_SHORTCUT).unwrap());
            state.hotkey = Some(crate::platform::shortcut(hotkey, save,
                move |shortcut| status_engine.0.lock().unwrap().status.shortcut = shortcut));
        }
    }

    /// Registers a new replay shortcut and saves it. Returns its canonical text.
    pub fn set_shortcut(&self, text: &str) -> Result<String> {
        let hotkey = crate::hotkey::parse(text)?;
        let canonical = crate::hotkey::format(hotkey);
        #[cfg(target_os = "windows")]
        {
            let control = self.0.lock().unwrap().hotkey.clone().context("The replay shortcut is not running")?;
            control.change(hotkey)?;
            let mut state = self.0.lock().unwrap();
            let mut settings = state.settings.clone();
            settings.shortcut = canonical.clone();
            settings.store()?;
            state.settings = settings;
            state.status.shortcut = canonical.clone();
            Ok(canonical)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = canonical;
            bail!("Change the replay shortcut in your desktop's shortcut settings")
        }
    }

    #[cfg(target_os = "linux")]
    pub fn configure_shortcut(&self) -> Result<()> {
        let (reply, result) = mpsc::channel();
        {
            let state = self.0.lock().unwrap();
            ensure!(state.status.can_configure_shortcut, "Replay shortcut settings are unavailable");
            state.shortcut_requests.as_ref().context("Shortcut portal is unavailable")?
                .try_send(reply).context("Shortcut portal is busy or unavailable")?;
        }
        result.recv_timeout(Duration::from_secs(3)).context("Shortcut portal did not respond")?
    }

    pub fn set_audio_target(&self, target: Option<String>) -> Result<()> {
        if let Some(id) = &target {
            ensure!(crate::platform::audio_targets()?.iter().any(|choice| &choice.id == id), "Audio source is no longer available");
        }
        let mut state = self.0.lock().unwrap();
        ensure!(state.status.app_audio_picker && state.status.state == "recording"
            && state.status.source == Some(Source::Window) && !state.status.desktop_audio && state.status.audio != "off",
            "Start window recording before selecting application audio");
        state.status.audio_target = target;
        Ok(())
    }

    fn capture(&self, settings: &Settings, stop: &Arc<AtomicBool>) -> Result<()> {
        let epoch = Instant::now();
        let prefer_dma = AtomicBool::new(media::can_try_dma(settings));
        let (video_tx, video_rx) = mpsc::sync_channel::<Pixels>(1);
        let (video_end_tx, video_end_rx) = mpsc::sync_channel(1);
        thread::scope(|scope| {
            let capture_dma = &prefer_dma;
            scope.spawn(move || {
                let _ = video_end_tx.send(crate::platform::video(settings, stop, capture_dma, epoch, video_tx));
            });
            let result = self.encode(settings, stop, &prefer_dma, epoch, video_rx, video_end_rx);
            stop.store(true, Ordering::Release);
            result
        })
    }

    fn encode(&self, settings: &Settings, stop: &Arc<AtomicBool>, prefer_dma: &AtomicBool, epoch: Instant,
              video_rx: mpsc::Receiver<Pixels>, video_end_rx: mpsc::Receiver<Result<()>>) -> Result<()> {
        let mut encoder: Option<VideoEncoder> = None;
        let mut audio = (settings.audio || settings.microphone).then(AudioEncoder::open).transpose()?;
        let mut mixer = (settings.audio && settings.microphone).then(AudioMixer::default);
        let mut audio_capture: Option<AudioCapture> = None;
        let mut microphone_capture = None;
        let mut microphone_started = false;
        let mut previous_target = None;
        let mut excluded = Vec::new();
        let mut received_video = false;
        let mut audio_warning = false;
        while !stop.load(Ordering::Acquire) {
            let incoming = match video_rx.recv_timeout(Duration::from_millis(40)) {
                Ok(frame) => Some(frame),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    video_end_rx.recv().context("Capture worker exited")??;
                    if stop.load(Ordering::Acquire) { break; }
                    bail!("The capture source ended");
                }
            };
            if let Some(frame) = incoming {
                if frame.is_dma() && !prefer_dma.load(Ordering::Acquire) { continue; }
                if encoder.as_ref().is_none_or(|active| !active.matches_input(&frame)) {
                    let next = match VideoEncoder::select(settings, &frame, &excluded) {
                        Err(error) if frame.is_dma() => {
                            eprintln!("Cannot start DMA-BUF encoding: {error:#}");
                            prefer_dma.store(false, Ordering::Release);
                            continue;
                        }
                        result => result?,
                    };
                    let mut state = self.0.lock().unwrap();
                    let mut ring = Ring::new(settings.replay_mib as usize * 1024 * 1024,
                        settings.replay_seconds, state.memory.clone());
                    ring.tracks.push(next.track());
                    if let Some(audio) = &audio { ring.tracks.push(audio.track()); }
                    state.ring = Some(ring);
                    state.status.state = "recording";
                    state.status.encoder = Some(next.name.clone());
                    state.status.adapter = Some(next.adapter.clone());
                    state.status.frame_path = Some(next.frame_path());
                    if next.name == "libx264" && settings.codec != crate::settings::Codec::H264 {
                        state.status.message = Some("The requested codec is unavailable. Recording in H.264 with libx264.".into());
                    }
                    encoder = Some(next);
                }
                let active = encoder.as_mut().unwrap();
                let result = active.process(&frame, |packet| { self.push(packet, 0); Ok(()) });
                received_video |= result.is_ok();
                if let Err(error) = result {
                    if frame.is_dma() {
                        eprintln!("DMA-BUF processing failed: {error:#}");
                        encoder = None;
                        prefer_dma.store(false, Ordering::Release);
                    } else {
                        Self::recover_encoder(settings, &mut encoder, &mut excluded, error)?;
                    }
                }
            } else if let Some(active) = &mut encoder
                && (!active.uses_dma() || prefer_dma.load(Ordering::Acquire))
            {
                let result = active.repeat_if_stale(epoch.elapsed().as_micros() as i64,
                    |packet| { self.push(packet, 0); Ok(()) });
                if let Err(error) = result {
                    if active.uses_dma() {
                        eprintln!("DMA-BUF encoding failed: {error:#}");
                        encoder = None;
                        prefer_dma.store(false, Ordering::Release);
                    } else {
                        Self::recover_encoder(settings, &mut encoder, &mut excluded, error)?;
                    }
                }
            }
            let Some(audio) = &mut audio else { continue };
            if !received_video { continue; }
            if settings.microphone && !microphone_started {
                microphone_started = true;
                microphone_capture = Some(AudioCapture::start(settings.clone(), AudioInput::Microphone, None, epoch));
            }
            if settings.audio {
                let target = self.0.lock().unwrap().status.audio_target.clone();
                let desired = if settings.playback_source() == Source::Monitor || cfg!(target_os = "windows") { Some(None) }
                    else { target.map(Some) };
                if desired != previous_target {
                    audio_capture = desired.clone().map(|target| AudioCapture::start(settings.clone(), AudioInput::Playback, target, epoch));
                    previous_target = desired;
                    audio_warning = false;
                    let mut state = self.0.lock().unwrap();
                    state.status.audio = "connecting";
                    state.status.audio_notice = None;
                }
                if audio_capture.is_none() && !audio_warning {
                    self.audio_unavailable(AudioInput::Playback, settings.playback_source(), "Select the captured application's audio stream.");
                    audio_warning = true;
                }
            }
            for (input, capture) in [(AudioInput::Playback, &mut audio_capture), (AudioInput::Microphone, &mut microphone_capture)] {
                let Some(worker) = capture.as_ref() else { continue };
                if let Ok(Err(error)) = worker.result.try_recv() {
                    self.audio_unavailable(input, settings.playback_source(), &format!("{error:#}"));
                    audio_warning |= input == AudioInput::Playback;
                    *capture = None;
                    continue;
                }
                let mut received_audio = false;
                for sample in worker.samples.try_iter().take(16) {
                    if let Some(mixer) = &mut mixer {
                        mixer.push(input, sample);
                    } else {
                        audio.process(sample, |packet| self.push(packet, 1))?;
                    }
                    received_audio = true;
                }
                if received_audio {
                    let mut state = self.0.lock().unwrap();
                    match input {
                        AudioInput::Playback => { state.status.audio = "active"; state.status.audio_notice = None; }
                        AudioInput::Microphone => { state.status.microphone = "active"; state.status.microphone_notice = None; }
                    }
                }
            }
            if let Some(mixer) = &mut mixer {
                for sample in mixer.ready(epoch.elapsed().as_micros() as i64) {
                    audio.process(sample, |packet| self.push(packet, 1))?;
                }
            }
        }
        Ok(())
    }

    fn recover_encoder(settings: &Settings, encoder: &mut Option<VideoEncoder>,
                       excluded: &mut Vec<EncoderChoice>, error: anyhow::Error) -> Result<()> {
        if settings.encoder.is_some() { return Err(error.context("The selected encoder failed")); }
        let active = encoder.take().expect("encoder failure requires an active encoder");
        excluded.push(EncoderChoice { name: active.name, adapter: active.adapter });
        Ok(())
    }

    fn push(&self, packet: ffmpeg_next::Packet, index: usize) {
        let mut state = self.0.lock().unwrap();
        let cancel = state.cancel_export.clone();
        if let Some(ring) = &mut state.ring { ring.push(packet, index, &cancel); }
    }

    fn audio_unavailable(&self, input: AudioInput, source: Source, reason: &str) {
        let label = match (input, source) {
            (AudioInput::Microphone, _) => "Microphone",
            (AudioInput::Playback, Source::Window) => "Window audio",
            (AudioInput::Playback, Source::Monitor) => "System audio",
        };
        let message = format!("{label} is unavailable. {reason}");
        let mut state = self.0.lock().unwrap();
        match input {
            AudioInput::Playback => { state.status.audio = "unavailable"; state.status.audio_notice = Some(message.clone()); }
            AudioInput::Microphone => { state.status.microphone = "unavailable"; state.status.microphone_notice = Some(message.clone()); }
        }
        crate::platform::notify(&message);
    }
}

struct AudioCapture {
    stop: Arc<AtomicBool>,
    samples: mpsc::Receiver<Sound>,
    result: mpsc::Receiver<Result<()>>,
}

impl AudioCapture {
    fn start(settings: Settings, input: AudioInput, target: Option<String>, epoch: Instant) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (sender, samples) = mpsc::sync_channel(24);
        let (done, result) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let result = crate::platform::audio(&settings, input, target, &thread_stop, epoch, sender);
            let _ = done.send(result);
        });
        Self { stop, samples, result }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) { self.stop.store(true, Ordering::Release); }
}

pub fn sources(source: Source) -> Result<Vec<Choice>> { crate::platform::sources(source) }
pub fn audio_targets() -> Result<Vec<Choice>> { crate::platform::audio_targets() }
pub fn encoders(codec: crate::settings::Codec) -> Vec<Choice> { media::choices(codec) }
