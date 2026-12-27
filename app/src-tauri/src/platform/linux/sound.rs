//! Subtle non-blocking audio earcons (start / stop / error chimes) on Linux via CPAL.
//!
//! Synthesizes the same subtle fade-in/fade-out pitch glides as Windows on a
//! dedicated `sambler-earcon` worker thread so callers never block and missing
//! audio outputs fail silently.

use crate::platform::Earcon;
use cpal::{
    SampleFormat, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    f64::consts::PI,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const REFERENCE_RATE: u32 = 48_000;
const DRAIN_TAIL_MS: u64 = 35;

static START_48K: OnceLock<Arc<[f32]>> = OnceLock::new();
static STOP_48K: OnceLock<Arc<[f32]>> = OnceLock::new();
static ERROR_48K: OnceLock<Arc<[f32]>> = OnceLock::new();
static PLAYER_TX: OnceLock<mpsc::SyncSender<Earcon>> = OnceLock::new();

/// Play an earcon asynchronously without blocking the caller.
/// Safe to call even if no audio output device exists.
pub fn play(kind: Earcon) {
    let _ = samples_for(kind, REFERENCE_RATE);
    let tx = PLAYER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Earcon>(2);
        let _ = thread::Builder::new()
            .name("sambler-earcon".into())
            .spawn(move || {
                while let Ok(earcon) = rx.recv() {
                    play_blocking(earcon);
                }
            });
        tx
    });
    let _ = tx.try_send(kind);
}

fn play_blocking(kind: Earcon) {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return;
    };
    let Ok(default_cfg) = device.default_output_config() else {
        return;
    };
    let sample_rate = default_cfg.sample_rate();
    let channels = usize::from(default_cfg.channels());
    if sample_rate == 0 || channels == 0 {
        return;
    }

    let sample_format = default_cfg.sample_format();
    let stream_config: StreamConfig = default_cfg.config();
    let mono = samples_for(kind, sample_rate);
    let duration_ms = (mono.len() as u64 * 1000 / u64::from(sample_rate)).max(20);

    let cursor = Arc::new(AtomicUsize::new(0));
    let notified = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);

    let err_tx = done_tx.clone();
    let err_notified = notified.clone();
    let err_cb = move |_err| {
        if !err_notified.swap(true, Ordering::AcqRel) {
            let _ = err_tx.try_send(());
        }
    };

    let build_timeout = Some(Duration::from_secs(2));
    let stream = match sample_format {
        SampleFormat::F32 => {
            let mono = mono.clone();
            let cursor = cursor.clone();
            let notified = notified.clone();
            let done_tx = done_tx.clone();
            device.build_output_stream(
                stream_config,
                move |out: &mut [f32], _| {
                    fill_output(out, channels, &mono, &cursor, &notified, &done_tx, |s| s);
                },
                err_cb,
                build_timeout,
            )
        }
        SampleFormat::I16 => {
            let mono = mono.clone();
            let cursor = cursor.clone();
            let notified = notified.clone();
            let done_tx = done_tx.clone();
            device.build_output_stream(
                stream_config,
                move |out: &mut [i16], _| {
                    fill_output(out, channels, &mono, &cursor, &notified, &done_tx, |s| {
                        (s * 32767.0).round().clamp(-32768.0, 32767.0) as i16
                    });
                },
                err_cb,
                build_timeout,
            )
        }
        SampleFormat::I32 => {
            let mono = mono.clone();
            let cursor = cursor.clone();
            let notified = notified.clone();
            let done_tx = done_tx.clone();
            device.build_output_stream(
                stream_config,
                move |out: &mut [i32], _| {
                    fill_output(out, channels, &mono, &cursor, &notified, &done_tx, |s| {
                        (f64::from(s) * 2_147_483_647.0)
                            .round()
                            .clamp(i32::MIN as f64, i32::MAX as f64) as i32
                    });
                },
                err_cb,
                build_timeout,
            )
        }
        SampleFormat::U16 => {
            let mono = mono.clone();
            let cursor = cursor.clone();
            let notified = notified.clone();
            let done_tx = done_tx.clone();
            device.build_output_stream(
                stream_config,
                move |out: &mut [u16], _| {
                    fill_output(out, channels, &mono, &cursor, &notified, &done_tx, |s| {
                        (s * 32767.0 + 32768.0).round().clamp(0.0, 65535.0) as u16
                    });
                },
                err_cb,
                build_timeout,
            )
        }
        _ => return,
    };

    let Ok(stream) = stream else {
        return;
    };
    if stream.play().is_err() {
        return;
    }

    let _ = done_rx.recv_timeout(Duration::from_millis(duration_ms + 500));
    // Give the backend hardware buffer a moment to drain the trailing silence
    // cleanly to zero-crossing before closing the stream.
    thread::sleep(Duration::from_millis(DRAIN_TAIL_MS));
    drop(stream);
}

fn fill_output<T: Copy>(
    out: &mut [T],
    channels: usize,
    mono: &[f32],
    cursor: &AtomicUsize,
    notified: &AtomicBool,
    done_tx: &mpsc::SyncSender<()>,
    convert: impl Fn(f32) -> T,
) {
    let mut pos = cursor.load(Ordering::Relaxed);
    let silence = convert(0.0);
    for frame in out.chunks_exact_mut(channels) {
        let sample = if pos < mono.len() {
            let v = convert(mono[pos]);
            pos += 1;
            v
        } else {
            silence
        };
        frame.fill(sample);
    }
    cursor.store(pos, Ordering::Relaxed);
    if pos >= mono.len() && !notified.swap(true, Ordering::AcqRel) {
        let _ = done_tx.try_send(());
    }
}

fn samples_for(kind: Earcon, sample_rate: u32) -> Arc<[f32]> {
    if sample_rate == REFERENCE_RATE {
        return match kind {
            Earcon::Start => START_48K
                .get_or_init(|| synthesize_for(Earcon::Start, REFERENCE_RATE))
                .clone(),
            Earcon::Stop => STOP_48K
                .get_or_init(|| synthesize_for(Earcon::Stop, REFERENCE_RATE))
                .clone(),
            Earcon::Error => ERROR_48K
                .get_or_init(|| synthesize_for(Earcon::Error, REFERENCE_RATE))
                .clone(),
        };
    }
    synthesize_for(kind, sample_rate)
}

fn synthesize_for(kind: Earcon, sample_rate: u32) -> Arc<[f32]> {
    match kind {
        // ~45 ms warm rising fifth (587.33 Hz D5 -> 880.0 Hz A5) at ~ -18 dBFS.
        Earcon::Start => synthesize_glide(sample_rate, 45, 587.33, 880.0, 0.125, 0.18, 7.0, 12.0),
        // ~40 ms soft falling fifth (783.99 Hz G5 -> 523.25 Hz C5) at ~ -19 dBFS.
        Earcon::Stop => synthesize_glide(sample_rate, 40, 783.99, 523.25, 0.11, 0.14, 6.0, 12.0),
        // ~65 ms gentle muted low descending tone (329.63 Hz E4 -> 246.94 Hz B3) at ~ -18 dBFS.
        Earcon::Error => synthesize_glide(sample_rate, 65, 329.63, 246.94, 0.125, 0.10, 8.0, 16.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn synthesize_glide(
    sample_rate: u32,
    duration_ms: u32,
    start_hz: f64,
    end_hz: f64,
    gain: f64,
    harmonic2_weight: f64,
    fade_in_ms: f64,
    fade_out_ms: f64,
) -> Arc<[f32]> {
    let total_samples = (u64::from(sample_rate) * u64::from(duration_ms) / 1000) as usize;
    let fade_in = ((f64::from(sample_rate) * fade_in_ms) / 1000.0).max(1.0);
    let fade_out = ((f64::from(sample_rate) * fade_out_ms) / 1000.0).max(1.0);
    let norm = 1.0 / (1.0 + harmonic2_weight);

    let mut samples = Vec::with_capacity(total_samples);
    let mut phase = 0.0_f64;
    for i in 0..total_samples {
        let t = if total_samples > 1 {
            i as f64 / (total_samples - 1) as f64
        } else {
            0.0
        };
        let s = 0.5 - 0.5 * (PI * t).cos();
        let freq = start_hz + (end_hz - start_hz) * s;
        phase += 2.0 * PI * freq / f64::from(sample_rate);

        let attack = if (i as f64) < fade_in {
            0.5 - 0.5 * (PI * (i as f64) / fade_in).cos()
        } else {
            1.0
        };
        let remaining = (total_samples.saturating_sub(1 + i)) as f64;
        let release = if remaining < fade_out {
            0.5 - 0.5 * (PI * remaining / fade_out).cos()
        } else {
            1.0
        };
        let env = attack * release;

        let wave = (phase.sin() + harmonic2_weight * (2.0 * phase).sin()) * norm;
        samples.push((wave * env * gain).clamp(-1.0, 1.0) as f32);
    }
    Arc::from(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_earcons_have_expected_lengths_and_soft_envelopes() {
        for (kind, ms) in [(Earcon::Start, 45), (Earcon::Stop, 40), (Earcon::Error, 65)] {
            let samples = samples_for(kind, REFERENCE_RATE);
            assert_eq!(samples.len(), REFERENCE_RATE as usize * ms / 1000);
            assert_eq!(samples[0], 0.0);
            assert_eq!(*samples.last().unwrap(), 0.0);
            let peak = samples.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
            assert!(peak > 0.05 && peak < 0.2, "{kind:?} peak={peak}");
        }
    }
}
