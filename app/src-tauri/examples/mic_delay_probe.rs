//! Diagnostic (not part of the app): how far Windows voice processing lags the
//! raw microphone. Records both at once, compares loudness curves in memory and
//! prints the best offset. Stores no audio.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use sambler_lib::{
        model::MicChoice,
        platform::windows::{MicAudioMode, WasapiMicrophone},
        ports::{Microphone, PcmRate, PcmSink},
    };
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    const STEP_MS: usize = 5;
    /// (samples, sample rate, time of the last packet)
    type Take = (Vec<i16>, u32, Instant);
    struct Keep(Vec<i16>, u32, Instant, mpsc::Sender<Take>);
    impl PcmSink for Keep {
        fn push(&mut self, samples: &[i16]) {
            self.0.extend_from_slice(samples);
            self.2 = Instant::now();
        }
        fn finish(self: Box<Self>) {
            let _ = self.3.send((self.0, self.1, self.2));
        }
        fn abort(self: Box<Self>) {}
    }
    let open = |mode| {
        let mic = WasapiMicrophone::new();
        mic.set_audio_mode(mode);
        let (tx, rx) = mpsc::channel();
        let stream = mic.open(
            &MicChoice::SystemDefault,
            Box::new(move |rate: PcmRate| {
                Box::new(Keep(Vec::new(), rate.hz(), Instant::now(), tx))
            }),
            Box::new(|_| {}),
        );
        (mic, stream, rx)
    };
    for run in 1..=3 {
        let (_a, speech, speech_rx) = open(MicAudioMode::Speech);
        let (_b, raw, raw_rx) = open(MicAudioMode::Raw);
        let (speech, raw) = (speech?, raw?);
        thread::sleep(Duration::from_secs(7));
        let end = Instant::now();
        speech.stop();
        raw.stop();
        // Loudness every STEP_MS, counted back from the same instant.
        let curve = |(samples, rate, last): Take| {
            let step = rate as usize * STEP_MS / 1000;
            let after = last.saturating_duration_since(end).as_millis() as usize / STEP_MS;
            samples
                .rchunks_exact(step)
                .skip(after)
                .take(5_500 / STEP_MS)
                .map(|c| {
                    let sum: f64 = c.iter().map(|&s| f64::from(s).powi(2)).sum();
                    (sum / step as f64 + 1.0).ln()
                })
                .collect::<Vec<_>>()
        };
        let a = curve(speech_rx.recv_timeout(Duration::from_secs(3))?);
        let b = curve(raw_rx.recv_timeout(Duration::from_secs(3))?);
        let score = |lag: usize| {
            // The curves run backwards: a sound late in `a` sits `lag` steps nearer its start.
            let pairs: Vec<_> = a.iter().copied().zip(b.iter().skip(lag).copied()).collect();
            let n = pairs.len() as f64;
            let (ma, mb) = pairs
                .iter()
                .fold((0.0, 0.0), |(x, y), p| (x + p.0 / n, y + p.1 / n));
            let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
            for (x, y) in pairs {
                ab += (x - ma) * (y - mb);
                aa += (x - ma).powi(2);
                bb += (y - mb).powi(2);
            }
            ab / (aa * bb).sqrt()
        };
        let mut scores: Vec<_> = (0..=400 / STEP_MS)
            .map(|lag| (score(lag), lag * STEP_MS))
            .collect();
        let at_zero = scores[0].0;
        scores.sort_by(|x, y| y.0.total_cmp(&x.0));
        println!(
            "run {run}: processed sound lags by {} ms (match {:.2}; {:.2} without offset)",
            scores[0].1, scores[0].0, at_zero
        );
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This probe requires Windows.");
}
