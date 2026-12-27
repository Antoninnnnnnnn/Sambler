use super::{
    Job, NoteSink,
    decode::{self, AudioError},
};
use crate::{
    i18n::{Locale, t},
    ipc::UnavailableReason,
    model::RenderProfile,
    rambler::{self, RamblerAccess},
    storage::notes::MAX_CHARS as MAX_NOTE_CHARS,
    text::{self, TextRules},
};
use bytes::Bytes;
use rambler_audio::{
    AudioError as SdkAudioError, EncoderConfig, FRAME_SAMPLES, InteractivePcmProfile,
    LongDictationOptions, MAX_INPUT_BYTES, MAX_LONG_SEGMENT_BUDGET, Pcm16Opus, PcmInput, PcmSender,
    join_segment_texts, pcm_channel,
};
use rambler_engine::{
    AudioSource, CollectorLimits, ContextInput, DictationOutcome, DictationResult, Engine,
    EngineError, NoResultReason, RenderPolicy, SourceError, SourceFuture, collect_dictation,
};
use rambler_transport::TransportError;
use std::{
    collections::VecDeque,
    future::Future,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::oneshot,
    time::{Instant, sleep_until},
};
use tonic::Code;
use unicode_segmentation::UnicodeSegmentation;

fn gap_marker(locale: Locale) -> &'static str {
    t(locale, "[Passage non transcrit]", "[Untranscribed segment]")
}

fn partial_message(locale: Locale) -> &'static str {
    t(
        locale,
        "La transcription est incomplète. Les passages manquants sont indiqués dans la note.",
        "The transcription is incomplete. Missing segments are marked in the note.",
    )
}

fn no_speech_message(locale: Locale) -> &'static str {
    t(
        locale,
        "Aucune parole détectée dans ce fichier.",
        "No speech detected in this file.",
    )
}

fn too_much_text_message(locale: Locale) -> &'static str {
    t(
        locale,
        "La transcription dépasse la taille maximale d’une note.",
        "The transcription exceeds the maximum note length.",
    )
}

fn note_failed_message(locale: Locale) -> &'static str {
    t(
        locale,
        "Impossible d’enregistrer la transcription dans le Carnet.",
        "Could not save the transcription to the Notebook.",
    )
}

fn incomplete_audio_message(locale: Locale) -> &'static str {
    t(
        locale,
        "La reconnaissance n’a pas traité la totalité du fichier.",
        "Recognition did not process the entire file.",
    )
}
/// Audio per RPC segment for files (same as live dictation).
const FILE_SEGMENT: Duration = Duration::from_secs(120);
/// A file is uploaded much faster than real time, but Rambler still works at
/// roughly real time: after the end of a segment's upload, finalization can
/// take about as long as the segment itself (measured: the live profile's 5 s
/// finalization budget fails on a 15 s file). Leave the segment length plus a margin.
const FILE_FINALIZE: Duration = Duration::from_secs(150);
/// Bound waiting for the dedicated decode OS thread on cancellation/failure so
/// a hung UNC or USB read cannot wedge cancellation or app exit.
const DECODE_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Segments given up in a row, each after its second attempt, before stopping.
const MAX_CONSECUTIVE_SEGMENT_FAILURES: usize = 3;
/// Waits between reconnection attempts: a Wi-Fi change, a VPN or a short outage
/// must not lose the rest of a long file.
const RECONNECT_BACKOFF_SECS: [u64; 5] = [1, 2, 5, 10, 30];
const MAX_CONSECUTIVE_RECONNECT_FAILURES: usize = RECONNECT_BACKOFF_SECS.len() + 1;

/// Waits before sending again a segment Rambler refused because it receives too
/// many requests.
const THROTTLE_BACKOFF_SECS: [u32; 3] = [10, 30, 60];
/// Tests wait for milliseconds instead.
const THROTTLE_UNIT: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_secs(1)
};

const SAMPLE_RATE: u128 = 16_000;
const PAUSE_SAMPLES: usize = FRAME_SAMPLES * 5; // 100 ms
const QUIET_RMS: u64 = 256;

#[derive(Default)]
pub(super) struct Outcome {
    pub duration_ms: Option<u64>,
    pub words: u64,
    pub note_id: Option<String>,
    pub error: Option<String>,
    pub audio_complete: bool,
}

impl Outcome {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            error: Some(message.into()),
            ..Self::default()
        }
    }
}

struct FileInput {
    pcm: PcmInput,
    job: Arc<Job>,
    samples: u64,
    closed: bool,
}

impl FileInput {
    fn new(pcm: PcmInput, job: Arc<Job>) -> Self {
        Self {
            pcm,
            job,
            samples: 0,
            closed: false,
        }
    }

    async fn next(&mut self) -> Result<Option<Bytes>, SourceError> {
        let chunk = self.pcm.next().await?;
        if let Some(chunk) = &chunk {
            self.samples += (chunk.len() / 2) as u64;
            let read_ms = decode::samples_ms(self.samples);
            self.job.update(|view| {
                if let Some(duration) = view.duration_ms.filter(|&ms| ms != 0) {
                    view.progress = (read_ms as f32 / duration as f32).clamp(0.0, 0.99);
                }
            });
        }
        Ok(chunk)
    }

    async fn close(&mut self) -> Result<(), SourceError> {
        if !self.closed {
            self.closed = true;
            self.pcm.close().await?;
        }
        Ok(())
    }
}

/// Thin wrapper around `Pcm16Opus` that records whether the engine actually
/// pulled at least one encoded audio packet for this segment. If a stale
/// HTTP/2 connection (GOAWAY) rejects the RPC before pulling audio, we can
/// reconnect a fresh `Engine` cleanly with zero lost audio.
struct TrackedAudio {
    inner: Pcm16Opus<PcmInput>,
    pulled: Arc<AtomicBool>,
}

impl AudioSource for TrackedAudio {
    fn next(&mut self) -> SourceFuture<'_, Result<Option<Bytes>, SourceError>> {
        Box::pin(async move {
            let chunk = self.inner.next().await?;
            if chunk.as_ref().is_some_and(|c| !c.is_empty()) {
                self.pulled.store(true, Ordering::Release);
            }
            Ok(chunk)
        })
    }

    fn close(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
        self.inner.close()
    }
}

#[derive(Default)]
struct Parts {
    /// Text of each segment, empty for a silent one; `None` for a gap.
    segments: Vec<Option<String>>,
    bytes: usize,
    words: u64,
}

impl Parts {
    fn push_result(&mut self, result: DictationResult) -> bool {
        self.push_outcome(result.interpret(RenderPolicy::AsrOnly))
    }

    fn push_outcome(&mut self, outcome: DictationOutcome) -> bool {
        match outcome {
            DictationOutcome::UsableText(rendered) => {
                if self.bytes + rendered.text.len() > rambler::MAX_DRAFT_BYTES {
                    return false;
                }
                self.bytes += rendered.text.len();
                self.words += rendered.text.unicode_words().count() as u64;
                self.segments.push(Some(rendered.text));
            }
            // Recognition completed and heard nothing: a pause, or the silence at
            // the end of a recording. Nothing is missing from the note.
            DictationOutcome::NoResult(NoResultReason::EmptyText | NoResultReason::NoFinals) => {
                self.segments.push(Some(String::new()));
            }
            // Safety blocks, adjudication/deletion and unknown outcomes are all
            // gaps; no candidate from them crosses into the note.
            _ => self.segments.push(None),
        }
        true
    }

    fn push_gap(&mut self) {
        self.segments.push(None);
    }

    fn has_admitted_text(&self) -> bool {
        self.segments.iter().any(|segment| {
            segment
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
        })
    }

    /// Render each contiguous admitted stretch once, never across a gap.
    fn note(&self, rules: &TextRules, failed: bool, locale: Locale) -> (String, u64, bool) {
        let gap_label = gap_marker(locale);
        let mut lines = Vec::new();
        let mut words = 0;
        let mut gap = failed;
        for run in self.segments.chunk_by(|a, b| a.is_some() == b.is_some()) {
            if run[0].is_some() {
                let joined = join_segment_texts(run.iter().filter_map(Option::as_deref));
                if joined.trim().is_empty() {
                    continue;
                }
                let rendered = text::render(&joined, rules);
                words += rendered.unicode_words().count() as u64;
                lines.push(rendered);
            } else {
                gap = true;
                lines.push(gap_label.into());
            }
        }
        if failed && lines.last().is_some_and(|line| line != gap_label) {
            lines.push(gap_label.into());
        }
        lines.dedup_by(|a, b| a == gap_label && b == gap_label);
        (lines.join("\n\n"), words, gap)
    }
}

/// Truncate `note` so `format!("{title}\n\n{note}")` NEVER exceeds `MAX_NOTE_CHARS`,
/// reserving room for any `"\n\n[Passage non transcrit]"` / `"\n\n[Untranscribed segment]"`
/// suffix up front. Returns `Some(words)` if truncation occurred.
pub(super) fn fit_note_body(title: &str, note: &mut String, locale: Locale) -> Option<u64> {
    let gap_label = gap_marker(locale);
    let header_chars = title.chars().count().saturating_add(2);
    let body_budget = MAX_NOTE_CHARS.saturating_sub(header_chars);
    note.char_indices().nth(body_budget)?;

    let marker = format!("\n\n{gap_label}");
    let marker_chars = marker.chars().count();
    if body_budget >= marker_chars {
        let keep_chars = body_budget - marker_chars;
        let cut = note
            .char_indices()
            .nth(keep_chars)
            .map_or(note.len(), |(i, _)| i);
        note.truncate(cut);
        let words = note.unicode_words().count() as u64;
        note.push_str(&marker);
        Some(words)
    } else {
        let truncated_gap: String = gap_label.chars().take(body_budget).collect();
        note.clear();
        note.push_str(&truncated_gap);
        Some(0)
    }
}

fn service_message(error: &EngineError, locale: Locale) -> &'static str {
    match rambler::connection_failure(error) {
        UnavailableReason::AccessRefused => t(
            locale,
            "Rambler refuse l’accès configuré. Vérifiez les réglages.",
            "Rambler rejected the configured access. Check your settings.",
        ),
        UnavailableReason::Network => t(
            locale,
            "La connexion à Rambler a été interrompue ou n’a pas répondu.",
            "The connection to Rambler was interrupted or timed out.",
        ),
        UnavailableReason::Throttled => t(
            locale,
            "Rambler reçoit trop de demandes. Réessayez plus tard.",
            "Rambler is receiving too many requests. Try again later.",
        ),
        _ => t(
            locale,
            "Rambler n’a pas pu terminer la reconnaissance.",
            "Rambler could not finish the recognition.",
        ),
    }
}

fn is_reconnectable_transport(error: &TransportError) -> bool {
    match error {
        TransportError::Closed
        | TransportError::Connect
        | TransportError::Resolve
        | TransportError::Timeout
        | TransportError::Grpc(
            Code::Unavailable
            | Code::DeadlineExceeded
            | Code::Aborted
            | Code::Internal
            | Code::Unknown,
        ) => true,
        TransportError::PrimaryAndCleanup(failure) => is_reconnectable_transport(failure.primary()),
        _ => false,
    }
}

fn is_reconnectable(error: &EngineError) -> bool {
    match error {
        EngineError::Closed | EngineError::FinalizeTimeout | EngineError::IncompleteSession(_) => {
            true
        }
        EngineError::Transport(transport) => is_reconnectable_transport(transport),
        _ => false,
    }
}

fn is_throttled_transport(error: &TransportError) -> bool {
    match error {
        TransportError::Grpc(Code::ResourceExhausted) => true,
        TransportError::PrimaryAndCleanup(failure) => is_throttled_transport(failure.primary()),
        _ => false,
    }
}

fn is_throttled(error: &EngineError) -> bool {
    matches!(error, EngineError::Transport(transport) if is_throttled_transport(transport))
}

/// The connection is over anyway once the whole file was recognized: failing to
/// close it cleanly takes nothing away from the note.
fn relevant_close_error(
    close_error: Option<EngineError>,
    reached_eof: bool,
    failed: bool,
) -> Option<EngineError> {
    close_error.filter(|_| !reached_eof && !failed)
}

pub(super) async fn run(
    path: PathBuf,
    job: &Arc<Job>,
    access: RamblerAccess,
    rules: TextRules,
    rambler_instructions: String,
    locale: Locale,
    sink: NoteSink,
) -> Outcome {
    let mut profile = InteractivePcmProfile::new(
        LongDictationOptions {
            segment_budget: FILE_SEGMENT,
            ..LongDictationOptions::default()
        },
        FILE_FINALIZE,
    )
    .expect("valid file transcription profile");
    profile.session.config.language = rules.language.code().into();
    profile.session.config.secondary_languages = rules.language.secondary_codes();
    profile.session.config.bias_terms = rambler::collect_bias_terms(&rules.lexicon, rules.profile);
    // As for live dictation: "Fidèle" keeps Rambler's transcription as it is.
    profile.session.config.preferences = if rules.profile == RenderProfile::Faithful {
        Vec::new()
    } else {
        rambler::rambler_preferences(&rambler_instructions)
    };
    profile.session.context = ContextInput::None;
    profile.session.credentials = Some(Arc::new(access.metadata().clone()));
    run_with_profile(
        path,
        job,
        access.transport_config(),
        profile,
        rules,
        locale,
        sink,
    )
    .await
}

pub(super) async fn run_with_profile(
    path: PathBuf,
    job: &Arc<Job>,
    config: rambler_transport::TransportConfig,
    profile: InteractivePcmProfile,
    rules: TextRules,
    locale: Locale,
    sink: NoteSink,
) -> Outcome {
    // Keep the machine from auto-sleeping for the entire transcription job
    // (decode + upload + finalization + note save), restoring on drop.
    #[cfg(windows)]
    let _keep_awake = super::native::SleepInhibitor::acquire();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let _keep_awake = super::linux::SleepInhibitor::acquire();

    let (mut writer, pcm) = pcm_channel();
    let (ready, opened) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel();
    let stop = job.cancelled.child_token();
    let decoder_stop = stop.clone();
    let runtime = tokio::runtime::Handle::current();

    // Run Media Foundation / file decoding on a dedicated OS thread, never on
    // Tokio's reused `spawn_blocking` thread pool (avoids COM apartment collisions).
    let spawned = std::thread::Builder::new()
        .name("sambler-mf-decode".into())
        .spawn(move || {
            let result = (|| {
                let duration = decode::decode(
                    &path,
                    &decoder_stop,
                    |duration| ready.send(duration).map_err(|_| AudioError::Stopped),
                    |chunk| {
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                _ = decoder_stop.cancelled() => Err(AudioError::Stopped),
                                permit = writer.reserve() => permit
                                    .map_err(|_| AudioError::Stopped)?
                                    .send(chunk)
                                    .map_err(|_| AudioError::Stopped),
                            }
                        })
                    },
                )?;
                writer.finish().map_err(|_| AudioError::Stopped)?;
                Ok::<_, AudioError>(duration)
            })();
            // Ensure all decoder/COM/MF objects are dropped before signaling completion.
            let _ = done_tx.send(result);
        });
    if spawned.is_err() {
        return Outcome::failed(AudioError::Read.message(locale));
    }

    let opened = tokio::select! {
        biased;
        _ = job.cancelled.cancelled() => None,
        result = opened => result.ok(),
    };
    let Some(duration) = opened else {
        drop(pcm);
        stop.cancel();
        return match tokio::time::timeout(DECODE_JOIN_TIMEOUT, done_rx).await {
            Ok(Ok(Err(error))) => Outcome::failed(error.message(locale)),
            _ => Outcome::failed(AudioError::Read.message(locale)),
        };
    };
    // Emit duration immediately so the UI shows total length right away
    // instead of waiting for the 250 ms progress throttle.
    job.update_immediate(|view| view.duration_ms = duration);

    let initial_engine = tokio::select! {
        biased;
        _ = job.cancelled.cancelled() => None,
        engine = Engine::connect_ready(config.clone()) => Some(engine),
    };
    let mut parts = Parts::default();
    let (mut error, tail_missing) = match initial_engine {
        Some(Ok(engine)) => collect(engine, config, pcm, job, profile, locale, &mut parts).await,
        other => {
            drop(pcm);
            (
                other
                    .and_then(Result::err)
                    .map(|error| service_message(&error, locale)),
                true,
            )
        }
    };
    stop.cancel();
    let duration_ms = match tokio::time::timeout(DECODE_JOIN_TIMEOUT, done_rx).await {
        Ok(Ok(Ok(duration))) => Some(duration),
        Ok(Ok(Err(AudioError::Stopped))) => None,
        Ok(Ok(Err(audio))) => {
            // Failures in the decoder thread are more precise than the SDK's
            // InputAbandoned, and do not leak its original I/O diagnostics.
            return save(
                job,
                sink,
                rules,
                parts,
                true,
                locale,
                Outcome::failed(audio.message(locale)),
            )
            .await;
        }
        _ => {
            if job.cancelled.is_cancelled() {
                return Outcome::default();
            }
            return save(
                job,
                sink,
                rules,
                parts,
                true,
                locale,
                Outcome::failed(AudioError::Read.message(locale)),
            )
            .await;
        }
    };
    if duration_ms.is_none() && !job.cancelled.is_cancelled() && error.is_none() {
        error = Some(incomplete_audio_message(locale));
    }
    save(
        job,
        sink,
        rules,
        parts,
        tail_missing || duration_ms.is_none(),
        locale,
        Outcome {
            duration_ms,
            error: error.map(str::to_owned),
            audio_complete: duration_ms.is_some() && error.is_none(),
            ..Outcome::default()
        },
    )
    .await
}

#[derive(Clone, Copy)]
struct SegmentPolicy {
    max_samples: usize,
    search_start: usize,
    budget: Duration,
    pause_search: Duration,
}

impl SegmentPolicy {
    fn new(options: LongDictationOptions) -> Result<Self, EngineError> {
        let budget = options.segment_budget;
        let pause_search = options.pause_search;
        if budget > MAX_LONG_SEGMENT_BUDGET || pause_search >= budget {
            return Err(EngineError::InvalidConfig);
        }
        let samples =
            |duration: Duration| (duration.as_nanos() * SAMPLE_RATE / 1_000_000_000) as usize;
        let max_samples = samples(budget);
        let search_samples = samples(pause_search);
        if search_samples >= max_samples {
            return Err(EngineError::InvalidConfig);
        }
        Ok(Self {
            max_samples,
            search_start: max_samples - search_samples,
            budget,
            pause_search,
        })
    }
}

struct PcmRead {
    source: FileInput,
    pending: Bytes,
    low_byte: Option<u8>,
    /// PCM taken since the start of the segment (at most 120 s, 3.8 MB), so that
    /// a segment lost to a network failure can be sent again.
    taken: Vec<Bytes>,
    /// PCM to serve again before reading further.
    replay: VecDeque<Bytes>,
}

impl PcmRead {
    fn new(source: FileInput) -> Self {
        Self {
            source,
            pending: Bytes::new(),
            low_byte: None,
            taken: Vec::new(),
            replay: VecDeque::new(),
        }
    }

    fn available(&self) -> usize {
        if let Some(chunk) = self.replay.front() {
            return chunk.len() / 2;
        }
        if self.low_byte.is_some() {
            usize::from(!self.pending.is_empty())
        } else {
            self.pending.len() / 2
        }
    }

    async fn fill(&mut self) -> Result<bool, EngineError> {
        while self.available() == 0 {
            if let [low] = self.pending.as_ref() {
                self.low_byte = Some(*low);
                self.pending = Bytes::new();
            }
            tokio::task::consume_budget().await;
            match self.source.next().await.map_err(EngineError::Audio)? {
                None if self.low_byte.is_some() => {
                    return Err(EngineError::Audio(SourceError::new(
                        SdkAudioError::TruncatedPcm,
                    )));
                }
                None => return Ok(false),
                Some(chunk) if chunk.len() > MAX_INPUT_BYTES => {
                    return Err(EngineError::Audio(SourceError::new(
                        SdkAudioError::InputLimit,
                    )));
                }
                Some(chunk) => self.pending = chunk,
            }
        }
        Ok(true)
    }

    fn take(&mut self, samples: usize) -> Bytes {
        let chunk = if let Some(mut chunk) = self.replay.pop_front() {
            let head = chunk.split_to((samples * 2).min(chunk.len()));
            if !chunk.is_empty() {
                self.replay.push_front(chunk);
            }
            head
        } else if let Some(low) = self.low_byte.take() {
            debug_assert_eq!(samples, 1);
            Bytes::copy_from_slice(&[low, self.pending.split_to(1)[0]])
        } else {
            self.pending.split_to(samples * 2)
        };
        self.taken.push(chunk.clone());
        chunk
    }

    /// The segments read so far are settled; forget their audio.
    fn start_segment(&mut self) {
        self.taken.clear();
    }

    /// Serve the current segment again from its first sample.
    fn rewind_segment(&mut self) {
        for chunk in self.taken.drain(..).rev() {
            self.replay.push_front(chunk);
        }
    }

    async fn close(&mut self) -> Result<(), EngineError> {
        self.source.close().await.map_err(EngineError::AudioCleanup)
    }
}

/// Connect again after a loss. `None` when the job was cancelled meanwhile.
async fn reconnect(
    config: &rambler_transport::TransportConfig,
    job: &Job,
) -> Option<Result<Engine, EngineError>> {
    let mut failures = 0;
    loop {
        let result = tokio::select! {
            biased;
            _ = job.cancelled.cancelled() => return None,
            result = Engine::connect_ready(config.clone()) => result,
        };
        match result {
            Err(error)
                if is_reconnectable(&error)
                    && failures + 1 < MAX_CONSECUTIVE_RECONNECT_FAILURES =>
            {
                let delay = Duration::from_secs(RECONNECT_BACKOFF_SECS[failures]);
                failures += 1;
                tokio::select! {
                    biased;
                    _ = job.cancelled.cancelled() => return None,
                    _ = tokio::time::sleep(delay) => (),
                }
            }
            result => return Some(result),
        }
    }
}

/// Returns `(error_message, tail_missing)` where `tail_missing` is `true` only
/// when collection stopped before draining the audio stream to EOF.
async fn collect(
    initial_engine: Engine,
    config: rambler_transport::TransportConfig,
    pcm: PcmInput,
    job: &Arc<Job>,
    profile: InteractivePcmProfile,
    locale: Locale,
    parts: &mut Parts,
) -> (Option<&'static str>, bool) {
    let policy = match SegmentPolicy::new(profile.segmentation) {
        Ok(policy) => policy,
        Err(error) => {
            let _ = initial_engine.close().await;
            return (Some(service_message(&error, locale)), true);
        }
    };
    if !matches!(profile.session.context, ContextInput::None) {
        let _ = initial_engine.close().await;
        return (
            Some(service_message(&EngineError::InvalidConfig, locale)),
            true,
        );
    }

    let mut engine = Some(initial_engine);
    let mut reader = PcmRead::new(FileInput::new(pcm, job.clone()));
    let mut too_large = false;
    let mut reached_eof = false;
    let mut last_error: Option<&'static str> = None;
    let mut consecutive_failures = 0usize;
    // Second attempts of the current segment: one for an idle connection found
    // dead before any audio left, one for a failure in the middle of it.
    let mut retried_unpulled = false;
    let mut retried = false;
    // Attempts of the current segment refused for lack of capacity.
    let mut throttled = 0usize;

    loop {
        if job.cancelled.is_cancelled() || too_large {
            break;
        }
        let has_more = tokio::select! {
            biased;
            _ = job.cancelled.cancelled() => break,
            filled = reader.fill() => match filled {
                Ok(more) => more,
                Err(error) => {
                    last_error = Some(service_message(&error, locale));
                    break;
                }
            },
        };
        if !has_more {
            reached_eof = true;
            break;
        }

        // Reconnect a fresh Engine cleanly if the previous segment dropped the
        // connection (e.g. HTTP/2 GOAWAY or transient network disconnect).
        if engine.is_none() {
            match reconnect(&config, job).await {
                Some(Ok(fresh)) => engine = Some(fresh),
                Some(Err(error)) => {
                    last_error = Some(service_message(&error, locale));
                    parts.push_gap();
                    break;
                }
                None => break,
            }
        }

        reader.start_segment();
        let first_sample = reader.take(1);
        let (mut writer, input) = pcm_channel();
        if writer
            .reserve()
            .await
            .ok()
            .and_then(|permit| permit.send(first_sample).ok())
            .is_none()
        {
            last_error = Some(service_message(&EngineError::Supervisor, locale));
            break;
        }
        let pulled = Arc::new(AtomicBool::new(false));
        let audio = Box::new(TrackedAudio {
            inner: Pcm16Opus::new(input, EncoderConfig::default()),
            pulled: pulled.clone(),
        });
        let cutoff = Instant::now() + policy.budget;
        let segment_outcome = {
            let engine_ref = engine.as_ref().expect("engine connected");
            let completion = collect_dictation(
                engine_ref,
                audio,
                profile.session.clone(),
                CollectorLimits::default(),
            );
            let run = drive_segment(&mut reader, policy, cutoff, writer, completion);
            tokio::select! {
                biased;
                _ = job.cancelled.cancelled() => None,
                result = run => Some(result),
            }
        };

        let Some(segment_outcome) = segment_outcome else {
            break;
        };

        match segment_outcome {
            Ok((result, _samples)) => {
                consecutive_failures = 0;
                retried_unpulled = false;
                retried = false;
                throttled = 0;
                if !parts.push_result(result) {
                    too_large = true;
                }
                job.update(|view| view.words = parts.words);
            }
            Err((error, samples)) => {
                if matches!(error, EngineError::Audio(_) | EngineError::AudioCleanup(_)) {
                    last_error = Some(service_message(&error, locale));
                    break;
                }
                if is_throttled(&error)
                    && let Some(&delay) = THROTTLE_BACKOFF_SECS.get(throttled)
                {
                    throttled += 1;
                    reader.rewind_segment();
                    // The connection itself is fine: keep it.
                    tokio::select! {
                        biased;
                        _ = job.cancelled.cancelled() => break,
                        _ = tokio::time::sleep(THROTTLE_UNIT * delay) => continue,
                    }
                }
                let reconnectable = is_reconnectable(&error);
                if let Some(old) = engine.take() {
                    let _ = old.close().await;
                }
                // The stale Engine may have died between segments (GOAWAY /
                // closed), before pulling audio or advancing past the 1-sample
                // probe: that is not a failure of this segment. Either way, send
                // its audio again on a fresh Engine.
                if reconnectable {
                    let unpulled = samples == 1 && !pulled.load(Ordering::Acquire);
                    let used = if unpulled && !retried_unpulled {
                        &mut retried_unpulled
                    } else {
                        &mut retried
                    };
                    if !std::mem::replace(used, true) {
                        reader.rewind_segment();
                        continue;
                    }
                }
                retried_unpulled = false;
                retried = false;
                parts.push_gap();
                last_error = Some(service_message(&error, locale));
                consecutive_failures += 1;
                if !reconnectable || consecutive_failures >= MAX_CONSECUTIVE_SEGMENT_FAILURES {
                    break;
                }
            }
        }
    }

    let _ = reader.close().await;
    let close_error = match engine {
        Some(engine) => engine.close().await.err(),
        None => None,
    };
    if too_large {
        return (Some(too_much_text_message(locale)), true);
    }
    if job.cancelled.is_cancelled() {
        return (None, false);
    }
    (
        last_error.or_else(|| {
            relevant_close_error(close_error, reached_eof, last_error.is_some())
                .map(|error| service_message(&error, locale))
        }),
        !reached_eof,
    )
}

#[cfg(test)]
pub(super) fn note_from_outcomes(
    outcomes: impl IntoIterator<Item = DictationOutcome>,
    rules: &TextRules,
) -> (String, bool) {
    let mut parts = Parts::default();
    for outcome in outcomes {
        assert!(parts.push_outcome(outcome));
    }
    let (note, _, gap) = parts.note(rules, false, Locale::Fr);
    (note, gap)
}

async fn drive_segment(
    pcm: &mut PcmRead,
    policy: SegmentPolicy,
    cutoff: Instant,
    writer: PcmSender,
    completion: impl Future<Output = Result<DictationResult, EngineError>>,
) -> Result<(DictationResult, usize), (EngineError, usize)> {
    let mut samples = 1; // First sample was queued before opening the segment.
    tokio::pin!(completion);
    let result = tokio::select! {
        biased;
        result = &mut completion => result,
        fed = feed_segment(pcm, policy, cutoff, writer, &mut samples) => {
            fed.and(completion.await)
        }
    };
    match result {
        Ok(dictation) => Ok((dictation, samples)),
        Err(error) => Err((error, samples)),
    }
}

enum FeedEnd {
    Cut,
    Eof,
    Closed,
}

async fn feed_segment(
    pcm: &mut PcmRead,
    policy: SegmentPolicy,
    cutoff: Instant,
    mut writer: PcmSender,
    samples: &mut usize,
) -> Result<(), EngineError> {
    let end = tokio::select! {
        biased;
        _ = sleep_until(cutoff) => FeedEnd::Cut,
        result = pump(pcm, policy, cutoff, &mut writer, samples) => result?,
    };
    match end {
        FeedEnd::Eof | FeedEnd::Cut => {
            let _ = writer.finish();
        }
        FeedEnd::Closed => (),
    }
    Ok(())
}

async fn pump(
    pcm: &mut PcmRead,
    policy: SegmentPolicy,
    cutoff: Instant,
    writer: &mut PcmSender,
    samples: &mut usize,
) -> Result<FeedEnd, EngineError> {
    let mut block_len = 0;
    let mut sum_squares = 0;
    while *samples < policy.max_samples {
        if !pcm.fill().await? {
            return Ok(FeedEnd::Eof);
        }
        let Ok(permit) = writer.reserve().await else {
            return Ok(FeedEnd::Closed);
        };
        let now = Instant::now();
        if now >= cutoff {
            return Ok(FeedEnd::Cut);
        }
        let searching = !policy.pause_search.is_zero()
            && (*samples >= policy.search_start || now >= cutoff - policy.pause_search);
        let boundary = if searching {
            PAUSE_SAMPLES - block_len
        } else {
            policy.search_start - *samples
        };
        let n = pcm
            .available()
            .min(PAUSE_SAMPLES)
            .min(policy.max_samples - *samples)
            .min(boundary);
        let chunk = pcm.take(n);
        if searching {
            sum_squares += chunk
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&bytes| {
                    let sample = i64::from(i16::from_le_bytes(bytes));
                    (sample * sample) as u64
                })
                .sum::<u64>();
            block_len += n;
        }
        if permit.send(chunk).is_err() {
            return Ok(FeedEnd::Closed);
        }
        *samples += n;
        if block_len == PAUSE_SAMPLES {
            if sum_squares <= QUIET_RMS * QUIET_RMS * PAUSE_SAMPLES as u64 {
                return Ok(FeedEnd::Cut);
            }
            block_len = 0;
            sum_squares = 0;
        }
    }
    Ok(FeedEnd::Cut)
}

async fn save(
    job: &Arc<Job>,
    sink: NoteSink,
    rules: TextRules,
    parts: Parts,
    tail_missing: bool,
    locale: Locale,
    mut outcome: Outcome,
) -> Outcome {
    if job.cancelled.is_cancelled() {
        return outcome;
    }
    if !parts.has_admitted_text() {
        // Silent file or zero recognized speech: never create a junk Carnet note
        // containing only `[Passage non transcrit]`.
        if outcome.error.is_none() {
            outcome.error = Some(no_speech_message(locale).into());
        }
        return outcome;
    }
    let job = job.clone();
    // Neither local rendering nor a synchronous Carnet write belongs on the
    // runtime used by the live controller. Cancel can still win during render.
    tokio::task::spawn_blocking(move || {
        let title = format!("Transcription · {}", job.view().file_name);
        let (mut note, words, gap) = parts.note(&rules, tail_missing, locale);
        outcome.words = words;
        if gap && outcome.error.is_none() {
            outcome.error = Some(partial_message(locale).into());
        }
        if let Some(truncated_words) = fit_note_body(&title, &mut note, locale) {
            outcome.words = truncated_words;
            outcome.error = Some(too_much_text_message(locale).into());
        }
        if job.begin_save() {
            match sink(&title, &note) {
                Ok(id) => outcome.note_id = Some(id),
                Err(_) => outcome.error = Some(note_failed_message(locale).into()), // Never forward sink internals/paths.
            }
        }
        outcome
    })
    .await
    .unwrap_or_else(|_| Outcome::failed(note_failed_message(locale)))
}

#[cfg(test)]
#[allow(clippy::duplicate_mod)]
#[path = "../../../../crates/rambler-engine/tests/common/mod.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use rambler_protocol::{
        RECOGNITION_RESPONSE,
        wire::{bytes_field as b, string_field as s, varint_field as v},
    };
    use std::sync::{Mutex, atomic::AtomicUsize};

    /// 600 ms of silence: two segments of 300 ms.
    fn silence() -> Vec<u8> {
        let data = 19_200_u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16_u32.to_le_bytes());
        for field in [1_u16, 1] {
            wav.extend(field.to_le_bytes());
        }
        for field in [16_000_u32, 32_000] {
            wav.extend(field.to_le_bytes());
        }
        for field in [2_u16, 16] {
            wav.extend(field.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend(data.to_le_bytes());
        wav.resize(wav.len() + data as usize, 0);
        wav
    }

    /// The second segment is refused `refusals` times for lack of capacity.
    async fn throttled_file(refusals: usize) -> (usize, Outcome, Option<String>) {
        let index = Arc::new(AtomicUsize::new(0));
        let server = fixture::TestServer::new({
            let index = index.clone();
            move |request| {
                let i = index.fetch_add(1, Ordering::Relaxed);
                async move {
                    let _ = fixture::drain(request.into_inner()).await;
                    if (1..=refusals).contains(&i) {
                        return Err(tonic::Status::resource_exhausted("too many requests"));
                    }
                    let hypothesis = b(3, &s(1, "Passage.").unwrap()).unwrap();
                    let recognition = [v(1, 1).unwrap(), b(3, &hypothesis).unwrap()].concat();
                    Ok(fixture::replies(futures_util::stream::iter(vec![
                        Ok(Bytes::from(
                            b(RECOGNITION_RESPONSE, &b(1, &recognition).unwrap()).unwrap(),
                        )),
                        Ok(Bytes::from_static(b"\x08\x01")),
                    ])))
                }
            }
        })
        .await;
        let config = rambler_transport::TransportConfig::loopback(server.address).unwrap();
        let mut profile = InteractivePcmProfile::default();
        profile.segmentation.segment_budget = Duration::from_millis(300);
        profile.segmentation.pause_search = Duration::ZERO;
        let path =
            std::env::temp_dir().join(format!("sambler-throttled-{}.wav", uuid::Uuid::new_v4()));
        std::fs::write(&path, silence()).unwrap();
        let job = Arc::new(Job::new("throttled.wav".into(), Arc::new(|_| {})));
        let note = Arc::new(Mutex::new(None));
        let sink: NoteSink = {
            let note = note.clone();
            Arc::new(move |_, text| {
                *note.lock().unwrap() = Some(text.to_owned());
                Ok("note".into())
            })
        };
        let rules = TextRules {
            profile: RenderProfile::Faithful,
            ..TextRules::default()
        };
        let outcome = fixture::bounded(run_with_profile(
            path.clone(),
            &job,
            config,
            profile,
            rules,
            Locale::Fr,
            sink,
        ))
        .await;
        let _ = std::fs::remove_file(path);
        fixture::bounded(server.close()).await;
        let note = note.lock().unwrap().take();
        (index.load(Ordering::Relaxed), outcome, note)
    }

    #[tokio::test]
    async fn a_throttled_segment_is_sent_again_a_few_times() {
        let retries = THROTTLE_BACKOFF_SECS.len();
        let (requests, outcome, note) = throttled_file(retries).await;
        assert_eq!(requests, retries + 2);
        assert_eq!(outcome.error, None);
        assert_eq!(note.as_deref(), Some("Passage. Passage."));

        let (requests, outcome, note) = throttled_file(usize::MAX).await;
        assert_eq!(requests, retries + 2);
        assert_eq!(
            outcome.error.as_deref(),
            Some("Rambler reçoit trop de demandes. Réessayez plus tard.")
        );
        assert_eq!(note.as_deref(), Some("Passage.\n\n[Passage non transcrit]"));
    }

    #[test]
    fn a_failed_closing_only_counts_when_the_file_was_cut_short() {
        let error = || Some(EngineError::Closed);
        assert!(relevant_close_error(error(), true, false).is_none());
        assert!(relevant_close_error(error(), false, true).is_none());
        assert!(relevant_close_error(error(), false, false).is_some());
        assert!(relevant_close_error(None, false, false).is_none());
    }
}
