//! Silence around the voice of a take.
//!
//! Recognition misses the first and last words of a short take whose sound
//! starts or ends abruptly: « On se voit demain » cut close came back as
//! « On se voit de », and as itself with silence around it
//! (`examples/short_take_probe.rs`). The silence is not recorded, it is added
//! on the way to the encoder: it costs no wait and no room in the capture ring.

use crate::ports::PcmRate;
use bytes::Bytes;
use rambler_engine::{AudioSource, SourceError, SourceFuture};

const LEAD_MS: usize = 200;
const TAIL_MS: usize = 300;

pub(super) struct Padded<S> {
    inner: S,
    rate: PcmRate,
    /// First sound, held back while the leading silence goes out.
    held: Option<Bytes>,
    started: bool,
    ended: bool,
}

impl<S> Padded<S> {
    pub(super) fn new(inner: S, rate: PcmRate) -> Self {
        Self {
            inner,
            rate,
            held: None,
            started: false,
            ended: false,
        }
    }

    fn silence(&self, ms: usize) -> Bytes {
        Bytes::from(vec![0; self.rate.hz() as usize / 1000 * ms * 2])
    }
}

impl<S: AudioSource> AudioSource for Padded<S> {
    fn next(&mut self) -> SourceFuture<'_, Result<Option<Bytes>, SourceError>> {
        // One await, and state changes only after it: dropping the future
        // loses nothing.
        Box::pin(async move {
            if let Some(held) = self.held.take() {
                return Ok(Some(held));
            }
            if self.ended {
                return Ok(None);
            }
            match self.inner.next().await? {
                Some(sound) if !self.started && !sound.is_empty() => {
                    self.started = true;
                    self.held = Some(sound);
                    Ok(Some(self.silence(LEAD_MS)))
                }
                Some(sound) => Ok(Some(sound)),
                None => {
                    self.ended = true;
                    // A take without any sound stays empty.
                    Ok(self.started.then(|| self.silence(TAIL_MS)))
                }
            }
        })
    }

    fn close(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        self.held = None;
        self.ended = true;
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rambler_engine::StreamAudio;

    async fn drain(chunks: Vec<Bytes>, rate: PcmRate) -> Vec<Bytes> {
        let source = StreamAudio::new(futures_util::stream::iter(chunks.into_iter().map(Ok)));
        let mut padded = Padded::new(source, rate);
        let mut out = Vec::new();
        while let Some(chunk) = padded.next().await.unwrap() {
            out.push(chunk);
        }
        assert!(padded.next().await.unwrap().is_none(), "the end is sticky");
        out
    }

    #[tokio::test]
    async fn silence_surrounds_the_untouched_voice() {
        for (rate, per_ms) in [(PcmRate::Hz16000, 32), (PcmRate::Hz48000, 96)] {
            let voice = [Bytes::from_static(&[1, 2]), Bytes::from_static(&[3, 4])];
            let out = drain(voice.to_vec(), rate).await;
            assert_eq!(out.len(), 4);
            assert_eq!(out[0], vec![0; LEAD_MS * per_ms]);
            assert_eq!(out[1..3], voice);
            assert_eq!(out[3], vec![0; TAIL_MS * per_ms]);
        }
    }

    #[tokio::test]
    async fn a_take_without_sound_stays_empty() {
        assert!(drain(vec![], PcmRate::Hz16000).await.is_empty());
    }
}
