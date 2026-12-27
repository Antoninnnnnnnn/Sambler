//! Subtle non-blocking audio earcons (start / stop / error chimes) for Windows.
//!
//! Synthesizes tiny 48 kHz mono 16-bit WAV buffers once into static memory and
//! dispatches playback over a dedicated lightweight worker thread via Win32
//! `PlaySoundW(SND_MEMORY | SND_SYNC | SND_NODEFAULT)` so callers never block,
//! consecutive earcons finish cleanly to zero-crossing without clicking, focus
//! is never stolen, and the default Windows system ding never triggers.

use std::{
    f64::consts::PI,
    sync::{OnceLock, mpsc},
    thread,
};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;

/// Subtle acoustic confirmation earcons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Earcon {
    /// Warm, rising harmonic ping (~45 ms) when dictation starts.
    Start,
    /// Soft, falling warm tick (~40 ms) when dictation stops.
    Stop,
    /// Gentle, muted low descending tone (~65 ms) on refusal/error.
    Error,
}

static START_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static STOP_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static ERROR_WAV: OnceLock<Vec<u8>> = OnceLock::new();
static PLAYER_TX: OnceLock<mpsc::SyncSender<Earcon>> = OnceLock::new();

/// Play an earcon asynchronously without blocking the caller or stealing audio focus.
/// Safe to call even if no audio render device exists.
pub fn play(kind: Earcon) {
    // Ensure WAV data is cached before handing off.
    let _ = wav_bytes(kind);
    let tx = PLAYER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Earcon>(2);
        let _ = thread::Builder::new()
            .name("sambler-earcon".into())
            .spawn(move || {
                while let Ok(earcon) = rx.recv() {
                    play_memory_wav(wav_bytes(earcon));
                }
            });
        tx
    });
    // Bounded non-blocking dispatch: drop redundant queued chimes under bursts.
    let _ = tx.try_send(kind);
}

#[cfg(windows)]
fn play_memory_wav(wav: &'static [u8]) {
    use windows::{
        Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC},
        core::PCWSTR,
    };
    unsafe {
        // SAFETY: `wav` has `'static` lifetime inside a `OnceLock<Vec<u8>>`.
        // Running synchronously on the dedicated `sambler-earcon` thread keeps
        // `play()` non-blocking while letting back-to-back earcons reach their
        // zero-crossing fade-out without truncation clicks.
        let _ = PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(not(windows))]
fn play_memory_wav(_wav: &'static [u8]) {}

pub(crate) fn wav_bytes(kind: Earcon) -> &'static [u8] {
    match kind {
        Earcon::Start => START_WAV.get_or_init(synthesize_start),
        Earcon::Stop => STOP_WAV.get_or_init(synthesize_stop),
        Earcon::Error => ERROR_WAV.get_or_init(synthesize_error),
    }
}

fn synthesize_start() -> Vec<u8> {
    // ~45 ms warm rising fifth (587.33 Hz D5 -> 880.0 Hz A5) at ~ -18 dBFS.
    synthesize_glide(45, 587.33, 880.0, 0.125, 0.18, 7.0, 12.0)
}

fn synthesize_stop() -> Vec<u8> {
    // ~40 ms soft falling fifth (783.99 Hz G5 -> 523.25 Hz C5) at ~ -19 dBFS.
    synthesize_glide(40, 783.99, 523.25, 0.11, 0.14, 6.0, 12.0)
}

fn synthesize_error() -> Vec<u8> {
    // ~65 ms gentle muted low descending tone (329.63 Hz E4 -> 246.94 Hz B3) at ~ -18 dBFS.
    synthesize_glide(65, 329.63, 246.94, 0.125, 0.10, 8.0, 16.0)
}

fn synthesize_glide(
    duration_ms: u32,
    start_hz: f64,
    end_hz: f64,
    gain: f64,
    harmonic2_weight: f64,
    fade_in_ms: f64,
    fade_out_ms: f64,
) -> Vec<u8> {
    let total_samples = (SAMPLE_RATE as u64 * u64::from(duration_ms) / 1000) as usize;
    let fade_in = ((SAMPLE_RATE as f64 * fade_in_ms) / 1000.0).max(1.0);
    let fade_out = ((SAMPLE_RATE as f64 * fade_out_ms) / 1000.0).max(1.0);
    let norm = 1.0 / (1.0 + harmonic2_weight);

    let mut samples = Vec::with_capacity(total_samples);
    let mut phase = 0.0_f64;
    for i in 0..total_samples {
        let t = if total_samples > 1 {
            i as f64 / (total_samples - 1) as f64
        } else {
            0.0
        };
        // Smooth raised-cosine S-curve pitch glide for organic warmth.
        let s = 0.5 - 0.5 * (PI * t).cos();
        let freq = start_hz + (end_hz - start_hz) * s;
        phase += 2.0 * PI * freq / f64::from(SAMPLE_RATE);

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
        let pcm = (wave * env * gain * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        samples.push(pcm);
    }
    encode_wav_pcm16(&samples)
}

fn encode_wav_pcm16(samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32 + data_bytes;
    let byte_rate = SAMPLE_RATE * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earcon_wav_headers_durations_and_soft_gain_are_valid() {
        let cases = [
            (Earcon::Start, 45usize),
            (Earcon::Stop, 40usize),
            (Earcon::Error, 65usize),
        ];
        for (kind, expected_ms) in cases {
            let wav = wav_bytes(kind);
            assert!(wav.len() > 44);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(
                u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize,
                wav.len() - 8
            );
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
            assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1);
            assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
            assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
            assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 96_000);
            assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2);
            assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
            assert_eq!(&wav[36..40], b"data");
            let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
            assert_eq!(data_len, wav.len() - 44);

            let samples: Vec<i16> = wav[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| i16::from_le_bytes(c))
                .collect();
            assert_eq!(samples.len(), SAMPLE_RATE as usize * expected_ms / 1000);

            // Soft cosine fade-in / fade-out prevents clicks at start and end.
            assert_eq!(samples[0], 0);
            assert_eq!(*samples.last().unwrap(), 0);

            // Peak gain stays comfortably quiet (~ -18 dBFS, well below clipping or mic bleed).
            let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            assert!(peak > 1500 && peak < 6000, "{kind:?} peak={peak}");
        }
    }
}
