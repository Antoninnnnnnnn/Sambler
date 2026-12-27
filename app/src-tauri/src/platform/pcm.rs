//! Allocation-free sample conversion after construction (with process-wide
//! cached polyphase filter tables, packed 24-bit PCM support, and an adaptive
//! mono downmix of multi-channel devices).

use crate::ports::PcmRate;
use std::{
    collections::HashMap,
    f64::consts::PI,
    sync::{Arc, Mutex, OnceLock},
};

/// Filter length up to 48 kHz; see [`taps_for`].
const TAPS: usize = 64;
const MAX_DECIMATION: u32 = 16;
const PHASES: usize = 128;
const CHUNK: usize = 1024;

// Adaptive downmix constants: recover the level lost to averaging (-6 dB for 2
// channels, -18 dB for 8) when an audio interface carries a mono XLR mic on one
// channel while all the others stay near-silent (< -65 dBFS).
const DETECT_WINDOW: usize = 256;
const SILENT_THRESH: f32 = 0.000_562_3; // ~ -65 dBFS (10^(-65/20))
const ACTIVE_THRESH: f32 = 0.001_778_3; // ~ -55 dBFS (10^(-55/20))
const SOLO_WINDOWS_REQUIRED: u8 = 2;
const GAIN_UP_FRAMES: f32 = 250.0; // average -> solo in ~5 ms @ 48 kHz
const GAIN_DOWN_FRAMES: f32 = 50.0; // solo -> average in ~1 ms @ 48 kHz

/// `PHASES` consecutive filters of `taps` coefficients each.
#[derive(Debug, PartialEq)]
struct Kernels {
    taps: usize,
    coefficients: Vec<f32>,
}

impl Kernels {
    fn phase(&self, index: usize) -> &[f32] {
        &self.coefficients[index * self.taps..][..self.taps]
    }
}

type KernelTable = Arc<Kernels>;

/// Above 48 kHz, the transition band of a 64-tap filter is wider than the room
/// left below the output Nyquist frequency, and ultrasonic noise (common in the
/// noise shaping of 96/192 kHz converters) would fold into the voice band.
/// Lengthen the filter in proportion to the decimation.
fn taps_for(input_rate: u32, output_rate: u32) -> usize {
    if input_rate <= 48_000 {
        return TAPS;
    }
    TAPS * input_rate.div_ceil(output_rate).clamp(1, MAX_DECIMATION) as usize
}

const fn delay_for(taps: usize) -> usize {
    taps / 2 - 1
}

static RESAMPLER_CACHE: OnceLock<Mutex<HashMap<(u32, u32), KernelTable>>> = OnceLock::new();

fn build_kernels(input_rate: u32, output_rate: u32) -> KernelTable {
    // Fractional-delay Blackman-windowed sinc. Leave room for the transition
    // band below the smaller Nyquist frequency. Normalize each phase for DC.
    let cutoff = 0.43 * (f64::from(output_rate) / f64::from(input_rate)).min(1.0);
    let taps = taps_for(input_rate, output_rate);
    let delay = delay_for(taps);
    let coefficients = (0..PHASES)
        .flat_map(|phase| {
            let frac = phase as f64 / PHASES as f64;
            let kernel = (0..taps).map(|tap| {
                let x = tap as f64 - delay as f64 - frac;
                let angle = 2.0 * PI * cutoff * x;
                let sinc = if angle == 0.0 {
                    1.0
                } else {
                    angle.sin() / angle
                };
                let w = 2.0 * PI * tap as f64 / (taps - 1) as f64;
                ((0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos()) * sinc) as f32
            });
            let mut kernel: Vec<f32> = kernel.collect();
            let sum = kernel.iter().sum::<f32>();
            kernel
                .iter_mut()
                .for_each(|coefficient| *coefficient /= sum);
            kernel
        })
        .collect();
    Arc::new(Kernels { taps, coefficients })
}

fn cached_kernels(input_rate: u32, output_rate: u32) -> KernelTable {
    let cache = RESAMPLER_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(table) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(input_rate, output_rate))
        .cloned()
    {
        return table;
    }
    let built = build_kernels(input_rate, output_rate);
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    map.entry((input_rate, output_rate))
        .or_insert_with(|| built)
        .clone()
}

pub(crate) trait Sample: Copy {
    fn normalized(self) -> f32;
}

impl Sample for f32 {
    fn normalized(self) -> f32 {
        if self.is_nan() {
            0.0
        } else {
            self.clamp(-1.0, 1.0)
        }
    }
}
impl Sample for i16 {
    fn normalized(self) -> f32 {
        f32::from(self) / 32768.0
    }
}
impl Sample for i32 {
    fn normalized(self) -> f32 {
        self as f32 / 2147483648.0
    }
}
impl Sample for u16 {
    fn normalized(self) -> f32 {
        (f32::from(self) - 32768.0) / 32768.0
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[inline]
fn normalize_i24(bytes: [u8; 3]) -> f32 {
    // Shift left by 8 bits so bit 23 sits at bit 31 (sign bit), then divide by 2^31.
    // This maps [-2^23, 2^23 - 1] cleanly into [-1.0, 1.0).
    let raw = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]);
    raw as f32 / 2147483648.0
}

#[inline]
fn to_pcm16(x: f32) -> i16 {
    (x * 32768.0).round() as i16 // Float-to-int cast saturates, including +1.0.
}

pub(crate) struct Resampler {
    kernels: KernelTable,
    /// The last `taps` samples, written twice so that they are always contiguous.
    history: Box<[f32]>,
    next: usize,
    warmup: usize,
    phase: u64,
    input_rate: u64,
    output_rate: u64,
}

impl Resampler {
    pub(crate) fn new(input_rate: u32, output_rate: u32) -> Self {
        let kernels = cached_kernels(input_rate, output_rate);
        let taps = kernels.taps;
        Self {
            kernels,
            history: vec![0.0; 2 * taps].into(),
            next: 0,
            warmup: delay_for(taps),
            phase: 0,
            input_rate: input_rate.into(),
            output_rate: output_rate.into(),
        }
    }

    /// Input samples to add after the last one to flush the filter.
    pub(crate) fn delay(&self) -> usize {
        delay_for(self.kernels.taps)
    }

    pub(crate) fn push(&mut self, sample: f32, mut emit: impl FnMut(f32)) {
        let taps = self.kernels.taps;
        self.history[self.next] = sample;
        self.history[self.next + taps] = sample;
        self.next = (self.next + 1) % taps;
        if self.warmup > 0 {
            self.warmup -= 1;
            return;
        }
        // Integer phase carries the exact rational frame count across callbacks.
        self.phase += self.output_rate;
        while self.phase >= self.input_rate {
            self.phase -= self.input_rate;
            let index = (self.phase * PHASES as u64 / self.output_rate) as usize;
            let newest_last = &self.history[self.next..][..taps];
            emit(
                newest_last
                    .iter()
                    .rev()
                    .zip(self.kernels.phase(index))
                    .map(|(sample, coefficient)| sample * coefficient)
                    .sum(),
            );
        }
    }
}

/// Averages the channels of a frame, or passes a channel at full level once it
/// is the only one with a signal. As soon as a second channel carries one, the
/// plain average returns, so that several active channels never clip.
struct Downmix {
    /// Weight of each channel in a plain average.
    average: f32,
    gain: f32,
    target_gain: f32,
    peaks: Box<[f32]>,
    window_frames: usize,
    solo_streak: u8,
}

impl Downmix {
    fn new(channels: usize) -> Self {
        let average = 1.0 / channels.max(1) as f32;
        Self {
            average,
            gain: average,
            target_gain: average,
            peaks: vec![0.0; channels].into(),
            window_frames: 0,
            solo_streak: 0,
        }
    }

    #[inline]
    fn mix(&mut self, frame: impl Iterator<Item = f32>) -> f32 {
        let mut sum = 0.0;
        let mut audible = 0;
        for (sample, peak) in frame.zip(&mut self.peaks) {
            sum += sample;
            let level = sample.abs();
            audible += usize::from(level >= SILENT_THRESH);
            *peak = peak.max(level);
        }
        if audible > 1 {
            self.target_gain = self.average;
            self.solo_streak = 0;
        }
        self.window_frames += 1;
        if self.window_frames >= DETECT_WINDOW {
            let count = |threshold| self.peaks.iter().filter(|&&peak| peak >= threshold).count();
            match count(SILENT_THRESH) {
                1 if count(ACTIVE_THRESH) == 1 => {
                    self.solo_streak = self.solo_streak.saturating_add(1);
                    if self.solo_streak >= SOLO_WINDOWS_REQUIRED {
                        self.target_gain = 1.0;
                    }
                }
                // A pause, or a level too low to conclude.
                0 | 1 => {}
                _ => {
                    self.solo_streak = 0;
                    self.target_gain = self.average;
                }
            }
            self.peaks.fill(0.0);
            self.window_frames = 0;
        }
        let range = 1.0 - self.average;
        if self.gain < self.target_gain {
            self.gain = (self.gain + range / GAIN_UP_FRAMES).min(self.target_gain);
        } else if self.gain > self.target_gain {
            self.gain = (self.gain - range / GAIN_DOWN_FRAMES).max(self.target_gain);
        }
        (sum * self.gain).clamp(-1.0, 1.0)
    }
}

pub(crate) struct Converter {
    channels: usize,
    downmix: Downmix,
    resampler: Option<Resampler>,
    buffer: [i16; CHUNK],
    used: usize,
}

impl Converter {
    pub(crate) fn new(channels: u16, input_rate: u32, output_rate: PcmRate) -> Self {
        let output_rate = output_rate.hz();
        Self {
            channels: channels.into(),
            downmix: Downmix::new(channels.into()),
            resampler: (input_rate != output_rate).then(|| Resampler::new(input_rate, output_rate)),
            buffer: [0; CHUNK],
            used: 0,
        }
    }

    #[inline]
    fn emit(
        buffer: &mut [i16; CHUNK],
        used: &mut usize,
        sample: f32,
        push: &mut impl FnMut(&[i16]),
    ) {
        buffer[*used] = to_pcm16(sample);
        *used += 1;
        if *used == buffer.len() {
            push(buffer);
            *used = 0;
        }
    }

    #[inline]
    fn feed_mono(&mut self, mono: f32, push: &mut impl FnMut(&[i16])) {
        let mut emit = |sample| Self::emit(&mut self.buffer, &mut self.used, sample, push);
        match &mut self.resampler {
            Some(resampler) => resampler.push(mono, &mut emit),
            None => emit(mono),
        }
    }

    pub(crate) fn push<T: Sample>(&mut self, data: &[T], mut push: impl FnMut(&[i16])) {
        match self.channels {
            0 => return,
            1 => {
                for &sample in data {
                    let mono = sample.normalized();
                    self.feed_mono(mono, &mut push);
                }
            }
            channels => {
                for frame in data.chunks_exact(channels) {
                    let mono = self.downmix.mix(frame.iter().map(|s| s.normalized()));
                    self.feed_mono(mono, &mut push);
                }
            }
        }
        self.flush_block(push);
    }

    /// Convert packed little-endian signed 24-bit PCM bytes (3 bytes per sample)
    /// into normalized mono PCM16 frames.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn push_i24(&mut self, bytes: &[u8], mut push: impl FnMut(&[i16])) {
        let ch = self.channels;
        if ch == 0 {
            return;
        }
        if ch == 1 {
            for &sample in bytes.as_chunks::<3>().0 {
                self.feed_mono(normalize_i24(sample), &mut push);
            }
        } else {
            for frame in bytes.chunks_exact(ch * 3) {
                let samples = frame.as_chunks::<3>().0;
                let mono = self.downmix.mix(samples.iter().map(|&s| normalize_i24(s)));
                self.feed_mono(mono, &mut push);
            }
        }
        self.flush_block(push);
    }

    /// Feed `frames` frames of true digital silence (used for `AUDCLNT_BUFFERFLAGS_SILENT`).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn push_silence(&mut self, frames: usize, mut push: impl FnMut(&[i16])) {
        for _ in 0..frames {
            self.feed_mono(0.0, &mut push);
        }
        self.flush_block(push);
    }

    pub(crate) fn finish(&mut self, mut push: impl FnMut(&[i16])) {
        if let Some(resampler) = &mut self.resampler {
            // Pad just the lookahead. Over a complete stream, the output length
            // is floor(input frames * output rate / input rate), including the tail.
            for _ in 0..resampler.delay() {
                resampler.push(0.0, |sample| {
                    Self::emit(&mut self.buffer, &mut self.used, sample, &mut push);
                });
            }
        }
        self.flush_block(push);
    }

    fn flush_block(&mut self, mut push: impl FnMut(&[i16])) {
        if self.used > 0 {
            push(&self.buffer[..self.used]);
            self.used = 0;
        }
    }
}

impl Drop for Resampler {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for sample in &mut self.history {
            let mut bits = sample.to_bits();
            bits.zeroize();
            *sample = f32::from_bits(bits);
        }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.buffer.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct<T: Sample>(samples: &[T], channels: u16) -> Vec<i16> {
        let mut output = Vec::new();
        Converter::new(channels, 48_000, PcmRate::Hz48000)
            .push(samples, |part| output.extend_from_slice(part));
        output
    }

    #[test]
    fn sample_types_normalize_and_saturate() {
        assert_eq!(
            direct(&[-2.0, -1.0, 0.5, 1.0, 2.0, f32::NAN], 1),
            [-32768, -32768, 16384, 32767, 32767, 0]
        );
        assert_eq!(
            direct(&[i32::MIN, -(1 << 30), 0, i32::MAX], 1),
            [-32768, -16384, 0, 32767]
        );
        assert_eq!(direct(&[0u16, 32768, 65535], 1), [-32768, 0, 32767]);
        assert_eq!(
            direct(&[i16::MIN, -1, 0, 1, i16::MAX], 1),
            [i16::MIN, -1, 0, 1, i16::MAX]
        );
    }

    #[test]
    fn packed_i24_converts_mono_and_stereo_accurately() {
        // -8_388_608 (min), -4_194_304 (-0.5), 0, +4_194_304 (+0.5), +8_388_607 (max)
        let mono_bytes: [u8; 15] = [
            0x00, 0x00, 0x80, // -1.0
            0x00, 0x00, 0xC0, // -0.5
            0x00, 0x00, 0x00, //  0.0
            0x00, 0x00, 0x40, // +0.5
            0xFF, 0xFF, 0x7F, // +1.0 (max)
        ];
        let mut out = Vec::new();
        Converter::new(1, 48_000, PcmRate::Hz48000)
            .push_i24(&mono_bytes, |part| out.extend_from_slice(part));
        assert_eq!(out, [-32768, -16384, 0, 16384, 32767]);

        // Stereo short burst keeps exact half weight.
        let stereo_bytes: [u8; 12] = [
            0x00, 0x00, 0x40, 0x00, 0x00, 0x00, // (+0.5, 0.0) -> +0.25 = 8192
            0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, // (0.0, -0.5) -> -0.25 = -8192
        ];
        let mut out = Vec::new();
        Converter::new(2, 48_000, PcmRate::Hz48000)
            .push_i24(&stereo_bytes, |part| out.extend_from_slice(part));
        assert_eq!(out, [8192, -8192]);
    }

    #[test]
    fn stereo_mix_keeps_either_channel_at_half_weight() {
        let speech_like = [4096i16, -8192, 12288, 16384, -4096];
        for right in [false, true] {
            let frames = speech_like.map(|s| if right { [0, s] } else { [s, 0] });
            assert_eq!(direct(frames.as_flattened(), 2), speech_like.map(|s| s / 2));
        }
    }

    #[test]
    fn adaptive_stereo_recovers_solo_xlr_level_and_guards_true_stereo() {
        // Solo mic on ch0 (~-12 dBFS), ch1 completely silent -> adapts smoothly to unity gain.
        let mut solo = Vec::with_capacity(2000 * 2);
        for i in 0..2000 {
            let s = ((i as f32 * 0.1).sin() * 8192.0) as i16;
            solo.push(s);
            solo.push(0);
        }
        let out = direct(&solo, 2);
        // After adaptation (~762 frames), output matches ch0 without -6 dB attenuation.
        let mut max_diff = 0i32;
        for i in 1000..2000 {
            let expected = solo[i * 2];
            max_diff = max_diff.max((i32::from(out[i]) - i32::from(expected)).abs());
        }
        assert!(
            max_diff <= 1,
            "expected unity gain on solo XLR, diff={max_diff}"
        );

        // True stereo (both channels identical) stays at 0.5 gain with zero clipping.
        let mut stereo = Vec::with_capacity(2000 * 2);
        for i in 0..2000 {
            let s = ((i as f32 * 0.1).sin() * 24000.0) as i16;
            stereo.push(s);
            stereo.push(s);
        }
        let out = direct(&stereo, 2);
        for i in 1000..2000 {
            let expected = stereo[i * 2];
            assert!((i32::from(out[i]) - i32::from(expected)).abs() <= 1);
        }
    }

    #[test]
    fn a_single_live_input_of_a_multichannel_interface_keeps_its_level() {
        for channels in [4u16, 6, 8] {
            let ch = usize::from(channels);
            let voice = |i: usize| ((i as f32 * 0.1).sin() * 8192.0) as i16;
            let mut solo = vec![0i16; 3000 * ch];
            for i in 0..3000 {
                solo[i * ch + 2] = voice(i);
            }
            let out = direct(&solo, channels);
            for (i, &sample) in out.iter().enumerate().skip(1000) {
                assert!(
                    (i32::from(sample) - i32::from(voice(i))).abs() <= 1,
                    "{ch} ch"
                );
            }
            let mut packed = Vec::new();
            Converter::new(channels, 48_000, PcmRate::Hz48000).push_i24(
                &solo
                    .iter()
                    .flat_map(|s| {
                        let [low, high] = s.to_le_bytes();
                        [0, low, high]
                    })
                    .collect::<Vec<_>>(),
                |part| packed.extend_from_slice(part),
            );
            assert_eq!(packed, out);

            // A second live input brings the plain average back within ~1 ms:
            // the full-scale channels are never clipped.
            let mut mixed = solo;
            for i in 1500..3000 {
                for channel in 0..ch {
                    mixed[i * ch + channel] = ((i as f32 * 0.1).sin() * 32000.0) as i16;
                }
            }
            let out = direct(&mixed, channels);
            for i in 1600..3000 {
                let expected = i32::from(mixed[i * ch]);
                assert!((i32::from(out[i]) - expected).abs() <= 2, "{ch} ch");
            }
        }
    }

    #[test]
    fn high_sample_rates_reject_ultrasound_by_at_least_40_db() {
        for (input_rate, rate) in [
            (88_200, PcmRate::Hz48000),
            (96_000, PcmRate::Hz48000),
            (192_000, PcmRate::Hz48000),
            (96_000, PcmRate::Hz16000),
            (192_000, PcmRate::Hz16000),
        ] {
            let gain_db = |hz: f64| {
                let input: Vec<f32> = (0..input_rate / 5)
                    .map(|i| (2.0 * PI * hz * f64::from(i) / f64::from(input_rate)).sin() as f32)
                    .collect();
                let mut converter = Converter::new(1, input_rate, rate);
                let mut output = Vec::new();
                converter.push(&input, |part| output.extend_from_slice(part));
                converter.finish(|part| output.extend_from_slice(part));
                assert_eq!(output.len(), rate.hz() as usize / 5);
                let middle = &output[200..output.len() - 200];
                let power = middle
                    .iter()
                    .map(|&x| (f64::from(x) / 32768.0).powi(2))
                    .sum::<f64>()
                    / middle.len() as f64;
                10.0 * (2.0 * power).max(1e-12).log10()
            };
            let nyquist = f64::from(rate.hz()) / 2.0;
            assert!(gain_db(nyquist * 0.6).abs() < 0.5, "{input_rate} passband");
            for hz in [nyquist * 1.02, nyquist * 1.2, nyquist * 1.7] {
                let gain = gain_db(hz);
                assert!(gain <= -40.0, "{input_rate} -> {hz} Hz: {gain:.1} dB");
            }
        }
    }

    #[test]
    fn resampler_cache_reuses_kernel_table_and_matches_fresh_build() {
        let a = cached_kernels(44_100, 16_000);
        let b = cached_kernels(44_100, 16_000);
        assert!(Arc::ptr_eq(&a, &b));
        let fresh = build_kernels(44_100, 16_000);
        assert_eq!(&*a, &*fresh);
        let other = cached_kernels(8_000, 16_000);
        assert!(!Arc::ptr_eq(&a, &other));
    }

    #[test]
    fn push_silence_produces_exact_zero_frames() {
        let mut conv = Converter::new(2, 48_000, PcmRate::Hz48000);
        let mut out = Vec::new();
        conv.push_silence(480, |part| out.extend_from_slice(part));
        assert_eq!(out.len(), 480);
        assert!(out.iter().all(|&s| s == 0));
    }

    fn resample(input: &[f32], chunks: impl Iterator<Item = usize>) -> Vec<i16> {
        let mut converter = Converter::new(1, 44_100, PcmRate::Hz16000);
        let mut output = Vec::new();
        let mut at = 0;
        for size in chunks {
            let end = (at + size).min(input.len());
            converter.push(&input[at..end], |part| output.extend_from_slice(part));
            at = end;
            if at == input.len() {
                break;
            }
        }
        assert_eq!(at, input.len());
        converter.finish(|part| output.extend_from_slice(part));
        output
    }

    #[test]
    fn resampling_is_continuous_and_keeps_exact_length_and_tail() {
        let input: Vec<f32> = (0..44_123).map(|i| (i as f32 * 0.12).sin() * 0.5).collect();
        let whole = resample(&input, [input.len()].into_iter());
        let split = resample(&input, [1, 67, 13, 1027, 256, 3, 4096].into_iter().cycle());
        assert_eq!(split.len(), input.len() * 16_000 / 44_100);
        assert!(split == whole);
        let mut impulse = vec![0.0; 99];
        impulse[98] = 1.0;
        let tail = resample(&impulse, [98, 1].into_iter());
        assert!(tail.last().unwrap().unsigned_abs() > 100);
        for len in 0..delay_for(TAPS) {
            assert_eq!(
                resample(&input[..len], [len].into_iter()).len(),
                len * 16_000 / 44_100
            );
        }
    }

    #[test]
    fn filter_preserves_voice_band_and_suppresses_ultrasonic_alias() {
        let rms = |hz: f64| {
            let input: Vec<_> = (0..4410)
                .map(|i| (2.0 * PI * hz * f64::from(i) / 44_100.0).sin() as f32)
                .collect();
            let output = resample(&input, [4410].into_iter());
            let middle = &output[100..output.len() - 100];
            (middle.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / middle.len() as f64).sqrt()
        };
        assert!(rms(3000.0) > 22_000.0);
        assert!(rms(12_000.0) < 50.0);
    }
}
