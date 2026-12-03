use anyhow::{Context, Result, ensure};
use ffmpeg_next::{Packet, Rational, codec, format};
use std::{collections::VecDeque, fs, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}};

pub(crate) const CLOCK: Rational = Rational(1, 1_000_000);

#[derive(Clone)]
pub(crate) struct Track {
    pub params: codec::Parameters,
    pub time_base: Rational,
}

struct Retained {
    packet: Packet,
    bytes: usize,
    used: Arc<AtomicUsize>,
}

impl Drop for Retained {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

struct Gop {
    start: i64,
    packets: Vec<Arc<Retained>>,
}

pub(crate) struct Ring {
    gops: VecDeque<Gop>,
    used: Arc<AtomicUsize>,
    max_bytes: usize,
    duration: i64,
    latest: i64,
    pub tracks: Vec<Track>,
}

pub(crate) struct Snapshot {
    tracks: Vec<Track>,
    packets: Vec<Arc<Retained>>,
    origin: i64,
}

impl Ring {
    pub fn new(max_bytes: usize, duration_seconds: u32, used: Arc<AtomicUsize>) -> Self {
        Self { gops: VecDeque::new(), used, max_bytes, duration: i64::from(duration_seconds) * 1_000_000,
            latest: 0, tracks: Vec::new() }
    }

    pub fn bytes(&self) -> usize { self.used.load(Ordering::Relaxed) }

    pub fn milliseconds(&self) -> u64 {
        self.gops.front().map_or(0, |gop| ((self.latest - gop.start).max(0) / 1000) as u64)
    }

    pub fn push(&mut self, mut packet: Packet, track: usize, cancel_export: &AtomicBool) {
        packet.set_stream(track);
        packet.rescale_ts(self.tracks[track].time_base, CLOCK);
        let Some(timestamp) = packet.dts().or_else(|| packet.pts()) else { return };
        let key = track == 0 && packet.is_key();
        if key {
            self.gops.push_back(Gop { start: timestamp, packets: Vec::new() });
        }
        let Some(current) = self.gops.back() else { return };
        if timestamp < current.start {
            // AAC can arrive after the next video keyframe due to encoder delay.
            if let Some(previous) = self.gops.iter().rev().nth(1) {
                if timestamp < previous.start { return }
            } else { return }
        }
        self.latest = self.latest.max(timestamp);
        while self.gops.front().is_some_and(|gop| self.latest - gop.start > self.duration) {
            self.gops.pop_front();
        }
        let bytes = packet.size()
            + packet.side_data().map(|side| side.data().len() + 32).sum::<usize>()
            + std::mem::size_of::<Retained>() + 96;
        while self.bytes().saturating_add(bytes) > self.max_bytes {
            if self.gops.pop_front().is_none() {
                cancel_export.store(true, Ordering::Release);
                return;
            }
        }
        let Some(gop) = self.gops.iter_mut().rev().find(|gop| timestamp >= gop.start) else { return };
        self.used.fetch_add(bytes, Ordering::Relaxed);
        gop.packets.push(Arc::new(Retained { packet, bytes, used: self.used.clone() }));
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let origin = self.gops.front().context("Waiting for the first replay keyframe")?.start;
        let mut packets: Vec<_> = self.gops.iter().flat_map(|gop| gop.packets.iter().cloned()).collect();
        ensure!(packets.iter().any(|entry| entry.packet.stream() == 0), "Replay has no video yet");
        packets.sort_by_key(|entry| (entry.packet.dts().unwrap_or(origin), entry.packet.stream()));
        Ok(Snapshot { tracks: self.tracks.clone(), packets, origin })
    }
}

impl Snapshot {
    pub fn write(self, directory: &Path, cancelled: &AtomicBool) -> Result<PathBuf> {
        fs::create_dir_all(directory)?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
        let final_path = directory.join(format!("SOCS-{stamp}.mp4"));
        let tempfile = tempfile::Builder::new().prefix(".socs-").suffix(".part").tempfile_in(directory)?;
        let mut output = format::output_as(tempfile.path(), "mp4")?;
        for track in self.tracks {
            let mut stream = output.add_stream(ffmpeg_next::encoder::find(codec::Id::None))?;
            stream.set_parameters(track.params);
            stream.set_time_base(track.time_base);
            // The MP4 muxer selects its own tag for each codec.
            unsafe { (*stream.parameters().as_mut_ptr()).codec_tag = 0 };
        }
        output.write_header()?;
        for entry in self.packets {
            ensure!(!cancelled.load(Ordering::Acquire), "Save cancelled to keep the replay within its memory budget");
            let mut packet = entry.packet.clone();
            let index = packet.stream();
            packet.set_dts(packet.dts().map(|value| value - self.origin));
            packet.set_pts(packet.pts().map(|value| value - self.origin));
            packet.rescale_ts(CLOCK, output.stream(index).context("Replay track is missing")?.time_base());
            packet.set_position(-1);
            packet.write_interleaved(&mut output)?;
        }
        output.write_trailer()?;
        drop(output);
        ensure!(!cancelled.load(Ordering::Acquire), "Save cancelled to keep the replay within its memory budget");
        tempfile.as_file().sync_all()?;
        tempfile.persist_noclobber(&final_path)?;
        Ok(final_path)
    }
}
