use super::{
    RamblerAccess,
    loudness::{Meter, Metered},
    padding::Padded,
};
use crate::{
    ipc::{DraftPart, InterruptReason, PartStatus, UnavailableReason},
    model::{Language, RenderProfile},
    ports::PcmRate,
    text::LexiconEntry,
};
use rambler_audio::{
    CaptureError, CaptureInput, CompletedDictationSegment, EngineProvider, InteractivePcmProfile,
    Pcm48kTo16k, RECOMMENDED_LONG_FINALIZE_TIMEOUT, stream_long_pcm_dictation_with_provider,
};
use rambler_engine::{
    CollectorLimits, ContextInput, DictationOutcome, Engine, EngineError, NoResultReason,
    RenderPolicy, SourceFuture,
};
use rambler_transport::{TransportConfig, TransportError};
use std::{
    collections::HashSet,
    fmt,
    ops::Range,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, timeout},
};
use tonic::Code;

#[cfg(test)]
#[allow(clippy::duplicate_mod)]
#[path = "../../../../crates/rambler-engine/tests/common/mod.rs"]
mod fixture;

pub(crate) const MAX_DRAFT_BYTES: usize = 256 * 1024;
/// Conservative bounds well inside `rambler_protocol` limits (1024 terms / 1 MiB).
const MAX_BIAS_TERMS: usize = 256;
const MAX_BIAS_UTF8_BYTES: usize = 16 * 1024;
const MAX_PREFERENCE_UTF8_BYTES: usize = 2048;

/// After a network or VPN change, an idle connection can stay dead for up to
/// 38 s (keep-alive period and timeout) without anything telling us. Past this
/// age, check it before a take depends on it. The microphone keeps recording
/// into its 12 s buffer meanwhile, which covers both delays below.
const CONFIRMED_FOR: Duration = Duration::from_secs(10);
const CHECK_TIMEOUT: Duration = Duration::from_secs(1);
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(4);

/// Optional per-take hints sent in `ProtocolConfig` (`InputBoxInfo` extension 1203).
/// Redacted in `Debug` so user lexicon terms and instructions are never logged.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct RamblerHints {
    pub bias_terms: Vec<String>,
    pub preferences: Vec<String>,
}

impl fmt::Debug for RamblerHints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RamblerHints")
            .field("bias_terms_len", &self.bias_terms.len())
            .field("preferences_len", &self.preferences.len())
            .finish()
    }
}

/// Extract deduplicated, bounded `written` terms from the personal lexicon to
/// send as Rambler `bias_terms` (improves proper-noun & jargon recognition).
pub(crate) fn collect_bias_terms(lexicon: &[LexiconEntry], profile: RenderProfile) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    let mut bytes = 0usize;
    for entry in lexicon {
        if !entry.enabled {
            continue;
        }
        if profile == RenderProfile::Faithful && !entry.apply_in_faithful {
            continue;
        }
        let term = entry.written.trim();
        if term.is_empty() {
            continue;
        }
        if !seen.insert(term.to_lowercase()) {
            continue;
        }
        if terms.len() >= MAX_BIAS_TERMS {
            break;
        }
        // One oversized entry must not hide the ones after it.
        if bytes.saturating_add(term.len()) > MAX_BIAS_UTF8_BYTES {
            continue;
        }
        bytes += term.len();
        terms.push(term.to_owned());
    }
    terms
}

/// Normalize optional Rambler formatting instructions into `ProtocolConfig::preferences`.
pub(crate) fn rambler_preferences(instructions: &str) -> Vec<String> {
    let trimmed = instructions.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let bounded = if trimmed.len() <= MAX_PREFERENCE_UTF8_BYTES {
        trimmed
    } else {
        let mut end = MAX_PREFERENCE_UTF8_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        &trimmed[..end]
    };
    if bounded.is_empty() {
        Vec::new()
    } else {
        vec![bounded.to_owned()]
    }
}

pub(crate) struct Segment {
    pub index: usize,
    pub range: Range<u64>,
    pub part: DraftPart,
    /// The answer came without its text field: unlike an empty text, it does not
    /// say that there was nothing to hear.
    pub text_missing: bool,
    /// How loud it is, see [`Meter::level`].
    pub level: u16,
}

impl Segment {
    fn project(segment: CompletedDictationSegment, meter: &Meter) -> Self {
        let level = meter.level(&segment.sample_range);
        Self {
            level,
            ..Self::from_outcome(
                segment.segment_index,
                segment.sample_range,
                segment.result.interpret(RenderPolicy::AsrOnly),
            )
        }
    }

    fn from_outcome(index: usize, range: Range<u64>, outcome: DictationOutcome) -> Self {
        let text_missing = matches!(
            outcome,
            DictationOutcome::NoResult(reason)
                if !matches!(reason, NoResultReason::EmptyText | NoResultReason::NoFinals)
        );
        let (status, text) = match outcome {
            DictationOutcome::UsableText(text) => (PartStatus::Admitted, Some(text.text)),
            DictationOutcome::NoResult(_) => (PartStatus::NoText, None),
            DictationOutcome::SafetyBlocked | DictationOutcome::UnrecognizedSafety => {
                (PartStatus::Blocked, None)
            }
            // Review, deletion, and any future effect stay out of the text.
            _ => (PartStatus::NeedsReview, None),
        };
        Self {
            index,
            range,
            part: DraftPart { status, text },
            text_missing,
            level: 0,
        }
    }
}

struct ReconnectingProvider {
    current: Arc<Engine>,
    config: TransportConfig,
    /// Last time the service answered on this connection.
    confirmed: Option<Instant>,
    /// The connection was checked, or a segment has gone through since.
    checked: bool,
    reconnected: bool,
    refreshed: Arc<Mutex<Option<Arc<Engine>>>>,
}

impl ReconnectingProvider {
    fn adopt(&mut self, fresh: Arc<Engine>) -> Arc<Engine> {
        *self.refreshed.lock().unwrap_or_else(|e| e.into_inner()) = Some(fresh.clone());
        std::mem::replace(&mut self.current, fresh)
    }
}

impl EngineProvider for ReconnectingProvider {
    fn engine(&mut self) -> SourceFuture<'_, Result<Arc<Engine>, EngineError>> {
        Box::pin(async move {
            let checked = std::mem::replace(&mut self.checked, true);
            if checked
                || self
                    .confirmed
                    .is_some_and(|at| at.elapsed() < CONFIRMED_FOR)
                || self.current.ping(CHECK_TIMEOUT).await.is_ok()
            {
                return Ok(self.current.clone());
            }
            let fresh = timeout(
                RECONNECT_TIMEOUT,
                Engine::connect_ready(self.config.clone()),
            )
            .await
            .map_err(|_| EngineError::from(TransportError::Timeout))??;
            let dead = self.adopt(Arc::new(fresh));
            // Nobody waits for a dead connection to acknowledge its closing.
            tokio::spawn(async move {
                let _ = dead.close().await;
            });
            Ok(self.current.clone())
        })
    }

    fn reconnect(
        &mut self,
        dead: &Arc<Engine>,
    ) -> SourceFuture<'_, Result<Option<Arc<Engine>>, EngineError>> {
        let dead = dead.clone();
        Box::pin(async move {
            if self.reconnected {
                return Ok(None);
            }
            self.reconnected = true;
            let _ = dead.close().await;
            let fresh = Arc::new(Engine::connect_ready(self.config.clone()).await?);
            self.adopt(fresh.clone());
            Ok(Some(fresh))
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn collect(
    engine: Arc<Engine>,
    config: TransportConfig,
    confirmed: Option<Instant>,
    refreshed: Arc<Mutex<Option<Arc<Engine>>>>,
    access: RamblerAccess,
    language: Language,
    hints: RamblerHints,
    rate: PcmRate,
    input: CaptureInput,
    segments: mpsc::Sender<Segment>,
    #[cfg(test)] segment_budget: Option<std::time::Duration>,
) -> Result<(), InterruptReason> {
    let mut profile = InteractivePcmProfile::default()
        .with_finalize_timeout(RECOMMENDED_LONG_FINALIZE_TIMEOUT)
        .expect("valid long finalize timeout");
    #[cfg(test)]
    if let Some(segment_budget) = segment_budget {
        profile.segmentation.segment_budget = segment_budget;
        profile.segmentation.pause_search = std::time::Duration::ZERO;
    }
    profile.session.config.language = language.code().into();
    profile.session.config.secondary_languages = language.secondary_codes();
    profile.session.config.bias_terms = hints.bias_terms;
    profile.session.config.preferences = hints.preferences;
    profile.session.credentials = Some(Arc::new(access.metadata().clone()));
    profile.session.context = ContextInput::None;
    let provider = ReconnectingProvider {
        current: engine,
        config,
        confirmed,
        checked: false,
        reconnected: false,
        refreshed,
    };
    collect_profile(provider, profile, rate, input, segments).await
}

async fn collect_profile(
    provider: ReconnectingProvider,
    profile: InteractivePcmProfile,
    rate: PcmRate,
    input: CaptureInput,
    segments: mpsc::Sender<Segment>,
) -> Result<(), InterruptReason> {
    let unavailable = Notify::new();
    let meter = Arc::new(Meter::default());
    let mut sink = |segment| {
        let segment = Segment::project(segment, &meter);
        if segment
            .part
            .text
            .as_ref()
            .is_some_and(|text| text.len() > MAX_DRAFT_BYTES)
            || segments.try_send(segment).is_err()
        {
            unavailable.notify_one();
        }
    };
    let input = Metered::new(Padded::new(input, rate), rate, meter.clone());
    let run = async {
        let limits = CollectorLimits::default();
        match rate {
            PcmRate::Hz16000 => {
                stream_long_pcm_dictation_with_provider(
                    provider,
                    input,
                    profile.session,
                    limits,
                    profile.segmentation,
                    &mut sink,
                )
                .await
            }
            PcmRate::Hz48000 => {
                stream_long_pcm_dictation_with_provider(
                    provider,
                    Pcm48kTo16k::new(input),
                    profile.session,
                    limits,
                    profile.segmentation,
                    &mut sink,
                )
                .await
            }
        }
    };
    let result = tokio::select! {
        biased;
        _ = unavailable.notified() => return Err(InterruptReason::Service),
        result = run => result,
    };
    // The SDK may have reached EOF in the same poll as a rejected delivery.
    tokio::select! {
        biased;
        _ = unavailable.notified() => Err(InterruptReason::Service),
        result = std::future::ready(result) => result.map_err(|error| interruption(&error)),
    }
}

fn capture_error_reason(error: &CaptureError) -> Option<InterruptReason> {
    match error {
        CaptureError::Overflow => Some(InterruptReason::CaptureOverflow),
        // Do not misclassify a local capture abort (mic disconnect/stall) as a
        // remote service failure, which would tear down a healthy Engine.
        CaptureError::Aborted => Some(InterruptReason::MicrophoneStalled),
        _ => None,
    }
}

fn transport_reason(error: &TransportError) -> InterruptReason {
    use InterruptReason as R;
    use TransportError as T;
    match error {
        T::Grpc(Code::Unauthenticated | Code::PermissionDenied) => R::AccessRefused,
        T::Grpc(Code::ResourceExhausted) => R::Throttled,
        T::Timeout | T::Grpc(Code::DeadlineExceeded) => R::Timeout,
        T::Connect
        | T::Resolve
        | T::TrustUnavailable
        | T::CertificateRejected
        | T::Closed
        | T::Grpc(Code::Unavailable) => R::Network,
        T::PrimaryAndCleanup(failure) => transport_reason(failure.primary()),
        T::Source(source) => source
            .original()
            .downcast_ref::<CaptureError>()
            .and_then(capture_error_reason)
            .unwrap_or(R::Service),
        _ => R::Service,
    }
}

fn interruption(error: &EngineError) -> InterruptReason {
    match error {
        EngineError::Transport(error) => transport_reason(error),
        EngineError::FinalizeTimeout | EngineError::ContextTimeout => InterruptReason::Timeout,
        EngineError::Closed => InterruptReason::Network,
        EngineError::Audio(source) => source
            .original()
            .downcast_ref::<CaptureError>()
            .and_then(capture_error_reason)
            .unwrap_or(InterruptReason::Service),
        _ => InterruptReason::Service,
    }
}

pub(crate) fn connection_failure(error: &EngineError) -> UnavailableReason {
    match interruption(error) {
        InterruptReason::AccessRefused => UnavailableReason::AccessRefused,
        InterruptReason::Network | InterruptReason::Timeout => UnavailableReason::Network,
        InterruptReason::Throttled => UnavailableReason::Throttled,
        _ => UnavailableReason::Service,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, written: &str, enabled: bool, apply_in_faithful: bool) -> LexiconEntry {
        LexiconEntry {
            id: id.into(),
            heard: format!("heard-{id}"),
            written: written.into(),
            enabled,
            apply_in_faithful,
        }
    }

    #[test]
    fn bias_terms_filter_enabled_faithful_and_deduplicate_caselessly() {
        let lexicon = vec![
            entry("1", "  Sambler  ", true, true),
            entry("2", "sambler", true, true),
            entry("3", "Tauri", true, false),
            entry("4", "Disabled", false, true),
            entry("5", "   ", true, true),
            entry("6", "Wispr Flow", true, true),
        ];
        assert_eq!(
            collect_bias_terms(&lexicon, RenderProfile::Natural),
            vec!["Sambler", "Tauri", "Wispr Flow"]
        );
        assert_eq!(
            collect_bias_terms(&lexicon, RenderProfile::Faithful),
            vec!["Sambler", "Wispr Flow"]
        );
    }

    #[test]
    fn an_oversized_bias_term_does_not_hide_the_following_ones() {
        let lexicon = vec![
            entry("1", "Sambler", true, true),
            entry("2", &"x".repeat(MAX_BIAS_UTF8_BYTES), true, true),
            entry("3", "Tauri", true, true),
        ];
        assert_eq!(
            collect_bias_terms(&lexicon, RenderProfile::Natural),
            vec!["Sambler", "Tauri"]
        );
        let many: Vec<_> = (0..MAX_BIAS_TERMS + 10)
            .map(|i| entry(&i.to_string(), &format!("terme {i}"), true, true))
            .collect();
        assert_eq!(
            collect_bias_terms(&many, RenderProfile::Natural).len(),
            MAX_BIAS_TERMS
        );
    }

    /// Relays connections to `target`; those opened before a freeze stop
    /// carrying data without closing, like a connection lost to a VPN change.
    async fn freezable_proxy(
        target: std::net::SocketAddr,
    ) -> (
        std::net::SocketAddr,
        tokio::sync::watch::Sender<usize>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (freeze, frozen) = tokio::sync::watch::channel(0usize);
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let index = count.fetch_add(1, Ordering::SeqCst);
                let mut frozen = frozen.clone();
                tokio::spawn(async move {
                    let server = TcpStream::connect(target).await.unwrap();
                    client.set_nodelay(true).unwrap();
                    server.set_nodelay(true).unwrap();
                    let relay = |from: Arc<TcpStream>, to: Arc<TcpStream>| async move {
                        let mut buffer = vec![0; 16 * 1024];
                        loop {
                            from.readable().await.unwrap();
                            let read = match from.try_read(&mut buffer) {
                                Ok(0) => return,
                                Ok(read) => read,
                                Err(_) => continue,
                            };
                            let mut sent = 0;
                            while sent < read {
                                to.writable().await.unwrap();
                                sent += to.try_write(&buffer[sent..read]).unwrap_or(0);
                            }
                        }
                    };
                    let (client, server) = (Arc::new(client), Arc::new(server));
                    tokio::select! {
                        _ = relay(client.clone(), server.clone()) => (),
                        _ = relay(server.clone(), client.clone()) => (),
                        _ = async { drop(frozen.wait_for(|&before| index < before).await) } => {
                            // Keep both sockets open and silent.
                            std::future::pending::<()>().await;
                        }
                    }
                });
            }
        });
        (address, freeze, accepted)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unconfirmed_dead_connection_is_replaced_before_the_take() {
        use std::sync::atomic::Ordering;
        let peer = fixture::TestServer::new(|_| async {
            Err::<tonic::Response<fixture::Replies>, _>(tonic::Status::unimplemented(""))
        })
        .await;
        let (address, freeze, accepted) = freezable_proxy(peer.address).await;
        let config = TransportConfig::loopback(address).unwrap();
        let engine = Arc::new(Engine::connect_ready(config.clone()).await.unwrap());
        let refreshed = Arc::new(Mutex::new(None));
        let provider = |confirmed| ReconnectingProvider {
            current: engine.clone(),
            config: config.clone(),
            confirmed,
            checked: false,
            reconnected: false,
            refreshed: refreshed.clone(),
        };

        // A healthy idle connection is checked, then kept.
        let kept = provider(None).engine().await.unwrap();
        assert!(Arc::ptr_eq(&kept, &engine));
        assert!(refreshed.lock().unwrap().is_none());

        freeze.send_replace(1);
        // Confirmed a moment ago: no delay at the start of the take.
        let recent = provider(Some(Instant::now())).engine().await.unwrap();
        assert!(Arc::ptr_eq(&recent, &engine));
        assert_eq!(accepted.load(Ordering::SeqCst), 1);

        let started = Instant::now();
        let mut stale = provider(None);
        let fresh = stale.engine().await.unwrap();
        assert!(started.elapsed() < CHECK_TIMEOUT + RECONNECT_TIMEOUT);
        assert!(!Arc::ptr_eq(&fresh, &engine));
        assert!(fresh.ping(CHECK_TIMEOUT).await.is_ok());
        assert!(Arc::ptr_eq(
            refreshed.lock().unwrap().as_ref().unwrap(),
            &fresh
        ));
        // Later segments reuse it without another check.
        assert!(Arc::ptr_eq(&stale.engine().await.unwrap(), &fresh));
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
        let _ = fresh.close().await;
    }

    #[test]
    fn only_an_explicitly_empty_result_counts_as_silence() {
        let project = |reason| Segment::from_outcome(0, 0..1, DictationOutcome::NoResult(reason));
        for (reason, text_missing) in [
            (NoResultReason::EmptyText, false),
            (NoResultReason::NoFinals, false),
            (NoResultReason::MissingText, true),
        ] {
            let segment = project(reason);
            assert_eq!(segment.part.status, PartStatus::NoText);
            assert_eq!(segment.text_missing, text_missing, "{reason:?}");
        }
        let blocked = Segment::from_outcome(0, 0..1, DictationOutcome::SafetyBlocked);
        assert_eq!(blocked.part.status, PartStatus::Blocked);
        assert!(!blocked.text_missing);
    }

    #[test]
    fn preferences_and_debug_redaction_are_safe() {
        assert!(rambler_preferences("   ").is_empty());
        assert_eq!(
            rambler_preferences("  Utilise des listes à puces.  "),
            vec!["Utilise des listes à puces."]
        );
        let hints = RamblerHints {
            bias_terms: vec!["SecretProject".into()],
            preferences: vec!["SecretStyle".into()],
        };
        let dbg = format!("{hints:?}");
        assert!(!dbg.contains("SecretProject"));
        assert!(!dbg.contains("SecretStyle"));
    }
}
