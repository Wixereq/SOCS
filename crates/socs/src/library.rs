use crate::{media::AUDIO_RATE, ring::CLOCK};
use anyhow::{Context, Result, ensure};
use ffmpeg_next as av;
use av::{ChannelLayout, Dictionary, Packet, Rational, Rescale, codec, format::{self, Pixel, Sample, sample::Type}, frame, media, software};
use serde::Serialize;
use std::{fs, path::{Path, PathBuf}};

#[derive(Serialize)]
pub struct Clip {
    pub name: String,
    pub size: u64,
    pub duration_ms: i64,
    pub codec: String,
    pub width: i32,
    pub height: i32,
}

fn open(path: &Path) -> Result<format::context::Input> {
    let mut options = Dictionary::new();
    options.set("protocol_whitelist", "file");
    options.set("format_whitelist", "mov");
    options.set("enable_drefs", "0");
    Ok(format::input_with_dictionary(path, options)?)
}

pub fn resolve(directory: &Path, name: &str) -> Result<PathBuf> {
    ensure!(Path::new(name).file_name().and_then(|part| part.to_str()) == Some(name)
        && name.starts_with("SOCS-") && name.ends_with(".mp4"), "Invalid SOCS clip name");
    let path = directory.join(name);
    ensure!(path.symlink_metadata()?.file_type().is_file(), "Clip must be a regular file");
    Ok(path)
}

pub fn clips(directory: &Path) -> Result<Vec<Clip>> {
    av::init()?;
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut result = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(path) = resolve(directory, &name) else { continue };
        let Ok(input) = open(&path) else { continue };
        let Some(video) = input.streams().best(media::Type::Video) else { continue };
        let params = video.parameters();
        // Width and height are already present in the container; listing does not open a decoder.
        let (width, height) = unsafe { ((*params.as_ptr()).width, (*params.as_ptr()).height) };
        let size = path.metadata().map_or(0, |metadata| metadata.len());
        result.push(Clip { name, size, duration_ms: input.duration().max(0) / 1000,
            codec: params.id().name().into(), width, height });
    }
    result.sort_unstable_by(|a, b| b.name.cmp(&a.name));
    Ok(result)
}

pub enum SampleData {
    Video { timestamp_ms: u32, width: u32, height: u32, rgba: Vec<u8> },
    Audio { timestamp_ms: u32, stereo: Vec<u8> },
}

impl SampleData {
    pub fn to_bytes(self) -> Vec<u8> {
        let (kind, time, width, height, payload) = match self {
            Self::Video { timestamp_ms, width, height, rgba } => (1_u32, timestamp_ms, width, height, rgba),
            Self::Audio { timestamp_ms, stereo } => (2, timestamp_ms, AUDIO_RATE, 2, stereo),
        };
        let mut bytes = Vec::with_capacity(16 + payload.len());
        for value in [kind, time, width, height] { bytes.extend_from_slice(&value.to_le_bytes()); }
        bytes.extend_from_slice(&payload);
        bytes
    }
}

pub fn decode(path: &Path, seek_ms: u32, max_width: u32, include_audio: bool,
              mut present: impl FnMut(SampleData) -> bool) -> Result<()> {
    av::init()?;
    let mut input = open(path)?;
    let video = input.streams().best(media::Type::Video).context("Clip has no video")?;
    let video_index = video.index();
    let video_time = video.time_base();
    let mut video = codec::Context::from_parameters(video.parameters())?.decoder().video()?;
    let mut audio = if include_audio {
        input.streams().best(media::Type::Audio).map(|audio| -> Result<_> {
            let time = audio.time_base();
            let index = audio.index();
            let decoder = codec::Context::from_parameters(audio.parameters())?.decoder().audio()?;
            Ok((index, time, decoder))
        }).transpose()?
    } else { None };
    if seek_ms > 0 {
        let target = i64::from(seek_ms) * 1000;
        input.seek(target, ..target)?;
    }

    let mut rgba = frame::Video::empty();
    let mut scaler: Option<software::scaling::Context> = None;
    let mut resampler: Option<software::resampling::Context> = None;
    let mut picture = frame::Video::empty();
    let mut sound = frame::Audio::empty();
    let mut pcm = frame::Audio::empty();
    let timestamp = |value: Option<i64>, time: Rational| value.unwrap_or(0).rescale(time, CLOCK) / 1000;
    let mut pictures = |video: &mut codec::decoder::Video, present: &mut dyn FnMut(SampleData) -> bool| -> Result<bool> {
        while ready(video.receive_frame(&mut picture))? {
            let at = timestamp(picture.timestamp(), video_time);
            if at < i64::from(seek_ms) { continue; }
            let source_width = picture.width();
            let source_height = picture.height();
            ensure!(source_width > 0 && source_height > 0, "Invalid clip dimensions");
            let width = source_width.min(max_width.clamp(2, 2560));
            let height = ((u64::from(width) * u64::from(source_height) / u64::from(source_width)) as u32).max(1);
            ensure!(height <= 4320, "Unsupported clip dimensions");
            if scaler.as_ref().is_none_or(|scaler| {
                let input = scaler.input();
                input.width != source_width || input.height != source_height || input.format != picture.format()
            }) {
                scaler = Some(software::scaling::Context::get(picture.format(), source_width, source_height,
                    Pixel::RGBA, width, height, software::scaling::Flags::BILINEAR)?);
                rgba = frame::Video::new(Pixel::RGBA, width, height);
            }
            scaler.as_mut().unwrap().run(&picture, &mut rgba)?;
            let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
            for row in rgba.data(0).chunks(rgba.stride(0)).take(height as usize) {
                pixels.extend_from_slice(&row[..width as usize * 4]);
            }
            if !present(SampleData::Video { timestamp_ms: at as u32, width, height, rgba: pixels }) {
                return Ok(false);
            }
        }
        Ok(true)
    };

    let mut packet = Packet::empty();
    loop {
        match packet.read(&mut input) {
            Ok(()) if packet.stream() == video_index => {
                video.send_packet(&packet)?;
                if !pictures(&mut video, &mut present)? { return Ok(()); }
            }
            Ok(()) => {
                let Some((index, time, decoder)) = &mut audio else { continue };
                if packet.stream() != *index { continue; }
                decoder.send_packet(&packet)?;
                while ready(decoder.receive_frame(&mut sound))? {
                    let at = timestamp(sound.timestamp(), *time);
                    if at < i64::from(seek_ms) { continue; }
                    if resampler.as_ref().is_none_or(|context| context.input().rate != sound.rate()
                        || context.input().format != sound.format() || context.input().channel_layout != sound.channel_layout())
                    {
                        resampler = Some(software::resampling::Context::get(sound.format(), sound.channel_layout(),
                            sound.rate(), Sample::F32(Type::Packed), ChannelLayout::STEREO, AUDIO_RATE)?);
                    }
                    resampler.as_mut().unwrap().run(&sound, &mut pcm)?;
                    if pcm.samples() == 0 { continue; }
                    let data = pcm.plane::<(f32, f32)>(0).iter().flat_map(|(left, right)|
                        left.to_le_bytes().into_iter().chain(right.to_le_bytes())).collect();
                    if !present(SampleData::Audio { timestamp_ms: at as u32, stereo: data }) { return Ok(()); }
                    pcm = frame::Audio::empty();
                }
            }
            Err(av::Error::Eof) => break,
            Err(error) => return Err(error.into()),
        }
    }
    video.send_eof()?;
    let _ = pictures(&mut video, &mut present)?;
    Ok(())
}

fn ready(result: Result<(), av::Error>) -> Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(av::Error::Eof) => Ok(false),
        Err(av::Error::Other { errno }) if errno == av::error::EAGAIN => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub fn thumbnail(path: &Path) -> Result<Vec<u8>> {
    let mut picture = None;
    decode(path, 0, 320, false, |sample| { picture = Some(sample.to_bytes()); false })?;
    picture.context("Clip has no decodable picture")
}
