use crate::media::{AUDIO_RATE, Sound};
use std::collections::BTreeMap;

const BLOCK_SAMPLES: i64 = AUDIO_RATE as i64 / 50;
const MIX_DELAY_US: i64 = 120_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioInput {
    Playback,
    Microphone,
}

#[derive(Default)]
pub(crate) struct AudioMixer {
    blocks: BTreeMap<i64, Vec<[f32; 2]>>,
    next_sample: [Option<i64>; 2],
    emitted_until: i64,
}

fn sample_index(timestamp_us: i64) -> i64 {
    timestamp_us.saturating_mul(i64::from(AUDIO_RATE)) / 1_000_000
}

impl AudioMixer {
    pub fn push(&mut self, input: AudioInput, sound: Sound) {
        let cursor = &mut self.next_sample[usize::from(input == AudioInput::Microphone)];
        let observed = sample_index(sound.timestamp_us);
        // Callback times can jitter by a chunk. Keep contiguous samples together.
        let start = cursor
            .filter(|expected| (*expected - observed).abs() <= BLOCK_SAMPLES)
            .unwrap_or(observed);
        *cursor = Some(start + sound.data.len() as i64);

        let skip = (self.emitted_until - start).clamp(0, sound.data.len() as i64) as usize;
        let mut position = start + skip as i64;
        let mut remaining = &sound.data[skip..];
        while !remaining.is_empty() {
            let block_start = position.div_euclid(BLOCK_SAMPLES) * BLOCK_SAMPLES;
            let block = self
                .blocks
                .entry(block_start)
                .or_insert_with(|| vec![[0.0; 2]; BLOCK_SAMPLES as usize]);
            let offset = (position - block_start) as usize;
            let count = (block.len() - offset).min(remaining.len());
            for (mixed, sample) in block[offset..offset + count].iter_mut().zip(remaining) {
                mixed[0] += sample[0];
                mixed[1] += sample[1];
            }
            position += count as i64;
            remaining = &remaining[count..];
        }
    }

    pub fn ready(&mut self, now_us: i64) -> impl Iterator<Item = Sound> + '_ {
        let cutoff = sample_index(now_us - MIX_DELAY_US);
        std::iter::from_fn(move || {
            let (&start, _) = self.blocks.first_key_value()?;
            if start + BLOCK_SAMPLES > cutoff {
                return None;
            }
            let (_, mut data) = self.blocks.pop_first().expect("ready mix block");
            self.emitted_until = start + BLOCK_SAMPLES;
            for sample in &mut data {
                sample[0] = sample[0].clamp(-1.0, 1.0);
                sample[1] = sample[1].clamp(-1.0, 1.0);
            }
            Some(Sound {
                data,
                timestamp_us: start * 1_000_000 / i64::from(AUDIO_RATE),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_microphone_and_playback_and_drops_late_samples() {
        let mut mixer = AudioMixer::default();
        mixer.push(
            AudioInput::Playback,
            Sound {
                data: vec![[0.7, -0.5]; 960],
                timestamp_us: 0,
            },
        );
        mixer.push(
            AudioInput::Microphone,
            Sound {
                data: vec![[0.6, 0.25]; 960],
                timestamp_us: 10_000,
            },
        );
        assert!(mixer.ready(139_000).next().is_none());

        let mixed: Vec<_> = mixer.ready(160_000).collect();
        assert_eq!(mixed.len(), 2);
        assert_eq!(mixed[0].data[0], [0.7, -0.5]);
        assert_eq!(mixed[0].data[480], [1.0, -0.25]);
        assert_eq!(mixed[1].timestamp_us, 20_000);
        assert_eq!(mixed[1].data[0], [0.6, 0.25]);

        mixer.push(
            AudioInput::Playback,
            Sound {
                data: vec![[0.9, 0.9]; 960],
                timestamp_us: 0,
            },
        );
        assert!(mixer.ready(1_000_000).next().is_none());
    }
}
