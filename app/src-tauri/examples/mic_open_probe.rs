//! Diagnostic (not part of the app): how long the default microphone takes to
//! deliver sound from cold, how long that sound stays digital silence, and its
//! level, with Windows voice processing and without. With `standby`: how long it
//! takes through the app's own standby. Stores no audio.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use sambler_lib::{
        model::MicChoice,
        platform::windows::{MicAudioMode, WasapiMicrophone},
        ports::{Microphone, PcmSink},
    };
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[derive(Default)]
    struct Seen {
        first: Option<Duration>,
        sound: Option<Duration>,
        levels: Vec<f64>,
    }
    struct Meter {
        asked: Instant,
        seen: Seen,
        done: mpsc::Sender<Seen>,
    }
    impl PcmSink for Meter {
        fn push(&mut self, samples: &[i16]) {
            let now = self.asked.elapsed();
            self.seen.first.get_or_insert(now);
            if samples.iter().any(|&s| s.unsigned_abs() > 1) {
                self.seen.sound.get_or_insert(now);
            }
            let sum: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum();
            self.seen
                .levels
                .push((sum / samples.len().max(1) as f64).sqrt());
        }
        fn finish(self: Box<Self>) {
            let _ = self.done.send(self.seen);
        }
        fn abort(self: Box<Self>) {}
    }

    if std::env::args().any(|arg| arg == "standby") {
        use sambler_lib::platform::windows::MicWarmMode;
        let mic = WasapiMicrophone::new();
        let choice = MicChoice::SystemDefault;
        mic.configure_standby(
            MicWarmMode::WarmAfterUse,
            MicAudioMode::Speech,
            choice.clone(),
            true,
        );
        for (wait, cancel, when) in [
            (1_500, false, "first take after launch"),
            (500, false, "right after a take"),
            (21_500, true, "21 s after a take"),
            (500, false, "after a cancelled take"),
        ] {
            thread::sleep(Duration::from_millis(wait));
            let idle = mic.standby_status();
            let (done, summary) = mpsc::channel();
            let asked = Instant::now();
            let stream = mic.open(
                &choice,
                Box::new(move |_| {
                    Box::new(Meter {
                        asked,
                        seen: Seen::default(),
                        done,
                    })
                }),
                Box::new(|_| {}),
            )?;
            let opened = asked.elapsed().as_millis();
            thread::sleep(Duration::from_millis(700));
            if cancel {
                stream.abort();
                println!("{when}: standby {idle:?}, opened in {opened} ms (cancelled)");
                continue;
            }
            stream.stop();
            let seen = summary.recv_timeout(Duration::from_secs(2))?;
            println!(
                "{when}: standby {idle:?}, opened in {opened} ms, first packet {:?} ms, {} packets",
                seen.first.map(|d| d.as_millis()),
                seen.levels.len()
            );
        }
        return Ok(());
    }

    for (run, mode) in [MicAudioMode::Speech, MicAudioMode::Raw]
        .into_iter()
        .cycle()
        .take(6)
        .enumerate()
    {
        // A new instance each time: nothing is kept warm between runs.
        let mic = WasapiMicrophone::new();
        mic.set_audio_mode(mode);
        let _ = mic.inputs()?;
        let (done, summary) = mpsc::channel();
        let asked = Instant::now();
        let stream = mic.open(
            &MicChoice::SystemDefault,
            Box::new(move |_| {
                Box::new(Meter {
                    asked,
                    seen: Seen::default(),
                    done,
                })
            }),
            Box::new(|_| {}),
        )?;
        thread::sleep(Duration::from_millis(2500));
        stream.stop();
        let seen = summary.recv_timeout(Duration::from_secs(2))?;
        // One value per tenth of the capture, enough to see a slow fade-in.
        let tenth = (seen.levels.len() / 10).max(1);
        println!(
            "run {run} {mode:?}: first packet {:?} ms, first non-zero {:?} ms, level by tenth {:?}",
            seen.first.map(|d| d.as_millis()),
            seen.sound.map(|d| d.as_millis()),
            seen.levels
                .chunks(tenth)
                .map(|c| (c.iter().sum::<f64>() / c.len() as f64).round() as u32)
                .collect::<Vec<_>>()
        );
        thread::sleep(Duration::from_millis(1500));
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This probe requires Windows.");
}
