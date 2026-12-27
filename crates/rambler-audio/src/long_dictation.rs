use crate::{
    AudioError, EncoderConfig, FRAME_SAMPLES, MAX_INPUT_BYTES, Pcm16Opus, PcmSender,
    lifecycle::SourceOwner, pcm_channel,
};
use bytes::Bytes;
use rambler_engine::{
    AudioSource, CollectorLimits, ContextInput, DictationObservation, DictationOutcome,
    DictationResult, Engine, EngineError, RECOMMENDED_FINALIZE_TIMEOUT, RenderPolicy,
    SessionOptions, SourceError, SourceFuture, collect_dictation, collect_dictation_with_observer,
};
use std::{fmt, future::Future, ops::Range, sync::Arc, time::Duration};
use tokio::time::{Instant, sleep_until};

const SAMPLE_RATE: u128 = 16_000;
const PAUSE_SAMPLES: usize = FRAME_SAMPLES * 5; // 100 ms
const QUIET_RMS: u64 = 256;
const MAX_ADAPTIVE_QUIET_RMS: u64 = 1800;
const NOISE_WINDOW_FRAMES: usize = 1500; // 30 s of 20 ms frames
const MIN_ADAPTIVE_FRAMES: usize = 15; // 300 ms minimum history

/// Largest permitted audio budget for a single long-dictation segment.
pub const MAX_LONG_SEGMENT_BUDGET: Duration = Duration::from_secs(280);

/// Suggested post-audio finalization budget for long live-dictation segments
/// (e.g. 120 s rollover), giving server-side finalization extra headroom on
/// long utterances while keeping short takes responsive.
pub const RECOMMENDED_LONG_FINALIZE_TIMEOUT: Duration = Duration::from_secs(8);

/// Rollover policy for caller-provided 16 kHz mono PCM16LE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LongDictationOptions {
    /// Cut no later than this amount of admitted audio or elapsed segment time,
    /// whichever arrives first. Defaults to 240 s, at most 280 s, at least one
    /// sample. The PCM count rounds down to a whole sample.
    pub segment_budget: Duration,
    /// Look for a pause during the last part of the audio or wall budget.
    /// Defaults to 5 s; zero disables pause detection. Must be less than the
    /// budget (also after rounding both down to whole samples).
    pub pause_search: Duration,
}
impl Default for LongDictationOptions {
    fn default() -> Self {
        Self {
            segment_budget: Duration::from_secs(240),
            pause_search: Duration::from_secs(5),
        }
    }
}

/// Opt-in budgets for interactive, context-free PCM dictation via
/// [`collect_long_pcm_dictation`] or [`stream_long_pcm_dictation`].
/// The current defaults are a 120 s segment, 5 s pause search, 5 s separate
/// finalization budget, and a 135 s overall deadline **per RPC**. There is no
/// fixed duration limit for a whole capture: the host owns stopping its source.
///
/// Edit `session` to configure the protocol, credentials, or explicit deadlines.
/// The collector does not reinterpret those deadlines or extend them on rollover.
#[derive(Clone)]
pub struct InteractivePcmProfile {
    pub segmentation: LongDictationOptions,
    pub session: SessionOptions,
}
impl Default for InteractivePcmProfile {
    fn default() -> Self {
        Self::new(
            LongDictationOptions {
                segment_budget: Duration::from_secs(120),
                ..LongDictationOptions::default()
            },
            RECOMMENDED_FINALIZE_TIMEOUT,
        )
        .expect("valid built-in interactive profile")
    }
}
impl InteractivePcmProfile {
    /// Derive the per-RPC overall deadline as segment budget + 10 s for
    /// setup/drain + the separate finalization budget. The latter starts at
    /// clean encoded-source EOF and cleanup, not at the last microphone sample.
    /// The overall deadline may expire first. Explicit overrides on `session`
    /// keep their usual semantics; change segmentation via this constructor to
    /// derive a matching deadline rather than mutating the segment config alone.
    pub fn new(
        segmentation: LongDictationOptions,
        finalize_timeout: Duration,
    ) -> Result<Self, EngineError> {
        Policy::new(segmentation)?;
        if finalize_timeout.is_zero() {
            return Err(EngineError::InvalidConfig);
        }
        let timeout = segmentation
            .segment_budget
            .checked_add(Duration::from_secs(10))
            .and_then(|duration| duration.checked_add(finalize_timeout))
            .ok_or(EngineError::InvalidConfig)?;
        Ok(Self {
            segmentation,
            session: SessionOptions {
                timeout,
                finalize_timeout: Some(finalize_timeout),
                ..SessionOptions::default()
            },
        })
    }

    /// Update `session.finalize_timeout` and recalculate `session.timeout` to
    /// match `segmentation.segment_budget + 10 s + finalize_timeout`, preserving
    /// all other fields on `session`.
    pub fn with_finalize_timeout(
        mut self,
        finalize_timeout: Duration,
    ) -> Result<Self, EngineError> {
        let updated = Self::new(self.segmentation, finalize_timeout)?;
        self.session.timeout = updated.session.timeout;
        self.session.finalize_timeout = updated.session.finalize_timeout;
        Ok(self)
    }
}

/// Supplies an [`Engine`] for each segment of a long dictation and can
/// transparently replace a dead idle connection before any audio is admitted.
pub trait EngineProvider: Send {
    /// Return the engine to use for the next segment.
    fn engine(&mut self) -> SourceFuture<'_, Result<Arc<Engine>, EngineError>>;

    /// Called only when a segment fails before local RPC admission (zero audio
    /// read/sent on the wire: [`EngineError::is_pre_admission_connection_loss`]).
    /// Returning `Ok(Some(fresh))` retries that segment once with the exact
    /// buffered PCM without closing the upstream capture source.
    fn reconnect(
        &mut self,
        _dead: &Arc<Engine>,
    ) -> SourceFuture<'_, Result<Option<Arc<Engine>>, EngineError>> {
        Box::pin(async { Ok(None) })
    }
}

/// Cleanly completed sessions in capture order. No editor context is sent.
#[derive(Default)]
pub struct LongDictationResult {
    pub segments: Vec<DictationResult>,
}
impl fmt::Debug for LongDictationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LongDictationResult")
            .field("segment_count", &self.segments.len())
            .finish_non_exhaustive()
    }
}
impl LongDictationResult {
    /// Join only usable strict text from every segment using [`crate::join_segment_texts`].
    /// The first segment without usable text makes the entire projection fail;
    /// no-result, review and deletion outcomes map to [`EngineError::AmbiguousResult`].
    /// No segments yields an empty string. Inspect the individual results for details.
    pub fn text(&self) -> Result<String, EngineError> {
        let mut joined = crate::segment_text::SegmentText::default();
        for segment in &self.segments {
            match segment.interpret(RenderPolicy::Strict) {
                DictationOutcome::UsableText(rendered) => joined.push(&rendered.text),
                DictationOutcome::SafetyBlocked => return Err(EngineError::SafetyBlocked),
                DictationOutcome::UnrecognizedSafety => {
                    return Err(EngineError::UnrecognizedSafety);
                }
                _ => return Err(EngineError::AmbiguousResult),
            }
        }
        Ok(joined.finish())
    }
}

/// The first failure, with only the preceding cleanly completed sessions.
/// Neither this helper nor its error path replays or resumes audio.
#[derive(Debug, thiserror::Error)]
#[error("long dictation failed after {} completed segment(s): {cause}", .completed.segments.len())]
pub struct LongDictationError {
    pub completed: LongDictationResult,
    #[source]
    pub cause: EngineError,
}

/// Response previews remain provisional, including final-looking responses and END.
#[non_exhaustive]
pub enum LongDictationObservation<'a> {
    Response {
        /// Zero-based index in capture order.
        segment_index: usize,
        observation: DictationObservation<'a>,
    },
    /// Signals that the segment completed successfully; clear its preview here.
    /// This signal does not imply that strict text can be projected.
    SegmentCompleted {
        /// Zero-based index in capture order.
        segment_index: usize,
        /// Absolute half-open sample range in the 16 kHz input to this helper
        /// (after any caller-supplied resampling). Excludes Opus padding.
        sample_range: Range<u64>,
    },
}

/// Ownership of one terminally successful RPC's result and its input location.
/// Success does not imply that the result contains safe or unambiguous text.
pub struct CompletedDictationSegment {
    /// Zero-based index in capture order.
    pub segment_index: usize,
    /// Absolute half-open range in the collector's 16 kHz PCM input, excluding
    /// Opus padding. If resampling upstream, these are post-resampling indices.
    pub sample_range: Range<u64>,
    /// Structured finals; use `result.interpret(...)` before accepting text.
    pub result: DictationResult,
}
impl fmt::Debug for CompletedDictationSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletedDictationSegment")
            .field("segment_index", &self.segment_index)
            .field("sample_range", &self.sample_range)
            .finish_non_exhaustive()
    }
}

type Observer<'a> = &'a mut (dyn for<'event> FnMut(LongDictationObservation<'event>) + Send + 'a);
type SegmentSink<'a> = &'a mut (dyn FnMut(CompletedDictationSegment) + Send + 'a);

/// Collect successive live-PCM segments on an existing shared engine.
///
/// Pass a [`crate::PcmInput`] (drive its producer concurrently) or compose with
/// [`crate::Pcm48kTo16k`] for caller-owned 48 kHz PCM. Source chunks may split
/// samples at arbitrary byte boundaries (maximum logical length: 8 MiB per
/// chunk); clean EOF requires a whole number of samples. No RPC is opened until
/// a complete sample is available, including after rollover; empty input opens
/// no sessions. Input may backpressure while each segment finalizes. Use a
/// bounded handoff outside capture callbacks.
///
/// The search starts when either the sample count or the wall clock enters the
/// configured search window. Cut at the end of the first full non-overlapping
/// 100 ms block in that window whose RMS is at most 256 PCM16 units, otherwise
/// at the sample or wall budget. This is a low-energy heuristic, not VAD. Wall
/// time can force an earlier cut if capture or upload is slow. No samples are
/// discarded or repeated at a cut, and each segment has a fresh Opus/Ogg stream.
///
/// Each writer finishes normally at a cut, and its collector must complete before
/// the next session starts. Pass `SessionOptions` unchanged per segment, except
/// that a non-`None` context is rejected. Use [`InteractivePcmProfile`] for
/// ready-to-use capture and finalization budgets, or raise the ordinary 30 s
/// [`SessionOptions::timeout`] yourself to leave room for audio and finalization
/// (for example, 270 s with a 240 s segment budget). The segment budget ends
/// audio intake, not finalization; a slow peer can still fail. Collector retention
/// limits apply per segment, not to the accumulated result. No session deadline
/// runs while waiting for the first sample of a segment; bound overall capture
/// and between-segment idle waits at the application level.
///
/// On failure, remaining capture is closed and the error owns earlier committed
/// segments. As with other [`AudioSource`] consumers, the source's `next` must
/// tolerate cancellation and its `close` must cooperate: close is awaited even
/// beyond session deadlines. Dropping the future returns no result, cancels any
/// active session, and schedules best-effort source closure on the live runtime.
/// Keep Tokio alive and use [`Engine::close`] at application shutdown to await
/// engine cleanup.
pub fn collect_long_pcm_dictation(
    engine: &Engine,
    pcm: impl AudioSource,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
) -> impl Future<Output = Result<LongDictationResult, LongDictationError>> + Send + '_ {
    collect_accumulated(
        engine,
        SourceOwner::new(pcm),
        session,
        limits,
        options,
        None,
    )
}

/// Like [`collect_long_pcm_dictation`], with a synchronous, nonblocking observer.
/// Preview is per segment and must be cleared on `SegmentCompleted`, failure or
/// cancellation. This callback is not an authorization for editor/system effects.
pub fn collect_long_pcm_dictation_with_observer<'a>(
    engine: &'a Engine,
    pcm: impl AudioSource,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    observer: Observer<'a>,
) -> impl Future<Output = Result<LongDictationResult, LongDictationError>> + Send + 'a {
    collect_accumulated(
        engine,
        SourceOwner::new(pcm),
        session,
        limits,
        options,
        Some(observer),
    )
}

/// Run the same segmentation and per-RPC collection as [`collect_long_pcm_dictation`],
/// moving each successful result to `sink` exactly once, in order, before opening
/// the next RPC. The collector does not retain delivered results or copy the
/// whole capture. Limits and backpressure still apply per segment.
///
/// The sink runs synchronously in the collecting task; keep it nonblocking. The
/// SDK does not log or queue its results. The structured result can contain
/// private or safety-blocked candidates. Do not log its text or apply editor
/// effects; use [`DictationResult::check_safety`] or [`DictationResult::render`]
/// when deciding whether a result may be used.
///
/// For a normal stop, finish the source (e.g. [`PcmSender::finish`]) and keep
/// polling: the collector drains admitted PCM and finalizes the last nonempty
/// segment. `Ok(())` means the whole source completed and closed successfully.
/// On a later error the collector closes the source and returns the cause, with
/// no replay and no result for the failed segment. For an explicit abort, drop
/// the future: this cancels the active RPC and schedules best-effort source
/// closure on the live Tokio runtime. Ownership of earlier deliveries is never
/// revoked. Keep the runtime alive and use [`Engine::close`] at shutdown to await
/// outstanding engine cleanup.
pub fn stream_long_pcm_dictation<'a>(
    engine: &'a Engine,
    pcm: impl AudioSource,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    sink: SegmentSink<'a>,
) -> impl Future<Output = Result<(), EngineError>> + Send + 'a {
    collect(
        EngineSource::<'a, NoProvider>::Borrowed(engine),
        SourceOwner::new(pcm),
        session,
        limits,
        options,
        sink,
        None,
    )
}

/// Like [`stream_long_pcm_dictation`], with a synchronous, nonblocking preview
/// observer. Its unchanged `SegmentCompleted` event follows owned delivery of
/// that segment. Clear previews on that event, failure or cancellation.
pub fn stream_long_pcm_dictation_with_observer<'a>(
    engine: &'a Engine,
    pcm: impl AudioSource,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    sink: SegmentSink<'a>,
    observer: Observer<'a>,
) -> impl Future<Output = Result<(), EngineError>> + Send + 'a {
    collect(
        EngineSource::<'a, NoProvider>::Borrowed(engine),
        SourceOwner::new(pcm),
        session,
        limits,
        options,
        sink,
        Some(observer),
    )
}

/// Like [`stream_long_pcm_dictation`], using an [`EngineProvider`] so dead idle
/// connections can be detected via [`Engine::ensure_ready`] or pre-admission
/// connection loss and replaced transparently without closing or losing the
/// upstream capture source. Never retries or replays after RPC admission.
pub fn stream_long_pcm_dictation_with_provider<'a, P: EngineProvider + 'a>(
    provider: P,
    pcm: impl AudioSource,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    sink: SegmentSink<'a>,
) -> impl Future<Output = Result<(), EngineError>> + Send + 'a {
    collect(
        EngineSource::Provider(provider),
        SourceOwner::new(pcm),
        session,
        limits,
        options,
        sink,
        None,
    )
}

/// Like [`stream_long_pcm_dictation_with_provider`], with a synchronous,
/// nonblocking preview observer.
pub fn stream_long_pcm_dictation_with_provider_and_observer<'a, P: EngineProvider + 'a>(
    provider: P,
    pcm: impl AudioSource,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    sink: SegmentSink<'a>,
    observer: Observer<'a>,
) -> impl Future<Output = Result<(), EngineError>> + Send + 'a {
    collect(
        EngineSource::Provider(provider),
        SourceOwner::new(pcm),
        session,
        limits,
        options,
        sink,
        Some(observer),
    )
}

#[derive(Clone, Copy)]
struct Policy {
    max_samples: usize,
    search_start: usize,
    budget: Duration,
    pause_search: Duration,
}
impl Policy {
    fn new(options: LongDictationOptions) -> Result<Self, EngineError> {
        let budget = options.segment_budget;
        let pause_search = options.pause_search;
        if budget > MAX_LONG_SEGMENT_BUDGET || pause_search >= budget {
            return Err(EngineError::InvalidConfig);
        }
        // Both durations are bounded above by 280 s before multiplication.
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

// Retains at most one source chunk and an orphan low byte across rollovers.
struct PcmRead<S: AudioSource> {
    source: SourceOwner<S>,
    pending: Bytes,
    low_byte: Option<u8>,
}
impl<S: AudioSource> PcmRead<S> {
    fn available(&self) -> usize {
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
            let Some(source) = self.source.source.as_mut() else {
                return Ok(false);
            };
            tokio::task::consume_budget().await;
            match source.next().await.map_err(EngineError::Audio)? {
                None if self.low_byte.is_some() => {
                    return Err(EngineError::Audio(SourceError::new(
                        AudioError::TruncatedPcm,
                    )));
                }
                None => return Ok(false),
                Some(chunk) if chunk.len() > MAX_INPUT_BYTES => {
                    return Err(EngineError::Audio(SourceError::new(AudioError::InputLimit)));
                }
                Some(chunk) => self.pending = chunk,
            }
        }
        Ok(true)
    }

    fn take(&mut self, samples: usize) -> Bytes {
        if let Some(low) = self.low_byte.take() {
            debug_assert_eq!(samples, 1);
            Bytes::copy_from_slice(&[low, self.pending.split_to(1)[0]])
        } else {
            self.pending.split_to(samples * 2)
        }
    }

    async fn close(&mut self) -> Result<(), EngineError> {
        self.source.close().await.map_err(EngineError::AudioCleanup)
    }
}

struct NoProvider;
impl EngineProvider for NoProvider {
    fn engine(&mut self) -> SourceFuture<'_, Result<Arc<Engine>, EngineError>> {
        unreachable!("NoProvider is never queried")
    }
}

enum EngineSource<'a, P> {
    Borrowed(&'a Engine),
    Provider(P),
}

enum EngineHandle<'a> {
    Borrowed(&'a Engine),
    Owned(Arc<Engine>),
}
impl std::ops::Deref for EngineHandle<'_> {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        match self {
            Self::Borrowed(engine) => engine,
            Self::Owned(engine) => engine,
        }
    }
}

/// Partition-invariant rolling noise-floor estimator over 20 ms PCM16 frames.
/// Preserves the legacy `QUIET_RMS = 256` floor on clean/quiet inputs and
/// steady continuous tones, while raising the pause threshold up to
/// `max(256, noise_floor * 1.6)` (clamped to `[256, 1800]` and strictly below
/// half the observed speech level) when real ambient noise + speech contrast is
/// present.
struct NoiseTracker {
    frame_samples: usize,
    frame_sum_squares: u64,
    frames: Vec<u16>,
    cursor: usize,
}
impl NoiseTracker {
    fn new() -> Self {
        Self {
            frame_samples: 0,
            frame_sum_squares: 0,
            frames: Vec::new(),
            cursor: 0,
        }
    }

    fn observe(&mut self, pcm_le: &[u8]) {
        for &bytes in pcm_le.as_chunks::<2>().0 {
            let sample = i64::from(i16::from_le_bytes(bytes));
            self.frame_sum_squares += (sample * sample) as u64;
            self.frame_samples += 1;
            if self.frame_samples == FRAME_SAMPLES {
                let rms = (self.frame_sum_squares / FRAME_SAMPLES as u64).isqrt() as u16;
                if self.frames.len() < NOISE_WINDOW_FRAMES {
                    self.frames.push(rms);
                } else {
                    self.frames[self.cursor] = rms;
                    self.cursor = (self.cursor + 1) % NOISE_WINDOW_FRAMES;
                }
                self.frame_samples = 0;
                self.frame_sum_squares = 0;
            }
        }
    }

    fn quiet_threshold(&self) -> u64 {
        let count = self.frames.len();
        if count < MIN_ADAPTIVE_FRAMES {
            return QUIET_RMS;
        }
        let mut scratch = self.frames.clone();
        let p90_idx = (count * 9) / 10;
        let p10_idx = count / 10;
        let (_, p90, _) = scratch.select_nth_unstable(p90_idx);
        let speech = u64::from(*p90);
        let (_, p10, _) = scratch[..p90_idx].select_nth_unstable(p10_idx);
        let floor = u64::from(*p10);
        if floor <= QUIET_RMS || floor > MAX_ADAPTIVE_QUIET_RMS {
            return QUIET_RMS;
        }
        // Require clear speech-to-noise contrast so steady continuous audio
        // (no quiet gaps at all) never triggers a false pause cut.
        if speech < floor * 5 / 2 {
            return QUIET_RMS;
        }
        let adaptive = (floor * 16 / 10)
            .min(MAX_ADAPTIVE_QUIET_RMS)
            .min(speech / 2);
        adaptive.max(QUIET_RMS)
    }
}

async fn collect_accumulated<S: AudioSource>(
    engine: &Engine,
    source: SourceOwner<S>,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    observer: Option<Observer<'_>>,
) -> Result<LongDictationResult, LongDictationError> {
    let mut completed = LongDictationResult::default();
    let outcome = collect(
        EngineSource::<'_, NoProvider>::Borrowed(engine),
        source,
        session,
        limits,
        options,
        |segment| completed.segments.push(segment.result),
        observer,
    )
    .await;
    match outcome {
        Ok(()) => Ok(completed),
        Err(cause) => Err(LongDictationError { completed, cause }),
    }
}

async fn collect<S: AudioSource, P: EngineProvider>(
    mut engine_source: EngineSource<'_, P>,
    source: SourceOwner<S>,
    session: SessionOptions,
    limits: CollectorLimits,
    options: LongDictationOptions,
    mut sink: impl FnMut(CompletedDictationSegment) + Send,
    mut observer: Option<Observer<'_>>,
) -> Result<(), EngineError> {
    let mut pcm = PcmRead {
        source,
        pending: Bytes::new(),
        low_byte: None,
    };
    let outcome = async {
        let policy = Policy::new(options)?;
        if !matches!(session.context, ContextInput::None) {
            return Err(EngineError::InvalidConfig);
        }
        let mut sample_start = 0u64;
        let mut segment_index = 0usize;
        let overflow = || EngineError::Audio(SourceError::new(AudioError::CounterOverflow));
        while pcm.fill().await? {
            let next_index = segment_index.checked_add(1).ok_or_else(overflow)?;
            // Queue one complete sample before starting the wall clock so even
            // very small budgets cannot create an empty rollover loop. Copy the
            // two bytes instead of retaining a `Bytes` slice so we never pin
            // the caller's backing allocation across segment finalization.
            let first_sample: [u8; 2] = pcm
                .take(1)
                .as_ref()
                .try_into()
                .expect("one complete 16-bit sample");
            let mut current_engine = match &mut engine_source {
                EngineSource::Borrowed(engine) => EngineHandle::Borrowed(engine),
                EngineSource::Provider(provider) => {
                    let mut engine = provider.engine().await?;
                    if let Err(error) = engine.ensure_ready().await
                        && error.is_pre_admission_connection_loss()
                        && let Some(fresh) = provider.reconnect(&engine).await?
                    {
                        engine = fresh;
                    }
                    EngineHandle::Owned(engine)
                }
            };
            let mut retried = false;
            let (result, samples) = loop {
                let (mut writer, input) = pcm_channel();
                writer
                    .reserve()
                    .await
                    .map_err(|_| EngineError::Supervisor)?
                    .send(Bytes::copy_from_slice(&first_sample))
                    .map_err(|_| EngineError::Supervisor)?;
                let audio = Box::new(Pcm16Opus::new(input, EncoderConfig::default()));
                let cutoff = Instant::now() + policy.budget;
                let mut noise = NoiseTracker::new();
                noise.observe(&first_sample);
                let attempt = if let Some(observer) = observer.as_deref_mut() {
                    let mut observe = |observation: DictationObservation<'_>| {
                        observer(LongDictationObservation::Response {
                            segment_index,
                            observation,
                        });
                    };
                    let completion = collect_dictation_with_observer(
                        &current_engine,
                        audio,
                        session.clone(),
                        limits,
                        &mut observe,
                    );
                    drive_segment(&mut pcm, policy, cutoff, writer, noise, completion).await
                } else {
                    let completion =
                        collect_dictation(&current_engine, audio, session.clone(), limits);
                    drive_segment(&mut pcm, policy, cutoff, writer, noise, completion).await
                };
                match attempt {
                    Ok(done) => break done,
                    Err((error, samples_taken)) => {
                        if !retried
                            && samples_taken == 1
                            && error.is_pre_admission_connection_loss()
                            && let EngineSource::Provider(provider) = &mut engine_source
                            && let EngineHandle::Owned(dead) = &current_engine
                            && let Some(fresh) = provider.reconnect(dead).await?
                        {
                            current_engine = EngineHandle::Owned(fresh);
                            retried = true;
                            continue;
                        }
                        return Err(error);
                    }
                }
            };
            let sample_end = sample_start
                .checked_add(samples as u64)
                .ok_or_else(overflow)?;
            sink(CompletedDictationSegment {
                segment_index,
                sample_range: sample_start..sample_end,
                result,
            });
            if let Some(observer) = observer.as_deref_mut() {
                observer(LongDictationObservation::SegmentCompleted {
                    segment_index,
                    sample_range: sample_start..sample_end,
                });
            }
            sample_start = sample_end;
            segment_index = next_index;
        }
        Ok(())
    }
    .await;
    let cleanup = pcm.close().await;
    outcome.and(cleanup)
}

async fn drive_segment<S: AudioSource>(
    pcm: &mut PcmRead<S>,
    policy: Policy,
    cutoff: Instant,
    writer: PcmSender,
    noise: NoiseTracker,
    completion: impl Future<Output = Result<DictationResult, EngineError>>,
) -> Result<(DictationResult, usize), (EngineError, usize)> {
    let mut samples = 1; // First sample was queued before opening the segment.
    tokio::pin!(completion);
    let result = tokio::select! {
        biased;
        result = &mut completion => result,
        fed = feed_segment(pcm, policy, cutoff, writer, noise, &mut samples) => {
            // Await collector/engine cleanup even on a source failure; a failed
            // producer drops its writer without finish rather than faking EOF.
            fed.and(completion.await)
        }
    };
    match result {
        Ok(result) => Ok((result, samples)),
        Err(error) => Err((error, samples)),
    }
}

enum FeedEnd {
    Cut,
    Eof,
    Closed,
}

async fn feed_segment<S: AudioSource>(
    pcm: &mut PcmRead<S>,
    policy: Policy,
    cutoff: Instant,
    mut writer: PcmSender,
    mut noise: NoiseTracker,
    samples: &mut usize,
) -> Result<(), EngineError> {
    let end = tokio::select! {
        biased;
        _ = sleep_until(cutoff) => FeedEnd::Cut,
        result = pump(pcm, policy, cutoff, &mut writer, &mut noise, samples) => result?,
    };
    match end {
        FeedEnd::Eof => pcm.close().await?,
        FeedEnd::Closed => return Ok(()), // Only the collector reports engine failure.
        FeedEnd::Cut => (),
    }
    let _ = writer.finish(); // Closure racing finish also belongs to the collector.
    Ok(())
}

async fn pump<S: AudioSource>(
    pcm: &mut PcmRead<S>,
    policy: Policy,
    cutoff: Instant,
    writer: &mut PcmSender,
    noise: &mut NoiseTracker,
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
            // Don't skip over the beginning of the sample-based search window.
            policy.search_start - *samples
        };
        let n = pcm
            .available()
            .min(PAUSE_SAMPLES)
            .min(policy.max_samples - *samples)
            .min(boundary);
        let chunk = pcm.take(n);
        noise.observe(&chunk);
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
            let threshold = noise.quiet_threshold();
            if sum_squares <= threshold * threshold * PAUSE_SAMPLES as u64 {
                return Ok(FeedEnd::Cut);
            }
            block_len = 0;
            sum_squares = 0;
        }
    }
    Ok(FeedEnd::Cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct VecSource(VecDeque<Bytes>);
    impl AudioSource for VecSource {
        fn next(&mut self) -> SourceFuture<'_, Result<Option<Bytes>, SourceError>> {
            Box::pin(async { Ok(self.0.pop_front()) })
        }
        fn close(&mut self) -> SourceFuture<'_, Result<(), SourceError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn constant_rms_pcm(samples: usize, rms_amp: i16) -> Vec<u8> {
        // Alternating +/- rms_amp has exact RMS == |rms_amp|.
        (0..samples)
            .flat_map(|i| {
                let sample = if i % 2 == 0 { rms_amp } else { -rms_amp };
                sample.to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn noise_tracker_adapts_to_elevated_ambient_floor_and_rejects_steady_tones() {
        // 1. Quiet studio floor stays at legacy QUIET_RMS (256).
        let mut quiet = NoiseTracker::new();
        quiet.observe(&constant_rms_pcm(FRAME_SAMPLES * 20, 80));
        quiet.observe(&constant_rms_pcm(FRAME_SAMPLES * 40, 4000));
        assert_eq!(quiet.quiet_threshold(), QUIET_RMS);

        // 2. Elevated ambient noise (650) + speech (4500) adapts to ~650 * 1.6 = 1040.
        let mut noisy = NoiseTracker::new();
        noisy.observe(&constant_rms_pcm(FRAME_SAMPLES * 10, 650));
        noisy.observe(&constant_rms_pcm(FRAME_SAMPLES * 40, 4500));
        assert_eq!(noisy.quiet_threshold(), 1040);

        // 3. Very noisy headset (1500) + loud speech (5000) clamps at MAX_ADAPTIVE_QUIET_RMS (1800).
        let mut very_noisy = NoiseTracker::new();
        very_noisy.observe(&constant_rms_pcm(FRAME_SAMPLES * 10, 1500));
        very_noisy.observe(&constant_rms_pcm(FRAME_SAMPLES * 40, 5000));
        assert_eq!(very_noisy.quiet_threshold(), MAX_ADAPTIVE_QUIET_RMS);

        // 4. Steady continuous tone (848 RMS, no contrast) stays at QUIET_RMS (256).
        let mut steady = NoiseTracker::new();
        steady.observe(&constant_rms_pcm(FRAME_SAMPLES * 60, 848));
        assert_eq!(steady.quiet_threshold(), QUIET_RMS);

        // 5. Continuous loud speech without quiet frames (3000..6000) stays at QUIET_RMS (256).
        let mut speech_only = NoiseTracker::new();
        speech_only.observe(&constant_rms_pcm(FRAME_SAMPLES * 30, 3000));
        speech_only.observe(&constant_rms_pcm(FRAME_SAMPLES * 30, 6000));
        assert_eq!(speech_only.quiet_threshold(), QUIET_RMS);
    }

    #[test]
    fn noise_tracker_is_partition_invariant() {
        let mut signal = Vec::new();
        signal.extend(constant_rms_pcm(FRAME_SAMPLES * 10, 700));
        signal.extend(constant_rms_pcm(FRAME_SAMPLES * 40, 4200));

        let mut whole = NoiseTracker::new();
        whole.observe(&signal);

        let mut fragmented = NoiseTracker::new();
        let mut offset = 0;
        let sizes = [2, 14, 100, 642, 38, 1280];
        let mut idx = 0;
        while offset < signal.len() {
            let take = sizes[idx % sizes.len()].min(signal.len() - offset);
            fragmented.observe(&signal[offset..offset + take]);
            offset += take;
            idx += 1;
        }
        assert_eq!(whole.frames, fragmented.frames);
        assert_eq!(whole.quiet_threshold(), fragmented.quiet_threshold());
    }

    #[tokio::test]
    async fn pump_cuts_at_elevated_noise_pause_and_preserves_steady_tone_cap() {
        // Budget = 2000 ms (32,000 samples), pause_search = 500 ms (search_start = 24,000).
        let policy = Policy::new(LongDictationOptions {
            segment_budget: Duration::from_secs(2),
            pause_search: Duration::from_millis(500),
        })
        .unwrap();

        // Case 1: Elevated ambient floor (650 RMS) + speech (4500 RMS), then in the
        // search window: 100 ms speech (24,000..25,600), 100 ms ambient pause at
        // 700 RMS (25,600..27,200), followed by more speech (27,200..32,000).
        // Fixed QUIET_RMS=256 would miss this pause and hard-cut at 32,000; adaptive
        // threshold (~1040) must cut cleanly at 27,200.
        let mut noisy = Vec::new();
        noisy.extend(constant_rms_pcm(4_800, 650)); // 300 ms ambient floor
        noisy.extend(constant_rms_pcm(19_200, 4500)); // 1200 ms speech -> reaches 24,000
        noisy.extend(constant_rms_pcm(1_600, 4500)); // 100 ms speech inside search -> 25,600
        noisy.extend(constant_rms_pcm(1_600, 700)); // 100 ms elevated-floor pause -> 27,200
        noisy.extend(constant_rms_pcm(4_800, 4500)); // remaining 300 ms -> 32,000
        assert_eq!(noisy.len(), 32_000 * 2);

        let mut pcm = PcmRead {
            source: SourceOwner::new(VecSource(VecDeque::from([Bytes::from(noisy)]))),
            pending: Bytes::new(),
            low_byte: None,
        };
        assert!(pcm.fill().await.unwrap());
        let first = pcm.take(1);
        let mut noise = NoiseTracker::new();
        noise.observe(&first);
        let (mut writer, mut rx) = pcm_channel();
        let drain = tokio::spawn(async move { while let Ok(Some(_)) = rx.next().await {} });
        let mut samples = 1;
        let cutoff = Instant::now() + Duration::from_secs(10);
        let end = pump(
            &mut pcm,
            policy,
            cutoff,
            &mut writer,
            &mut noise,
            &mut samples,
        )
        .await
        .unwrap();
        assert!(matches!(end, FeedEnd::Cut));
        assert_eq!(samples, 27_200, "must cut cleanly at elevated-noise pause");
        drop(writer);
        drain.await.unwrap();

        // Case 2: Steady continuous 848 RMS tone (no speech/noise contrast) must NOT
        // cut early and must run all the way to the 32,000 sample cap.
        let steady = constant_rms_pcm(32_000, 848);
        let mut pcm = PcmRead {
            source: SourceOwner::new(VecSource(VecDeque::from([Bytes::from(steady)]))),
            pending: Bytes::new(),
            low_byte: None,
        };
        assert!(pcm.fill().await.unwrap());
        let first = pcm.take(1);
        let mut noise = NoiseTracker::new();
        noise.observe(&first);
        let (mut writer, mut rx) = pcm_channel();
        let drain = tokio::spawn(async move { while let Ok(Some(_)) = rx.next().await {} });
        let mut samples = 1;
        let cutoff = Instant::now() + Duration::from_secs(10);
        let end = pump(
            &mut pcm,
            policy,
            cutoff,
            &mut writer,
            &mut noise,
            &mut samples,
        )
        .await
        .unwrap();
        assert!(matches!(end, FeedEnd::Cut));
        assert_eq!(samples, 32_000, "steady tone must not false-trigger pause");
        drop(writer);
        drain.await.unwrap();
    }

    #[test]
    fn interactive_profile_with_finalize_timeout_recalculates_deadline_and_preserves_session() {
        let mut profile = InteractivePcmProfile::default();
        assert_eq!(
            profile.session.finalize_timeout,
            Some(Duration::from_secs(5))
        );
        assert_eq!(profile.session.timeout, Duration::from_secs(135));
        profile.session.config.language = "fr-FR".into();
        profile.session.context_timeout = Duration::from_secs(3);

        let updated = profile
            .with_finalize_timeout(RECOMMENDED_LONG_FINALIZE_TIMEOUT)
            .unwrap();
        assert_eq!(
            updated.session.finalize_timeout,
            Some(RECOMMENDED_LONG_FINALIZE_TIMEOUT)
        );
        assert_eq!(updated.session.timeout, Duration::from_secs(138));
        assert_eq!(updated.session.config.language, "fr-FR");
        assert_eq!(updated.session.context_timeout, Duration::from_secs(3));
        assert!(matches!(
            updated.with_finalize_timeout(Duration::ZERO),
            Err(EngineError::InvalidConfig)
        ));
    }

    #[tokio::test]
    async fn provider_helper_does_not_request_engine_for_empty_input() {
        struct CountingProvider(std::sync::Arc<std::sync::atomic::AtomicUsize>);
        impl EngineProvider for CountingProvider {
            fn engine(&mut self) -> SourceFuture<'_, Result<Arc<Engine>, EngineError>> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Err(EngineError::Closed) })
            }
        }
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut delivered = 0usize;
        let mut sink = |_seg: CompletedDictationSegment| delivered += 1;
        let result = stream_long_pcm_dictation_with_provider(
            CountingProvider(Arc::clone(&calls)),
            VecSource(VecDeque::new()),
            SessionOptions::default(),
            CollectorLimits::default(),
            LongDictationOptions::default(),
            &mut sink,
        )
        .await;
        result.unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(delivered, 0);
    }
}
