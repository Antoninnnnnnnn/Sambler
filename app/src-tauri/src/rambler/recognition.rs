use super::RamblerAccess;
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
    CollectorLimits, ContextInput, DictationOutcome, Engine, EngineError, RenderPolicy,
    SourceFuture,
};
use rambler_transport::{TransportConfig, TransportError};
use std::{
    collections::HashSet,
    fmt,
    ops::Range,
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, mpsc};
use tonic::Code;

pub(crate) const MAX_DRAFT_BYTES: usize = 256 * 1024;
/// Conservative bounds well inside `rambler_protocol` limits (1024 terms / 1 MiB).
const MAX_BIAS_TERMS: usize = 256;
const MAX_BIAS_UTF8_BYTES: usize = 16 * 1024;
const MAX_PREFERENCE_UTF8_BYTES: usize = 2048;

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
        if terms.len() >= MAX_BIAS_TERMS || bytes.saturating_add(term.len()) > MAX_BIAS_UTF8_BYTES {
            break;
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
}

impl Segment {
    fn project(segment: CompletedDictationSegment) -> Self {
        let (status, text) = match segment.result.interpret(RenderPolicy::AsrOnly) {
            DictationOutcome::UsableText(text) => (PartStatus::Admitted, Some(text.text)),
            DictationOutcome::NoResult(_) => (PartStatus::NoText, None),
            DictationOutcome::SafetyBlocked | DictationOutcome::UnrecognizedSafety => {
                (PartStatus::Blocked, None)
            }
            // Review, deletion, and any future effect stay out of the text.
            _ => (PartStatus::NeedsReview, None),
        };
        Self {
            index: segment.segment_index,
            range: segment.sample_range,
            part: DraftPart { status, text },
        }
    }
}

struct ReconnectingProvider {
    current: Arc<Engine>,
    config: TransportConfig,
    reconnected: bool,
    refreshed: Arc<Mutex<Option<Arc<Engine>>>>,
}

impl EngineProvider for ReconnectingProvider {
    fn engine(&mut self) -> SourceFuture<'_, Result<Arc<Engine>, EngineError>> {
        let engine = self.current.clone();
        Box::pin(async move { Ok(engine) })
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
            *self.refreshed.lock().unwrap_or_else(|e| e.into_inner()) = Some(fresh.clone());
            self.current = fresh.clone();
            Ok(Some(fresh))
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn collect(
    engine: Arc<Engine>,
    config: TransportConfig,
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
    let mut sink = |segment| {
        let segment = Segment::project(segment);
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
