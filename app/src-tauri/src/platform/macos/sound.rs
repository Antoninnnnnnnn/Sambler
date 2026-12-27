//! Subtle non-blocking audio earcons (start / stop / error chimes) on macOS.
//!
//! Synthesizes the same subtle fade-in/fade-out pitch glides as Windows and
//! Linux on a dedicated `sambler-earcon` worker thread, so callers never block
//! and missing audio outputs fail silently.

use crate::platform::Earcon;
use cpal::{
    StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    f64::consts::PI,
    sync::{OnceLock, mpsc},
    thread,
    time::Duration,
};

/// Earcons waiting behind the one that plays; any more are dropped.
const QUEUE: usize = 2;
const BUILD_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN_TAIL: Duration = Duration::from_millis(35);

static PLAYER: OnceLock<mpsc::SyncSender<Earcon>> = OnceLock::new();

/// Play an earcon asynchronously without blocking the caller.
/// Safe to call even if no audio output device exists.
pub fn play(kind: Earcon) {
    let player = PLAYER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let _ = thread::Builder::new()
            .name("sambler-earcon".into())
            .spawn(move || {
                while let Ok(kind) = rx.recv() {
                    let _ = play_blocking(kind);
                }
            });
        tx
    });
    let _ = player.try_send(kind);
}

/// `None` as soon as the output device refuses anything.
fn play_blocking(kind: Earcon) -> Option<()> {
    let device = cpal::default_host().default_output_device()?;
    // The current format, so that the hardware clock never changes.
    let config: StreamConfig = device.default_output_config().ok()?.config();
    let channels = usize::from(config.channels);
    if config.sample_rate == 0 || channels == 0 {
        return None;
    }
    let mono = synthesize(kind, config.sample_rate);
    let duration = Duration::from_secs_f64(mono.len() as f64 / f64::from(config.sample_rate));

    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let failed_tx = done_tx.clone();
    let mut position = 0;
    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _| {
                if fill_output(out, channels, &mono, &mut position) {
                    let _ = done_tx.try_send(());
                }
            },
            move |_| {
                let _ = failed_tx.try_send(());
            },
            Some(BUILD_TIMEOUT),
        )
        .ok()?;
    stream.play().ok()?;

    let _ = done_rx.recv_timeout(duration + Duration::from_millis(500));
    // Give the hardware buffer a moment to drain the trailing silence cleanly
    // to zero-crossing before closing the stream.
    thread::sleep(DRAIN_TAIL);
    Some(())
}

/// Copy the next samples to every channel, then silence. `true` once all of
/// `mono` has been written.
fn fill_output(out: &mut [f32], channels: usize, mono: &[f32], position: &mut usize) -> bool {
    for frame in out.chunks_mut(channels) {
        frame.fill(mono.get(*position).copied().unwrap_or(0.0));
        *position = (*position + 1).min(mono.len());
    }
    *position >= mono.len()
}

/// A pitch glide with raised-cosine fades and a light second harmonic.
struct Glide {
    ms: u32,
    from_hz: f64,
    to_hz: f64,
    gain: f64,
    harmonic: f64,
    fade_in_ms: f64,
    fade_out_ms: f64,
}

fn glide(kind: Earcon) -> Glide {
    match kind {
        // Warm rising fifth (D5 -> A5) at ~ -18 dBFS.
        Earcon::Start => Glide {
            ms: 45,
            from_hz: 587.33,
            to_hz: 880.0,
            gain: 0.125,
            harmonic: 0.18,
            fade_in_ms: 7.0,
            fade_out_ms: 12.0,
        },
        // Soft falling fifth (G5 -> C5) at ~ -19 dBFS.
        Earcon::Stop => Glide {
            ms: 40,
            from_hz: 783.99,
            to_hz: 523.25,
            gain: 0.11,
            harmonic: 0.14,
            fade_in_ms: 6.0,
            fade_out_ms: 12.0,
        },
        // Gentle muted low descending tone (E4 -> B3) at ~ -18 dBFS.
        Earcon::Error => Glide {
            ms: 65,
            from_hz: 329.63,
            to_hz: 246.94,
            gain: 0.125,
            harmonic: 0.10,
            fade_in_ms: 8.0,
            fade_out_ms: 16.0,
        },
    }
}

fn synthesize(kind: Earcon, sample_rate: u32) -> Vec<f32> {
    let glide = glide(kind);
    let rate = f64::from(sample_rate);
    let total = (u64::from(sample_rate) * u64::from(glide.ms) / 1000) as usize;
    let last = total.saturating_sub(1) as f64;
    let fade_in = (rate * glide.fade_in_ms / 1000.0).max(1.0);
    let fade_out = (rate * glide.fade_out_ms / 1000.0).max(1.0);
    // Raised cosine from 0 to 1, then flat.
    let rise = |x: f64| 0.5 - 0.5 * (PI * x.min(1.0)).cos();

    let mut phase = 0.0_f64;
    (0..total)
        .map(|i| {
            let i = i as f64;
            let freq = glide.from_hz + (glide.to_hz - glide.from_hz) * rise(i / last.max(1.0));
            phase += 2.0 * PI * freq / rate;
            let envelope = rise(i / fade_in) * rise((last - i) / fade_out);
            let wave =
                (phase.sin() + glide.harmonic * (2.0 * phase).sin()) / (1.0 + glide.harmonic);
            (wave * envelope * glide.gain) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_earcons_have_expected_lengths_and_soft_envelopes() {
        for (kind, ms) in [(Earcon::Start, 45), (Earcon::Stop, 40), (Earcon::Error, 65)] {
            for rate in [44_100_u32, 48_000] {
                let samples = synthesize(kind, rate);
                assert_eq!(samples.len(), rate as usize * ms / 1000);
                assert_eq!(samples[0], 0.0);
                assert_eq!(*samples.last().unwrap(), 0.0);
                let peak = samples.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
                assert!(peak > 0.05 && peak < 0.2, "{kind:?} peak={peak}");
            }
        }
    }

    #[test]
    fn output_copies_each_sample_to_every_channel_then_stays_silent() {
        let mut position = 0;
        let mut out = [9.0_f32; 4];
        assert!(!fill_output(&mut out, 2, &[0.1, 0.2, 0.3], &mut position));
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2]);
        assert!(fill_output(&mut out, 2, &[0.1, 0.2, 0.3], &mut position));
        assert_eq!(out, [0.3, 0.3, 0.0, 0.0]);
        assert!(fill_output(&mut out, 2, &[0.1, 0.2, 0.3], &mut position));
        assert_eq!(out, [0.0; 4]);
    }
}
