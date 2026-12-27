//! Local-only audio level meter shared by live dictation and the settings
//! microphone test.
//!
//! Uses a 20 ms sliding RMS window (10 ms hop) accumulated across arbitrary
//! slice sizes so tiny converter remainder slices never cause meter aliasing,
//! plus a lock-free consumable peak-hold (`take_peak`) so a 60 Hz UI reader
//! never misses fast speech transients.

use crate::ports::{PcmRate, PcmSink};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

const NO_PEAK: u32 = u32::MAX; // NaN sentinel: never a valid 0.0..=1.0 f32 bit pattern.
const DEFAULT_HALF_WINDOW: usize = 160; // 10 ms at 16 kHz -> 20 ms sliding window.

struct Window {
    half_window: usize,
    prev_sq: f64,
    prev_count: usize,
    cur_sq: f64,
    cur_count: usize,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            half_window: DEFAULT_HALF_WINDOW,
            prev_sq: 0.0,
            prev_count: 0,
            cur_sq: 0.0,
            cur_count: 0,
        }
    }
}

struct LevelInner {
    latest: AtomicU32,
    peak: AtomicU32,
    window: Mutex<Window>,
}

impl Default for LevelInner {
    fn default() -> Self {
        Self {
            latest: AtomicU32::new(0),
            peak: AtomicU32::new(NO_PEAK),
            window: Mutex::new(Window::default()),
        }
    }
}

/// Sliding-window RMS level in `0.0..=1.0` (mapped linearly from −60 to 0 dBFS),
/// with an atomic consumable peak-hold for high-refresh UI readers.
#[derive(Clone, Default)]
pub struct Level(Arc<LevelInner>);

impl Level {
    /// Configure the window duration to match `rate` (20 ms window, 10 ms hop).
    pub fn set_rate(&self, rate: PcmRate) {
        let half = (rate.hz() as usize / 100).max(1);
        let mut w = self.0.window.lock().unwrap_or_else(|e| e.into_inner());
        if w.half_window != half {
            w.half_window = half;
            w.prev_sq = 0.0;
            w.prev_count = 0;
            w.cur_sq = 0.0;
            w.cur_count = 0;
        }
    }

    /// Latest 20 ms sliding-window RMS level (`0.0..=1.0`), lock-free.
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.latest.load(Ordering::Relaxed))
    }

    /// Consume and return the peak 20 ms RMS level observed since the previous
    /// `take_peak()` call, falling back to `get()` if no new window completed
    /// in the meantime (so 60 Hz readers never flicker to zero). Lock-free.
    pub fn take_peak(&self) -> f32 {
        let bits = self.0.peak.swap(NO_PEAK, Ordering::AcqRel);
        if bits == NO_PEAK {
            self.get()
        } else {
            f32::from_bits(bits)
        }
    }

    /// Feed normalized mono PCM16 samples from the audio thread.
    pub(crate) fn measure(&self, mut samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let mut w = self.0.window.lock().unwrap_or_else(|e| e.into_inner());
        let half = w.half_window;
        while !samples.is_empty() {
            let need = half - w.cur_count;
            let take = samples.len().min(need);
            let chunk = &samples[..take];
            let chunk_sq: f64 = chunk.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            w.cur_sq += chunk_sq;
            w.cur_count += take;
            samples = &samples[take..];

            if w.cur_count >= half {
                let total_sq = w.prev_sq + w.cur_sq;
                let total_count = w.prev_count + w.cur_count;
                let level = mean_square_to_level(total_sq, total_count);
                self.publish(level);
                w.prev_sq = w.cur_sq;
                w.prev_count = w.cur_count;
                w.cur_sq = 0.0;
                w.cur_count = 0;
            }
        }
    }

    pub fn reset(&self) {
        self.0.latest.store(0, Ordering::Relaxed);
        self.0.peak.store(NO_PEAK, Ordering::Release);
        let mut w = self.0.window.lock().unwrap_or_else(|e| e.into_inner());
        w.prev_sq = 0.0;
        w.prev_count = 0;
        w.cur_sq = 0.0;
        w.cur_count = 0;
    }

    fn publish(&self, value: f32) {
        let bits = value.to_bits();
        self.0.latest.store(bits, Ordering::Relaxed);
        let mut cur = self.0.peak.load(Ordering::Relaxed);
        loop {
            let next = if cur == NO_PEAK {
                value
            } else {
                f32::from_bits(cur).max(value)
            };
            match self.0.peak.compare_exchange_weak(
                cur,
                next.to_bits(),
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }
}

/// Direct RMS-to-unit-level helper (`−60..0 dBFS` mapped linearly to `0.0..=1.0`).
pub fn level_of(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    mean_square_to_level(sum, samples.len())
}

#[inline]
fn mean_square_to_level(sum_sq: f64, count: usize) -> f32 {
    if count == 0 || sum_sq <= 0.0 {
        return 0.0;
    }
    let mean_square = sum_sq / (count as f64 * 32768.0_f64 * 32768.0_f64);
    let dbfs = 10.0 * mean_square.log10();
    ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0) as f32
}

pub struct LevelSink(Level);

impl LevelSink {
    pub fn new(level: Level) -> Self {
        level.reset();
        Self(level)
    }

    pub fn with_rate(level: Level, rate: PcmRate) -> Self {
        level.set_rate(rate);
        level.reset();
        Self(level)
    }
}

impl PcmSink for LevelSink {
    fn push(&mut self, samples: &[i16]) {
        self.0.measure(samples);
    }

    fn finish(self: Box<Self>) {
        self.0.reset();
    }

    fn abort(self: Box<Self>) {
        self.0.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_and_full_scale_samples_and_reset() {
        let level = Level::default();
        let mut sink = Box::new(LevelSink::new(level.clone()));
        sink.push(&[0; 320]);
        assert_eq!(level.get(), 0.0);
        assert_eq!(level.take_peak(), 0.0);

        sink.push(&[i16::MIN; 320]);
        assert_eq!(level.get(), 1.0);
        assert_eq!(level.take_peak(), 1.0);

        sink.push(&[3277; 320]);
        assert!((level.get() - 2.0 / 3.0).abs() < 0.001);
        sink.finish();
        assert_eq!(level.get(), 0.0);
        assert_eq!(level.take_peak(), 0.0);
    }

    #[test]
    fn remainder_slices_do_not_alias_rms_meter() {
        let level = Level::default();
        level.set_rate(PcmRate::Hz48000);
        let mut sink = Box::new(LevelSink::with_rate(level.clone(), PcmRate::Hz48000));

        // Simulate Converter emitting 1024-sample speech chunks followed by 32-sample
        // zero-crossing remainders.
        let speech = [3277i16; 1024]; // -20 dBFS -> 2/3
        let zero_remainder = [0i16; 32];
        for _ in 0..4 {
            sink.push(&speech);
            sink.push(&zero_remainder);
            let reading = level.get();
            assert!(
                reading > 0.64 && reading < 0.68,
                "32-sample remainder aliased level to {reading}"
            );
        }
    }

    #[test]
    fn take_peak_captures_transients_and_holds_steady_between_windows() {
        let level = Level::default();
        let mut sink = Box::new(LevelSink::new(level.clone()));

        // A loud 20 ms transient followed by 20 ms of silence before the UI polls.
        sink.push(&[i16::MIN; 320]);
        sink.push(&[0; 320]);
        // Latest has decayed to silence, but take_peak preserves the transient!
        assert_eq!(level.get(), 0.0);
        assert_eq!(level.take_peak(), 1.0);
        // Second poll with no new audio returns latest (0.0), not stale peak.
        assert_eq!(level.take_peak(), 0.0);

        // Steady signal polled twice faster than the window hop does not flicker to 0.
        sink.push(&[3277; 320]);
        let first = level.take_peak();
        let second = level.take_peak();
        assert!((first - 2.0 / 3.0).abs() < 0.001);
        assert!((second - first).abs() < 1e-6);
    }

    #[test]
    fn level_of_helper_maps_silence_quiet_and_full_scale() {
        assert_eq!(level_of(&[0; 160]), 0.0);
        assert!((level_of(&[i16::MAX; 160]) - 1.0).abs() < 1e-3);
        let quiet = level_of(&[33; 160]); // ~ -60 dBFS
        assert!(quiet < 0.02);
    }
}
