//! How loud each stretch of a take is, and nothing else about it.
//!
//! The service may answer without any text for a stretch in which the person
//! did speak (`docs/engine.md`). Compared with the stretches that have a text,
//! its loudness tells that apart from a pause.

use crate::ports::PcmRate;
use bytes::Bytes;
use rambler_engine::{AudioSource, SourceError, SourceFuture};
use std::{
    ops::Range,
    sync::{Arc, Mutex, PoisonError},
};

const BLOCKS_PER_SECOND: usize = 10;
/// Ranges are counted at the rate of the encoder, whatever the microphone.
const RANGE_BLOCK: u64 = 16_000 / BLOCKS_PER_SECOND as u64;
/// Two seconds: a cough or a door is shorter, a sentence is not.
const VOICE_BLOCKS: usize = 2 * BLOCKS_PER_SECOND;

/// Loudness (RMS) of each tenth of a second since the start of the take.
#[derive(Default)]
pub(super) struct Meter(Mutex<Vec<u16>>);

impl Meter {
    /// The loudness that `range` reaches for two seconds in all; 0 when it is
    /// shorter than that.
    pub(super) fn level(&self, range: &Range<u64>) -> u16 {
        let blocks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let block = |sample: u64| {
            usize::try_from(sample / RANGE_BLOCK).map_or(blocks.len(), |at| at.min(blocks.len()))
        };
        let (start, end) = (block(range.start), block(range.end));
        let mut heard = blocks[start..end.max(start)].to_vec();
        heard.sort_unstable_by(|a, b| b.cmp(a));
        heard.get(VOICE_BLOCKS - 1).copied().unwrap_or(0)
    }
}

pub(super) struct Metered<S> {
    inner: S,
    meter: Arc<Meter>,
    block: usize,
    samples: usize,
    energy: f64,
}

impl<S> Metered<S> {
    pub(super) fn new(inner: S, rate: PcmRate, meter: Arc<Meter>) -> Self {
        Self {
            inner,
            meter,
            block: rate.hz() as usize / BLOCKS_PER_SECOND,
            samples: 0,
            energy: 0.0,
        }
    }

    /// Whole 16-bit samples, as every source of this pipeline delivers them.
    fn measure(&mut self, sound: &[u8]) {
        for &sample in sound.as_chunks::<2>().0 {
            let sample = f64::from(i16::from_le_bytes(sample));
            self.energy += sample * sample;
            self.samples += 1;
            if self.samples == self.block {
                let rms = (self.energy / self.block as f64).sqrt() as u16;
                self.meter
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(rms);
                self.samples = 0;
                self.energy = 0.0;
            }
        }
    }
}

impl<S: AudioSource> AudioSource for Metered<S> {
    fn next(&mut self) -> SourceFuture<'_, Result<Option<Bytes>, SourceError>> {
        Box::pin(async move {
            let sound = self.inner.next().await?;
            if let Some(sound) = &sound {
                self.measure(sound);
            }
            Ok(sound)
        })
    }

    fn close(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spoken_stretch_is_louder_than_a_pause_or_a_short_noise() {
        for rate in [PcmRate::Hz16000, PcmRate::Hz48000] {
            let meter = Arc::new(Meter::default());
            let mut input = Metered::new((), rate, meter.clone());
            let mut seconds = |seconds: usize, sample: i16| {
                let samples = rate.hz() as usize * seconds;
                input.measure(&sample.to_le_bytes().repeat(samples));
            };
            seconds(3, 1_000); // Voice.
            seconds(3, 20); // Pause.
            seconds(1, 9_000); // A door,
            seconds(2, 20); // then nothing.
            let level = |from: u64, to: u64| meter.level(&(from * 16_000..to * 16_000));
            assert_eq!(level(0, 3), 1_000);
            assert_eq!(level(3, 6), 20);
            assert_eq!(level(6, 9), 20);
            // Too short to tell, or not received.
            assert_eq!(level(0, 1), 0);
            assert_eq!(level(20, 30), 0);
        }
    }
}
