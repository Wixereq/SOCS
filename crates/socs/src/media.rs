use crate::{Choice, ring::Track, settings::{Codec, EncoderChoice, Settings}};
use anyhow::{Context, Result, anyhow, bail, ensure};
use ffmpeg_next as av;
use av::{ChannelLayout, Dictionary, Packet, Rational, codec, ffi, format::{Pixel, Sample, sample::Type}, frame, software};
use std::{ffi::CString, ptr};

pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: Pixel,
    pub data: Vec<u8>,
    pub timestamp_us: i64,
    #[cfg(target_os = "linux")]
    pub dma: Option<std::sync::Arc<crate::linux_dma::Plane>>,
}

impl Pixels {
    pub fn is_dma(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.dma.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }
}

pub(crate) struct Sound {
    pub data: Vec<[f32; 2]>,
    pub timestamp_us: i64,
}

pub(crate) struct BufferRef(pub(crate) *mut ffi::AVBufferRef);

impl Drop for BufferRef {
    fn drop(&mut self) {
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

pub(crate) fn check(code: i32) -> Result<()> {
    if code < 0 { Err(av::Error::from(code).into()) } else { Ok(()) }
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub choice: EncoderChoice,
    pub label: String,
    device: Option<(&'static str, String, Pixel)>,
}

impl Candidate {
    pub(crate) fn hardware(name: String, adapter: &str, description: &str,
                device: Option<(&'static str, String, Pixel)>) -> Self {
        Self {
            label: format!("{name} · {description}"),
            choice: EncoderChoice { name, adapter: adapter.to_owned() },
            device,
        }
    }

    fn software() -> Self {
        Self {
            choice: EncoderChoice { name: "libx264".into(), adapter: "cpu".into() },
            label: "H.264 · libx264 (CPU)".into(),
            device: None,
        }
    }
}

pub(crate) fn candidates(codec: Codec, software_fallback: bool) -> Vec<Candidate> {
    let mut result = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Ok(devices) = std::fs::read_dir("/sys/class/drm") {
            let mut devices: Vec<_> = devices.flatten()
                .filter(|device| device.file_name().to_string_lossy().starts_with("renderD"))
                .collect();
            devices.sort_by_key(|device| device.file_name());
            for device in devices {
                let name = device.file_name().to_string_lossy().into_owned();
                let path = format!("/dev/dri/{name}");
                let vendor = std::fs::read_to_string(device.path().join("device/vendor")).unwrap_or_default();
                if vendor.trim() == "0x8086" {
                    result.push(Candidate::hardware(format!("{}_qsv", codec.prefix()), &path, &name,
                        Some(("qsv", path.clone(), Pixel::QSV))));
                }
                result.push(Candidate::hardware(format!("{}_vaapi", codec.prefix()), &path, &name,
                    Some(("vaapi", path.clone(), Pixel::VAAPI))));
            }
        }
        // The driver remains the authority on whether a CUDA ordinal exists.
        for index in 0..cuda_device_count() {
            let adapter = format!("cuda:{index}");
            result.push(Candidate::hardware(format!("{}_nvenc", codec.prefix()), &adapter, &adapter,
                Some(("cuda", index.to_string(), Pixel::CUDA))));
        }
    }
    #[cfg(target_os = "windows")]
    result.extend(crate::platform::encoder_candidates(codec));
    if codec == Codec::H264 || software_fallback {
        result.push(Candidate::software());
    }
    result
}

#[cfg(target_os = "linux")]
fn cuda_device_count() -> i32 {
    // CUDA is supplied by the display driver. Keep it optional on other systems.
    unsafe {
        let handle = libc::dlopen(c"libcuda.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
        if handle.is_null() { return 0; }
        let init = libc::dlsym(handle, c"cuInit".as_ptr());
        let count = libc::dlsym(handle, c"cuDeviceGetCount".as_ptr());
        let mut devices = 0;
        if !init.is_null() && !count.is_null() {
            let init: unsafe extern "C" fn(u32) -> i32 = std::mem::transmute(init);
            let count: unsafe extern "C" fn(*mut i32) -> i32 = std::mem::transmute(count);
            if init(0) == 0 && count(&mut devices) != 0 { devices = 0; }
        }
        libc::dlclose(handle);
        devices
    }
}

pub(crate) fn choices(codec: Codec) -> Vec<Choice> {
    let settings = Settings { codec, ..Settings::default() };
    candidates(codec, false).into_iter().filter(|candidate|
        // A 128×128 probe is below the minimum frame size of some NVENC drivers.
        VideoEncoder::probe(candidate, &settings, 640, 360, Pixel::BGRA).is_ok()
    ).map(|candidate| Choice {
        id: format!("{}|{}", candidate.choice.name, candidate.choice.adapter),
        label: candidate.label,
    }).collect()
}

pub(crate) fn can_try_dma(settings: &Settings) -> bool {
    cfg!(target_os = "linux") && candidates(settings.codec, false).iter().any(|candidate| {
        candidate.choice.name.ends_with("_vaapi")
            && settings.encoder.as_ref().is_none_or(|manual| *manual == candidate.choice)
            && std::path::Path::new(&candidate.choice.adapter).exists()
            && av::encoder::find_by_name(&candidate.choice.name).is_some()
    })
}

pub(crate) struct VideoEncoder {
    encoder: codec::encoder::video::Encoder,
    cpu_input: Option<(frame::Video, software::scaling::Context)>,
    converted: frame::Video,
    hardware_frames: Option<BufferRef>,
    #[cfg(target_os = "linux")]
    dma_scaler: Option<crate::linux_dma::VaapiScaler>,
    input_size: (u32, u32, Pixel, bool),
    last_pts: Option<i64>,
    last_keyframe_request: Option<i64>,
    pub name: String,
    pub adapter: String,
}

impl VideoEncoder {
    pub fn select(settings: &Settings, frame: &Pixels, excluded: &[EncoderChoice]) -> Result<Self> {
        let candidates = candidates(settings.codec, settings.encoder.is_none());
        let mut failures = Vec::new();
        for candidate in candidates {
            if settings.encoder.as_ref().is_some_and(|choice| *choice != candidate.choice)
                || excluded.contains(&candidate.choice) || (frame.is_dma() && !candidate.choice.name.ends_with("_vaapi")) { continue; }
            let result = if frame.is_dma() { Ok(()) } else {
                Self::probe(&candidate, settings, frame.width, frame.height, frame.format)
            }
                .and_then(|_| Self::open(&candidate, settings, frame.width, frame.height, frame.format, frame.is_dma()))
                .and_then(|mut encoder| {
                    if frame.is_dma() {
                        // Verify this actual buffer against the adapter before committing to it.
                        encoder.convert_dma(frame, encoder.timestamp(frame.timestamp_us))?;
                    }
                    Ok(encoder)
                });
            match result {
                Ok(encoder) => return Ok(encoder),
                Err(error) => failures.push(format!("{}: {error:#}", candidate.label)),
            }
        }
        if failures.is_empty() { bail!("The selected encoder or adapter is unavailable"); }
        bail!("No working encoder. {}", failures.join("; "))
    }

    fn probe(candidate: &Candidate, settings: &Settings, width: u32, height: u32, pixel: Pixel) -> Result<()> {
        let mut encoder = Self::open(candidate, settings, width, height, pixel, false)?;
        let mut count = 0;
        for pts in 0..3 {
            count += encoder.send_converted(pts, &mut |_| Ok(()))?;
        }
        encoder.encoder.send_eof()?;
        count += encoder.receive(&mut |_| Ok(()))?;
        ensure!(count > 0, "Encoder produced no packets");
        Ok(())
    }

    fn open(candidate: &Candidate, settings: &Settings, width: u32, height: u32, pixel: Pixel, dma: bool) -> Result<Self> {
        ensure!(width >= 2 && height >= 2 && width <= 16384 && height <= 16384, "Unsupported capture frame size");
        let codec = av::encoder::find_by_name(&candidate.choice.name).context("Encoder is absent from FFmpeg")?;
        let mut encoder = codec::Context::new_with_codec(codec).encoder().video()?;
        let output_height = height.min(settings.max_height) & !1;
        let output_width = ((u64::from(width) * u64::from(output_height) / u64::from(height)) as u32 & !1).max(2);
        let upload_format = if candidate.device.is_some() { Pixel::NV12 } else { Pixel::YUV420P };
        let mut hardware_frames = None;
        #[cfg(target_os = "linux")]
        let mut dma_scaler = None;
        if let Some((kind, adapter, format)) = &candidate.device {
            let device = make_hardware_device(kind, adapter)?;
            if dma {
                #[cfg(target_os = "linux")]
                {
                    let import = make_hardware_frames(&device, kind, *format, pixel, width, height)?;
                    let mut scaler = crate::linux_dma::VaapiScaler::new(
                        import, width, height, output_width, output_height, settings.fps)?;
                    hardware_frames = Some(scaler.output_pool()?);
                    dma_scaler = Some(scaler);
                }
            } else {
                hardware_frames = Some(make_hardware_frames(&device, kind, *format,
                    upload_format, output_width, output_height)?);
            }
        }
        encoder.set_width(output_width);
        encoder.set_height(output_height);
        encoder.set_format(candidate.device.as_ref().map_or(upload_format, |device| device.2));
        if let Some(frames) = &hardware_frames {
            // The codec context takes ownership of its own reference to the frame pool.
            let reference = unsafe { ffi::av_buffer_ref(frames.0) };
            ensure!(!reference.is_null(), "Cannot retain the encoder frame pool");
            unsafe { (*encoder.as_mut_ptr()).hw_frames_ctx = reference };
        }
        encoder.set_time_base((1, settings.fps as i32));
        encoder.set_frame_rate(Some((settings.fps as i32, 1)));
        encoder.set_bit_rate(settings.bitrate_mbps as usize * 1_000_000);
        encoder.set_gop(settings.fps);
        encoder.set_max_b_frames(0);
        encoder.set_flags(codec::Flags::GLOBAL_HEADER | codec::Flags::CLOSED_GOP);
        let mut options = Dictionary::new();
        if candidate.choice.name == "libx264" {
            options.set("preset", "veryfast");
            options.set("tune", "zerolatency");
            options.set("forced-idr", "1");
            options.set("x264-params", "open-gop=0:scenecut=0");
        } else if candidate.choice.name.ends_with("_nvenc") {
            options.set("preset", "p4");
            options.set("tune", "ll");
            options.set("zerolatency", "1");
            options.set("delay", "0");
            options.set("forced-idr", "1");
        } else if candidate.choice.name.ends_with("_qsv") {
            options.set("async_depth", "1");
        } else if candidate.choice.name.ends_with("_amf") {
            options.set("usage", "lowlatency");
        }
        let encoder = encoder.open_as_with(codec, options)?;
        let (cpu_input, converted) = if dma {
            (None, frame::Video::empty())
        } else {
            let scaler = software::scaling::Context::get(pixel, width, height, upload_format,
                output_width, output_height, software::scaling::Flags::BILINEAR)?;
            let input = frame::Video::new(pixel, width, height);
            let mut converted = frame::Video::new(upload_format, output_width, output_height);
            // Initialize the synthetic capability probe with a black, neutral-chroma picture.
            for plane in 0..converted.planes() {
                converted.data_mut(plane).fill(if plane == 0 { 16 } else { 128 });
            }
            (Some((input, scaler)), converted)
        };
        Ok(Self {
            encoder, cpu_input, converted, hardware_frames, input_size: (width, height, pixel, dma),
            #[cfg(target_os = "linux")]
            dma_scaler,
            last_pts: None, last_keyframe_request: None,
            name: candidate.choice.name.clone(), adapter: candidate.choice.adapter.clone(),
        })
    }

    pub fn matches_input(&self, frame: &Pixels) -> bool {
        self.input_size == (frame.width, frame.height, frame.format, frame.is_dma())
    }

    pub fn frame_path(&self) -> &'static str {
        if self.uses_dma() { "DMA-BUF → VA-API" }
        else if self.adapter == "cpu" { "CPU frames" }
        else { "CPU frames → GPU upload" }
    }

    pub fn uses_dma(&self) -> bool { self.input_size.3 }

    pub fn track(&self) -> Track {
        Track { params: codec::Parameters::from(&self.encoder), time_base: self.encoder.time_base() }
    }

    fn timestamp(&self, timestamp_us: i64) -> i64 {
        timestamp_us.saturating_mul(i64::from(self.encoder.time_base().denominator())) / 1_000_000
    }

    fn convert_dma(&mut self, frame: &Pixels, pts: i64) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let scaler = self.dma_scaler.as_mut().context("Missing DMA-BUF converter")?;
            let plane = frame.dma.as_ref().context("Missing DMA-BUF frame")?;
            self.converted = scaler.convert(plane, frame.width, frame.height, pts)?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (frame, pts);
            bail!("DMA-BUF requires Linux")
        }
    }

    pub fn process(&mut self, frame: &Pixels, mut output: impl FnMut(Packet) -> Result<()>) -> Result<()> {
        let rate = i64::from(self.encoder.time_base().denominator());
        let pts = self.timestamp(frame.timestamp_us);
        if self.last_pts.is_some_and(|last| pts <= last) { return Ok(()); }
        if let Some((input, scaler)) = &mut self.cpu_input {
            let stride = input.stride(0);
            let width_bytes = frame.width as usize * 4;
            ensure!(frame.stride >= width_bytes
                && frame.data.len() >= (frame.height as usize - 1) * frame.stride + width_bytes,
                "Capture delivered an incomplete video frame");
            for (destination, source) in input.data_mut(0).chunks_mut(stride)
                .zip(frame.data.chunks(frame.stride)).take(frame.height as usize)
            {
                destination[..width_bytes].copy_from_slice(&source[..width_bytes]);
            }
            // A software encoder may keep a reference to the previous converted frame.
            check(unsafe { ffi::av_frame_make_writable(self.converted.as_mut_ptr()) })?;
            scaler.run(input, &mut self.converted)?;
        } else if self.converted.pts() != Some(pts) {
            self.convert_dma(frame, pts)?;
        }
        self.send_picture(pts, rate, &mut output)
    }

    pub fn repeat_if_stale(&mut self, timestamp_us: i64, mut output: impl FnMut(Packet) -> Result<()>) -> Result<()> {
        let rate = i64::from(self.encoder.time_base().denominator());
        let pts = self.timestamp(timestamp_us);
        if self.last_pts.is_some_and(|last| pts - last >= rate) {
            self.send_picture(pts, rate, &mut output)?;
        }
        Ok(())
    }

    fn send_picture(&mut self, pts: i64, rate: i64, output: &mut impl FnMut(Packet) -> Result<()>) -> Result<()> {
        let keyframe = self.last_keyframe_request.is_none_or(|last| pts - last >= rate);
        self.converted.set_kind(if keyframe { av::picture::Type::I } else { av::picture::Type::None });
        self.send_converted(pts, output)?;
        self.last_pts = Some(pts);
        if keyframe {
            self.last_keyframe_request = Some(pts);
        }
        Ok(())
    }

    fn send_converted(&mut self, pts: i64, output: &mut impl FnMut(Packet) -> Result<()>) -> Result<usize> {
        self.converted.set_pts(Some(pts));
        if self.input_size.3 {
            self.encoder.send_frame(&self.converted)?;
            return self.receive(output);
        }
        if let Some(pool) = &self.hardware_frames {
            let mut hardware = frame::Video::empty();
            // FFmpeg allocates and owns the surface referenced by this AVFrame.
            unsafe {
                check(ffi::av_hwframe_get_buffer(pool.0, hardware.as_mut_ptr(), 0))?;
                check(ffi::av_hwframe_transfer_data(hardware.as_mut_ptr(), self.converted.as_ptr(), 0))?;
            }
            hardware.set_pts(Some(pts));
            hardware.set_kind(self.converted.kind());
            self.encoder.send_frame(&hardware)?;
        } else {
            self.encoder.send_frame(&self.converted)?;
        }
        self.receive(output)
    }

    fn receive(&mut self, output: &mut impl FnMut(Packet) -> Result<()>) -> Result<usize> {
        let mut count = 0;
        loop {
            let mut packet = Packet::empty();
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {
                    if packet.duration() == 0 { packet.set_duration(1); }
                    count += 1;
                    output(packet)?;
                }
                Err(av::Error::Eof) => return Ok(count),
                Err(av::Error::Other { errno }) if errno == av::error::EAGAIN => return Ok(count),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn make_hardware_device(kind: &str, adapter: &str) -> Result<BufferRef> {
    let type_name = CString::new(kind)?;
    let adapter = CString::new(adapter)?;
    let mut device = BufferRef(ptr::null_mut());
    let mut options = Dictionary::new();
    let mut device_name = adapter.as_ptr();
    if kind == "qsv" {
        options.set("child_device", adapter.to_str()?);
        #[cfg(target_os = "windows")]
        options.set("child_device_type", "d3d11va");
        #[cfg(target_os = "linux")]
        options.set("child_device_type", "vaapi");
        device_name = c"hw".as_ptr();
    }
    unsafe {
        let device_type = ffi::av_hwdevice_find_type_by_name(type_name.as_ptr());
        check(ffi::av_hwdevice_ctx_create(&mut device.0, device_type, device_name, options.as_mut_ptr(), 0))
            .with_context(|| format!("Cannot initialize {kind} on {}", adapter.to_string_lossy()))?;
    }
    Ok(device)
}

fn make_hardware_frames(device: &BufferRef, kind: &str, format: Pixel, software_format: Pixel,
                        width: u32, height: u32) -> Result<BufferRef> {
    // Both the device and the frame pool are released by BufferRef.
    unsafe {
        let frames = BufferRef(ffi::av_hwframe_ctx_alloc(device.0));
        ensure!(!frames.0.is_null(), "Cannot allocate hardware frame pool");
        let context = &mut *((*frames.0).data.cast::<ffi::AVHWFramesContext>());
        context.format = format.into();
        context.sw_format = software_format.into();
        context.width = width as i32;
        context.height = height as i32;
        if kind == "qsv" { context.initial_pool_size = 16; }
        check(ffi::av_hwframe_ctx_init(frames.0))?;
        Ok(frames)
    }
}

pub(crate) const AUDIO_RATE: u32 = 48_000;
pub(crate) struct AudioEncoder {
    encoder: codec::encoder::audio::Encoder,
    buffer: std::collections::VecDeque<[f32; 2]>,
    next_pts: Option<i64>,
}

impl AudioEncoder {
    pub fn open() -> Result<Self> {
        let codec = av::encoder::find_by_name("aac").context("FFmpeg AAC encoder is missing")?;
        let mut encoder = codec::Context::new_with_codec(codec).encoder().audio()?;
        encoder.set_rate(AUDIO_RATE as i32);
        encoder.set_format(Sample::F32(Type::Planar));
        encoder.set_channel_layout(ChannelLayout::STEREO);
        encoder.set_bit_rate(160_000);
        encoder.set_time_base((1, AUDIO_RATE as i32));
        encoder.set_flags(codec::Flags::GLOBAL_HEADER);
        let encoder = encoder.open_as(codec)?;
        Ok(Self { encoder, buffer: Default::default(), next_pts: None })
    }

    pub fn track(&self) -> Track {
        Track { params: codec::Parameters::from(&self.encoder), time_base: Rational(1, AUDIO_RATE as i32) }
    }

    pub fn process(&mut self, sound: Sound, mut output: impl FnMut(Packet)) -> Result<()> {
        let start = (sound.timestamp_us * i64::from(AUDIO_RATE) / 1_000_000).max(0);
        let pts = self.next_pts.get_or_insert(start);
        let buffered_end = *pts + self.buffer.len() as i64;
        let gap = start - buffered_end;
        if gap > i64::from(AUDIO_RATE) {
            self.buffer.clear();
            *pts = start;
        } else if gap > 2_400 {
            self.buffer.extend(std::iter::repeat_n([0.0, 0.0], gap as usize));
        }
        self.buffer.extend(sound.data);
        let samples = self.encoder.frame_size().max(1) as usize;
        while self.buffer.len() >= samples {
            let mut audio = frame::Audio::new(Sample::F32(Type::Planar), samples, ChannelLayout::STEREO);
            audio.set_rate(AUDIO_RATE);
            audio.set_pts(Some(*pts));
            for (index, sample) in self.buffer.drain(..samples).enumerate() {
                audio.plane_mut::<f32>(0)[index] = sample[0];
                audio.plane_mut::<f32>(1)[index] = sample[1];
            }
            *pts += samples as i64;
            self.encoder.send_frame(&audio)?;
            loop {
                let mut packet = Packet::empty();
                match self.encoder.receive_packet(&mut packet) {
                    Ok(()) => output(packet),
                    Err(av::Error::Other { errno }) if errno == av::error::EAGAIN => break,
                    Err(error) => return Err(anyhow!(error)),
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{library::{self, SampleData}, ring::Ring};
    use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize}};

    #[test]
    fn static_capture_keeps_a_decodable_replay() -> Result<()> {
        av::init()?;
        let settings = Settings { encoder: Some(Candidate::software().choice), fps: 30, ..Settings::default() };
        let picture = Pixels {
            width: 128, height: 128, stride: 512, format: Pixel::BGRA,
            data: vec![128; 128 * 512], timestamp_us: 0,
            #[cfg(target_os = "linux")]
            dma: None,
        };
        let mut video = VideoEncoder::select(&settings, &picture, &[])?;
        let mut ring = Ring::new(1024 * 1024, 2, Default::default());
        ring.tracks.push(video.track());
        let cancelled = AtomicBool::new(false);
        let mut keys = 0;
        let mut record = |packet: Packet| {
            keys += usize::from(packet.is_key());
            ring.push(packet, 0, &cancelled);
            Ok(())
        };
        video.process(&picture, &mut record)?;
        for half_second in 1..=12 {
            video.repeat_if_stale(half_second * 500_000, &mut record)?;
        }
        assert_eq!(keys, 7, "unchanged frames are encoded once per second as keyframes");
        assert_eq!(ring.milliseconds(), 2_000);
        let directory = tempfile::tempdir()?;
        let path = ring.snapshot()?.write(directory.path(), &cancelled)?;
        let mut movie = av::format::input(&path)?;
        assert!(movie.packets().next().unwrap().1.is_key());
        Ok(())
    }

    #[test]
    fn replay_remux_round_trip_with_audio() -> Result<()> {
        av::init()?;
        av::log::set_level(av::log::Level::Error);
        let settings = Settings { encoder: Some(Candidate::software().choice), fps: 30, ..Settings::default() };
        let mut picture = Pixels {
            width: 128, height: 128, stride: 512, format: Pixel::BGRA,
            data: vec![128; 128 * 512], timestamp_us: 0,
            #[cfg(target_os = "linux")]
            dma: None,
        };
        let mut video = VideoEncoder::select(&settings, &picture, &[])?;
        let mut audio = AudioEncoder::open()?;
        let limit = 512 * 1024;
        let mut ring = Ring::new(limit, 2, Arc::new(AtomicUsize::new(0)));
        ring.tracks.extend([video.track(), audio.track()]);
        let cancel = AtomicBool::new(false);
        for sequence in 0..105 {
            picture.timestamp_us = sequence * 1_000_000 / 30;
            video.process(&picture, |packet| { ring.push(packet, 0, &cancel); Ok(()) })?;
            let sound = Sound { data: vec![[0.08, 0.1]; 1600], timestamp_us: picture.timestamp_us };
            audio.process(sound, |packet| ring.push(packet, 1, &cancel))?;
        }
        assert!(ring.milliseconds() <= 2_000);
        assert!(ring.bytes() <= limit);
        let directory = tempfile::tempdir()?;
        let path = ring.snapshot()?.write(directory.path(), &cancel)?;
        let mut input = av::format::input(&path)?;
        let video = input.streams().best(av::media::Type::Video).unwrap().index();
        let first = input.packets().find(|(stream, _)| stream.index() == video).unwrap().1;
        assert!(first.is_key());
        let clips = library::clips(directory.path())?;
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].codec, "h264");
        let (mut video_count, mut audio_count) = (0, 0);
        library::decode(&path, 100, 128, true, |item| {
            match item {
                SampleData::Video { timestamp_ms, .. } => { assert!(timestamp_ms >= 100); video_count += 1; }
                SampleData::Audio { timestamp_ms, .. } => { assert!(timestamp_ms >= 100); audio_count += 1; }
            }
            true
        })?;
        assert!(video_count > 0 && audio_count > 0);
        Ok(())
    }
}
