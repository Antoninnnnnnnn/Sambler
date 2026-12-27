//! Diagnostic (not part of the app): send short 16 kHz mono WAV files to the
//! real Rambler service and print what each one comes back as. Meant for
//! synthesized speech, to compare the same phrase with a clipped start or end.
//!
//!   cargo run --example short_take_probe -- <fr-FR> <wav>...

use rambler_audio::{EncoderConfig, Pcm16Opus, WavAudio, WavConfig};
use rambler_engine::{
    CollectorLimits, DictationOutcome, Engine, RenderPolicy, SessionOptions, collect_dictation,
};
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let language = args.next().expect("language");
    let access = sambler_lib::rambler::RamblerAccess::builtin().expect("built-in access");
    let engine = Engine::connect_ready(access.transport_config())
        .await
        .expect("connect");
    for wav in args {
        let audio = WavAudio::open(&wav, WavConfig::default())
            .await
            .expect("wav");
        let source = Box::new(Pcm16Opus::new(audio, EncoderConfig::default()));
        let mut options = SessionOptions {
            credentials: Some(Arc::new(access.metadata().clone())),
            ..Default::default()
        };
        options.config.language = language.clone();
        let text =
            match collect_dictation(&engine, source, options, CollectorLimits::default()).await {
                Ok(result) => match result.interpret(RenderPolicy::AsrOnly) {
                    DictationOutcome::UsableText(text) => text.text,
                    _ => "(nothing)".into(),
                },
                Err(error) => format!("(error: {error})"),
            };
        let name = std::path::Path::new(&wav).file_stem().unwrap_or_default();
        println!("{:<40} {text}", name.to_string_lossy());
    }
    let _ = engine.close().await;
}
