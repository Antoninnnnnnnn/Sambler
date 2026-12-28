//! Pure take transitions. Time and observations are supplied by the runtime.

use crate::{
    ipc::{
        Availability, DraftMeta, DraftPart, DraftView, InterruptReason, KeptReason, PartStatus,
        Phase, RefusalReason, TakeOutcome, UiState, UnavailableReason,
    },
    model::{
        DestinationKind, Gesture, KeyEdge, Language, MicChoice, RenderProfile, SystemEvent, TakeId,
    },
    ports::{InsertOutcome, MicError, TargetChange, TargetToken, TargetVerdict},
    rambler::{self, FRAME_WAIT_MS, MAX_DRAFT_BYTES, RamblerHints, Segment},
    settings::{AppIdentity, AppStyle, InsertionTarget, Settings, TextOptionsPatch},
    text::{self, TextRules},
};
use rambler_audio::join_segment_texts;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;

/// Longest opening of a microphone. Every backend bounds its own; this must
/// outlast the slowest one (macOS: 4 s to open, then 3 s for a Bluetooth
/// headset to deliver its first audio).
pub(super) const OPEN_MS: u64 = 8_000;
/// The same, when the system first asks the user about the microphone: they have
/// 30 s to answer, and the device still has to open.
pub(super) const OPEN_PERMISSION_MS: u64 = 35_000;
const SMART_TAP_MS: u64 = 300;
const MAX_LISTENING_MS: u64 = 300_000;
const MAX_RECENT: usize = 5;
const MAX_PARTS: usize = 64;

#[derive(Clone, Copy)]
pub(super) struct Now {
    pub mono: u64,
    pub unix: u64,
}

pub(super) enum Input {
    Hotkey(KeyEdge),
    ChordAborted,
    StartInternal,
    Finish(TakeId),
    Cancel(Option<TakeId>),
    Settings(Settings),
    PersonalRules(Arc<crate::ipc::PersonalRules>),
    Consent(bool),
    Access(bool),
    Retry,
    ConnectionLost,
    System(SystemEvent),
    Connected(u64, Result<(), UnavailableReason>),
    ProtectionCleared(TakeId, Option<String>),
    /// Where the shortcut was pressed, known even if the field was not qualified.
    #[cfg_attr(not(windows), allow(dead_code))]
    Home(TakeId, TargetToken),
    Target(TakeId, Result<TargetVerdict, RefusalReason>),
    TargetChanged(TakeId, TargetChange),
    /// The system is about to ask the user for the microphone permission.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    PermissionPending(TakeId),
    MicOpened(TakeId),
    SuppressedBeforeOpen(TakeId),
    MicOpenFailed(TakeId, MicError),
    MicFault(TakeId, InterruptReason),
    MicFree(TakeId),
    Tick {
        last_frame: Option<u64>,
    },
    Delivered(TakeId, Segment),
    Collection(TakeId, Result<(), InterruptReason>),
    Insertion(TakeId, Result<InsertionResult, KeptReason>, Fallback),
    /// A text left waiting reached its field, once the person came back.
    LateInsertion(TakeId, TakeOutcome),
    /// The waiting text will not be written anymore.
    WaitingOver,
    ClearDraft(Option<TakeId>),
    Shutdown,
}

pub(super) enum Effect {
    Reconfigure(Option<u64>),
    CheckConnection,
    Probe(TakeId),
    Open {
        take: TakeId,
        mic: MicChoice,
    },
    Collect {
        take: TakeId,
        language: Language,
        hints: RamblerHints,
    },
    Stop(TakeId),
    Retire(TakeId),
    Completed(Completion),
    Insert(TakeId, InsertionRequest),
}

#[derive(Clone)]
pub(super) struct Field {
    pub token: TargetToken,
    pub app: Option<AppIdentity>,
}

impl Field {
    pub(super) fn app_id(&self) -> Option<&str> {
        self.app.as_ref().map(|app| app.id.as_str())
    }
}

#[derive(Clone)]
pub(super) enum InsertionPlan {
    Original(Field),
    /// The field was not qualified at the trigger; its window is known.
    Home(TargetToken, KeptReason),
    CursorAtEnd(Option<Field>),
    /// Nowhere to write: only the clipboard is left.
    Clipboard(KeptReason),
}

/// What became of a text that could not be written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Fallback {
    /// It is on the clipboard.
    pub copied: bool,
    /// It will be written when the person comes back to its field.
    pub waiting: bool,
}

impl Fallback {
    fn outcome(self, reason: KeptReason) -> TakeOutcome {
        match self {
            Self {
                waiting: true,
                copied,
            } => TakeOutcome::WaitingForField { copied },
            Self { copied: true, .. } => TakeOutcome::CopiedToClipboard,
            _ => TakeOutcome::KeptInSambler { reason },
        }
    }
}

#[derive(Clone)]
pub(super) struct InsertionRequest {
    pub plan: InsertionPlan,
    pub initial: Rendered,
    pub joined: String,
    pub rendering: Arc<Rendering>,
}

pub(super) enum InsertionResult {
    Attempted {
        rendered: FinalText,
        outcome: InsertOutcome,
        app: Option<AppIdentity>,
    },
    Unrenderable(RenderError),
}

pub(super) struct Completion {
    pub id: TakeId,
    pub words: u64,
    pub listening_ms: u64,
    pub delivered_app: Option<AppIdentity>,
    pub archive: Option<crate::storage::history::CompletedTake>,
}

#[derive(Clone)]
pub(super) struct FinalText {
    pub text: Arc<str>,
    profile: RenderProfile,
}

type Rendered = Result<FinalText, RenderError>;

#[derive(Clone, Copy, Debug)]
pub(super) enum RenderError {
    Empty,
    Incomplete,
}

impl RenderError {
    fn outcome(self) -> TakeOutcome {
        match self {
            Self::Empty => TakeOutcome::NoText,
            Self::Incomplete => TakeOutcome::KeptInSambler {
                reason: KeptReason::Incomplete,
            },
        }
    }
}

pub(super) struct Rendering {
    global: TextRules,
    rambler_instructions: String,
    app_styles: Vec<AppStyle>,
}

impl Rendering {
    pub(super) fn rambler_hints(&self, app_id: Option<&str>) -> RamblerHints {
        let style = app_id.and_then(|id| self.app_styles.iter().find(|style| style.app.id == id));
        let profile = style
            .and_then(|style| style.profile)
            .unwrap_or(self.global.profile);
        let instructions = match style.and_then(|style| style.rambler_instructions.as_deref()) {
            Some(custom) => custom,
            None => &self.rambler_instructions,
        };
        RamblerHints {
            bias_terms: rambler::collect_bias_terms(&self.global.lexicon, profile),
            // "Fidèle" promises Rambler's transcription as it is: no wording or
            // layout instruction may change it, whichever level it comes from.
            preferences: if profile == RenderProfile::Faithful {
                Vec::new()
            } else {
                rambler::rambler_preferences(instructions)
            },
        }
    }

    pub(super) fn render(&self, joined: &str, app_id: Option<&str>) -> Rendered {
        let style = app_id.and_then(|id| self.app_styles.iter().find(|style| style.app.id == id));
        let mut rules = std::borrow::Cow::Borrowed(&self.global);
        if let Some(style) = style {
            let rules = rules.to_mut();
            if let Some(profile) = style.profile {
                rules.profile = profile;
            }
            if let Some(TextOptionsPatch {
                light_punctuation,
                typographic_spaces,
                sentence_case,
                voice_commands,
            }) = &style.text
            {
                let options = &mut rules.options;
                options.light_punctuation = light_punctuation.unwrap_or(options.light_punctuation);
                options.typographic_spaces =
                    typographic_spaces.unwrap_or(options.typographic_spaces);
                options.sentence_case = sentence_case.unwrap_or(options.sentence_case);
                options.voice_commands = voice_commands.unwrap_or(options.voice_commands);
            }
        }
        let text = text::render(joined, &rules);
        if text.len() > MAX_DRAFT_BYTES {
            Err(RenderError::Incomplete)
        } else if text.trim().is_empty() && !text.contains('\n') {
            // A line break alone was asked for: « Nouvelle ligne ».
            Err(RenderError::Empty)
        } else {
            Ok(FinalText {
                text: Arc::from(text),
                profile: rules.profile,
            })
        }
    }
}

struct FinalDraft {
    parts: Vec<DraftPart>,
    rendered: Rendered,
    created: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Preparing,
    Listening,
    Finalizing { collected: bool },
    Inserting,
}

impl Stage {
    fn phase(self) -> Phase {
        match self {
            Self::Preparing => Phase::Preparing,
            Self::Listening => Phase::Listening,
            Self::Finalizing { .. } | Self::Inserting => Phase::Finalizing,
        }
    }
}

enum Destination {
    Sambler(KeptReason),
    Field(Field),
}

struct PendingStart {
    hotkey: bool,
    pressed_at: u64,
    promoted_toggle: bool,
}

struct Take {
    id: TakeId,
    stage: Stage,
    gesture: Gesture,
    hotkey: bool,
    mic: MicChoice,
    rendering: Arc<Rendering>,
    always_keep: bool,
    insertion_target: InsertionTarget,
    destination: Option<Destination>,
    home: Option<TargetToken>,
    hint_app_id: Option<String>,
    protection_cleared: bool,
    suppressed_before_open: bool,
    pending_insert: Option<FinalDraft>,
    started: u64,
    /// How long the microphone may take to open.
    open_budget_ms: u64,
    press_started: u64,
    opened: Option<u64>,
    listening_started_unix: Option<u64>,
    collecting: bool,
    listening_ms: u64,
    /// From the press to the end of the take, the microphone open or not.
    held_ms: u64,
    segments: BTreeMap<usize, Segment>,
    bytes: usize,
}

impl Take {
    fn insertion_plan(&self, destination: &Destination) -> Option<InsertionPlan> {
        match (self.insertion_target, destination) {
            (InsertionTarget::OriginalField, Destination::Field(field)) => {
                Some(InsertionPlan::Original(field.clone()))
            }
            (InsertionTarget::CursorAtEnd, Destination::Field(field)) => {
                Some(InsertionPlan::CursorAtEnd(Some(field.clone())))
            }
            (
                InsertionTarget::CursorAtEnd,
                Destination::Sambler(KeptReason::UncertainTarget { .. }),
            ) if self.hotkey && !self.always_keep => Some(InsertionPlan::CursorAtEnd(None)),
            (
                InsertionTarget::OriginalField,
                Destination::Sambler(reason @ KeptReason::UncertainTarget { .. }),
            ) if self.hotkey && !self.always_keep => Some(match &self.home {
                Some(home) => InsertionPlan::Home(home.clone(), *reason),
                None => InsertionPlan::Clipboard(*reason),
            }),
            _ => None,
        }
    }
}

struct Draft {
    meta: DraftMeta,
    expires_mono: u64,
    parts: Vec<DraftPart>,
    full: Option<Arc<str>>,
}

impl Draft {
    fn new(take: TakeId, parts: Vec<DraftPart>, full: Option<Arc<str>>) -> Self {
        Self {
            meta: DraftMeta {
                take,
                created_at_ms: 0,
                expires_at_ms: 0,
                complete: full.is_some(),
            },
            expires_mono: 0,
            parts,
            full,
        }
    }

    fn set_lifetime(&mut self, now: Now, minutes: u8) {
        let life = u64::from(minutes.clamp(1, 10)) * 60_000;
        self.meta.created_at_ms = now.unix;
        self.meta.expires_at_ms = now.unix.saturating_add(life);
        self.expires_mono = now.mono.saturating_add(life);
    }

    fn view(&self) -> DraftView {
        DraftView {
            meta: self.meta,
            parts: self.parts.clone(),
            full_text: self.full.as_deref().map(str::to_owned),
        }
    }

    fn copy_text(&self) -> Option<Arc<str>> {
        if let Some(full) = &self.full {
            return Some(full.clone());
        }
        // Copy incomplete ranges verbatim and separately, without suggesting
        // an uncertain boundary was reconstructed (e.g. a split decimal).
        let fragments: Vec<_> = self
            .parts
            .iter()
            .filter(|part| part.status == PartStatus::Admitted)
            .filter_map(|part| part.text.as_deref())
            .collect();
        (!fragments.is_empty()).then(|| Arc::from(fragments.join("\n\n")))
    }
}

pub(super) struct State {
    settings: Settings,
    personal_rules: Option<Arc<crate::ipc::PersonalRules>>,
    archive: bool,
    consent: bool,
    access: bool,
    access_refused: bool,
    availability: Availability,
    epoch: u64,
    next_take: u64,
    take: Option<Take>,
    pending_start: Option<PendingStart>,
    /// The person held the shortcut, and let it go, while the last take ended.
    missed_press: bool,
    /// What became of the take before a chained one, when the person must know
    /// it: starting the next take erased it at once.
    unseen: Option<TakeOutcome>,
    mic_owner: Option<TakeId>,
    recents: VecDeque<Draft>,
    outcome: Option<TakeOutcome>,
    outcome_seq: u64,
    key_down: bool,
    locked: bool,
    suspended: bool,
}

impl State {
    pub(super) fn new(settings: Settings, consent: bool, access: bool) -> Self {
        Self {
            settings,
            personal_rules: None,
            archive: false,
            consent,
            access,
            access_refused: false,
            availability: if !consent {
                Availability::NeedsConsent
            } else if !access {
                Availability::NeedsAccess
            } else {
                Availability::Connecting
            },
            epoch: 0,
            next_take: 0,
            take: None,
            pending_start: None,
            missed_press: false,
            unseen: None,
            mic_owner: None,
            recents: VecDeque::new(),
            outcome: None,
            outcome_seq: 0,
            key_down: false,
            locked: false,
            suspended: false,
        }
    }

    pub(super) fn use_profile(&mut self, rules: Arc<crate::ipc::PersonalRules>) {
        self.personal_rules = Some(rules);
        self.archive = true;
    }

    pub(super) fn take_id(&self) -> Option<TakeId> {
        self.take.as_ref().map(|take| take.id)
    }

    pub(super) fn has_take(&self) -> bool {
        self.take.is_some()
    }

    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(super) fn has_pending_start(&self) -> bool {
        self.pending_start.is_some()
    }

    pub(super) fn has_mic_owner(&self) -> bool {
        self.mic_owner.is_some()
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn is_finalizing_or_inserting(&self) -> bool {
        self.take
            .as_ref()
            .is_some_and(|t| matches!(t.stage, Stage::Finalizing { .. } | Stage::Inserting))
    }

    pub(super) fn earliest_draft_expiry_mono(&self) -> Option<u64> {
        self.recents.iter().map(|draft| draft.expires_mono).min()
    }

    pub(super) fn standby_allowed(&self) -> bool {
        self.consent
            && self.access
            && !self.access_refused
            && !matches!(
                self.availability,
                Availability::Unavailable {
                    reason: UnavailableReason::AccessRefused
                }
            )
            && !self.locked
            && !self.suspended
    }

    pub(super) fn standby_config(
        &self,
    ) -> (
        crate::settings::MicWarmMode,
        crate::settings::MicAudioMode,
        MicChoice,
        bool,
    ) {
        (
            self.settings.mic_warm_mode,
            self.settings.mic_audio_mode,
            self.settings.microphone.clone(),
            self.standby_allowed(),
        )
    }

    pub(super) fn can_auto_retry_connection(&self) -> bool {
        self.take.is_none()
            && self.consent
            && self.access
            && !self.access_refused
            && !self.locked
            && !self.suspended
            && matches!(
                self.availability,
                Availability::Unavailable { reason }
                    if !matches!(
                        reason,
                        UnavailableReason::AccessRefused | UnavailableReason::InvalidAccess
                    )
            )
    }

    pub(super) fn expecting_connection(&self, epoch: u64) -> bool {
        self.epoch == epoch && self.availability == Availability::Connecting
    }

    fn set_outcome(&mut self, outcome: TakeOutcome) {
        self.outcome_seq = self.outcome_seq.wrapping_add(1);
        self.outcome = Some(outcome);
    }

    pub(super) fn ui(&self, _now: Now) -> UiState {
        let take = self.take.as_ref();
        let listening = take.is_some_and(|t| t.stage == Stage::Listening);
        UiState {
            phase: take.map_or(Phase::Idle, |take| take.stage.phase()),
            take: self.take_id(),
            destination: take.and_then(|take| match take.destination {
                Some(Destination::Field(_)) => Some(DestinationKind::Field),
                Some(Destination::Sambler(_)) => Some(DestinationKind::Sambler),
                None => None,
            }),
            availability: self.availability.clone(),
            last_outcome: self.outcome.clone(),
            outcome_seq: self.outcome_seq,
            draft: self.recents.front().map(|draft| draft.meta),
            listening_ms: listening.then_some(0),
            listening_started_at_ms: take
                .filter(|t| t.stage == Stage::Listening)
                .and_then(|t| t.listening_started_unix),
            gesture: take.map_or(self.settings.gesture, |take| take.gesture),
            shortcut: self.settings.shortcut.clone(),
            recent_count: self.recents.len() as u32,
            appearance: self.settings.appearance.clone(),
            ui_language: self.settings.ui_language.resolve(),
        }
    }

    pub(super) fn draft(&self) -> Option<DraftView> {
        self.recents.front().map(Draft::view)
    }

    pub(super) fn recent_drafts(&self) -> Vec<DraftView> {
        self.recents.iter().map(Draft::view).collect()
    }

    pub(super) fn has_draft(&self, id: TakeId) -> bool {
        self.recents.iter().any(|draft| draft.meta.take == id)
    }

    pub(super) fn copy_text(&self, id: Option<TakeId>) -> Option<(TakeId, Arc<str>)> {
        let draft = self
            .recents
            .iter()
            .find(|d| id.is_none_or(|id| d.meta.take == id))?;
        Some((draft.meta.take, draft.copy_text()?))
    }

    pub(super) fn step(&mut self, input: Input, now: Now) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.recents.retain(|draft| now.mono < draft.expires_mono);
        match input {
            Input::Hotkey(KeyEdge::Pressed) if !self.key_down => {
                self.key_down = true;
                match &self.take {
                    None => self.start(true, None, now, &mut effects),
                    Some(take)
                        if matches!(take.stage, Stage::Preparing | Stage::Listening)
                            && take.gesture == Gesture::Toggle =>
                    {
                        self.finish(false, now, &mut effects)
                    }
                    Some(take)
                        if matches!(take.stage, Stage::Finalizing { .. } | Stage::Inserting) =>
                    {
                        // A second press takes back the take queued by the first.
                        self.pending_start = match self.pending_start.take() {
                            Some(_) => None,
                            None => Some(PendingStart {
                                hotkey: true,
                                pressed_at: now.mono,
                                promoted_toggle: false,
                            }),
                        };
                    }
                    _ => (),
                }
            }
            Input::Hotkey(KeyEdge::Released) if self.key_down => {
                self.key_down = false;
                if let Some(pending) = &mut self.pending_start {
                    match self.settings.gesture {
                        // Held long enough to speak: say that nothing was heard.
                        Gesture::Hold => {
                            self.missed_press =
                                now.mono.saturating_sub(pending.pressed_at) >= SMART_TAP_MS;
                            self.pending_start = None;
                        }
                        Gesture::Smart => {
                            if now.mono.saturating_sub(pending.pressed_at) < SMART_TAP_MS {
                                pending.promoted_toggle = true;
                            } else {
                                self.missed_press = true;
                                self.pending_start = None;
                            }
                        }
                        Gesture::Toggle => {}
                    }
                } else if let Some(take) = &mut self.take
                    && take.hotkey
                    && matches!(take.stage, Stage::Preparing | Stage::Listening)
                {
                    match take.gesture {
                        Gesture::Hold => self.finish(false, now, &mut effects),
                        Gesture::Smart => {
                            if now.mono.saturating_sub(take.press_started) < SMART_TAP_MS {
                                take.gesture = Gesture::Toggle;
                            } else {
                                self.finish(false, now, &mut effects);
                            }
                        }
                        Gesture::Toggle => {}
                    }
                }
            }
            Input::Hotkey(_) => (),
            Input::ChordAborted => {
                self.key_down = false;
                self.pending_start = None;
                if self.take.as_ref().is_some_and(|take| {
                    take.hotkey && matches!(take.stage, Stage::Preparing | Stage::Listening)
                }) {
                    self.end(TakeOutcome::Cancelled, &mut effects);
                }
            }
            Input::StartInternal => self.start(false, None, now, &mut effects),
            Input::Finish(id) if self.take_id() == Some(id) => {
                self.finish(false, now, &mut effects)
            }
            Input::Cancel(id) => {
                let id = id.or(self.take_id());
                if let Some(id) = id {
                    self.recents.retain(|draft| draft.meta.take != id);
                    if self.take_id() == Some(id) {
                        self.key_down = false;
                        self.pending_start = None;
                        self.end(TakeOutcome::Cancelled, &mut effects);
                    }
                }
            }
            Input::System(event) => {
                match event {
                    SystemEvent::SessionLocked => self.locked = true,
                    SystemEvent::Suspending => self.suspended = true,
                    SystemEvent::SessionUnlocked => self.locked = false,
                    SystemEvent::Resumed => self.suspended = false,
                }
                if matches!(event, SystemEvent::SessionLocked | SystemEvent::Suspending) {
                    self.key_down = false;
                    self.pending_start = None;
                    self.recents.clear();
                    if self.take.is_some() {
                        self.end(
                            TakeOutcome::Interrupted {
                                reason: InterruptReason::SystemInterrupted,
                                recovered: false,
                            },
                            &mut effects,
                        );
                    }
                } else if matches!(event, SystemEvent::Resumed | SystemEvent::SessionUnlocked)
                    && self.take.is_none()
                    && !self.locked
                    && !self.suspended
                    && self.consent
                    && self.access
                    && !self.access_refused
                {
                    if self.availability == Availability::Ready {
                        effects.push(Effect::CheckConnection);
                    } else if self.can_auto_retry_connection() {
                        self.reconfigure(&mut effects);
                    }
                }
            }
            Input::Settings(settings) => {
                if !self
                    .settings
                    .shortcut
                    .eq_ignore_ascii_case(&settings.shortcut)
                {
                    if self.key_down
                        && let Some(take) = &mut self.take
                        && take.hotkey
                        && matches!(take.stage, Stage::Preparing | Stage::Listening)
                    {
                        match take.gesture {
                            Gesture::Hold => self.finish(false, now, &mut effects),
                            Gesture::Smart => {
                                if now.mono.saturating_sub(take.press_started) >= SMART_TAP_MS {
                                    self.finish(false, now, &mut effects);
                                } else {
                                    take.gesture = Gesture::Toggle;
                                }
                            }
                            Gesture::Toggle => {}
                        }
                    }
                    self.key_down = false;
                    self.pending_start = None;
                }
                self.settings = settings;
            }
            Input::PersonalRules(rules) => self.personal_rules = Some(rules),
            Input::Consent(consent) => {
                if !consent {
                    self.pending_start = None;
                }
                if !consent && self.take.is_some() {
                    self.interrupt(InterruptReason::ConsentWithdrawn, now, &mut effects);
                }
                self.consent = consent;
                if self.take.is_none() {
                    self.reconfigure(&mut effects);
                }
            }
            Input::Access(access) => {
                self.pending_start = None;
                if self.take.is_some() {
                    self.interrupt(
                        if access {
                            InterruptReason::Service
                        } else {
                            InterruptReason::AccessRefused
                        },
                        now,
                        &mut effects,
                    );
                }
                self.access = access;
                self.access_refused = false;
                self.reconfigure(&mut effects);
            }
            Input::Retry if self.take.is_none() => {
                self.access_refused = false;
                self.reconfigure(&mut effects);
            }
            Input::ConnectionLost
                if self.take.is_none()
                    && !self.locked
                    && !self.suspended
                    && self.consent
                    && self.access
                    && !self.access_refused
                    && self.availability == Availability::Ready =>
            {
                self.reconfigure(&mut effects);
            }
            Input::Connected(epoch, result) if self.expecting_connection(epoch) => match result {
                Ok(()) => self.availability = Availability::Ready,
                Err(reason) => {
                    self.access_refused = reason == UnavailableReason::AccessRefused;
                    self.availability = Availability::Unavailable { reason };
                    if self.take.is_some() {
                        self.pending_start = None;
                        self.end(
                            TakeOutcome::Refused {
                                reason: RefusalReason::Unavailable { reason },
                            },
                            &mut effects,
                        );
                    }
                }
            },
            Input::ProtectionCleared(id, app_id) if self.take_id() == Some(id) => {
                let take = self.take.as_mut().unwrap();
                take.protection_cleared = true;
                if take.hotkey && !take.always_keep && take.hint_app_id.is_none() {
                    take.hint_app_id = app_id;
                }
            }
            Input::Home(id, home) if self.take_id() == Some(id) => {
                self.take.as_mut().unwrap().home = Some(home);
            }
            Input::Target(id, verdict) if self.take_id() == Some(id) => {
                let take = self.take.as_mut().unwrap();
                if take.destination.is_none() {
                    let destination = verdict.and_then(|verdict| match verdict {
                        TargetVerdict::Protected => Err(RefusalReason::ProtectedField),
                        TargetVerdict::Uncertain { reason } => {
                            Ok(Destination::Sambler(KeptReason::UncertainTarget { reason }))
                        }
                        TargetVerdict::Eligible { token, info }
                            if take.hotkey && !take.always_keep =>
                        {
                            Ok(Destination::Field(Field {
                                token,
                                app: info.app_identity,
                            }))
                        }
                        TargetVerdict::Sambler | TargetVerdict::Eligible { .. } => {
                            Ok(Destination::Sambler(KeptReason::SamblerDestination))
                        }
                    });
                    match destination {
                        Ok(destination) => take.destination = Some(destination),
                        Err(reason) => {
                            if reason == RefusalReason::ProtectedField {
                                self.key_down = false;
                                self.pending_start = None;
                            }
                            self.end(TakeOutcome::Refused { reason }, &mut effects);
                        }
                    }
                }
            }
            Input::TargetChanged(id, TargetChange::Protected) if self.take_id() == Some(id) => {
                self.key_down = false;
                self.pending_start = None;
                let take = self.take.as_ref().unwrap();
                if take.destination.is_none() {
                    self.end(
                        TakeOutcome::Refused {
                            reason: RefusalReason::ProtectedField,
                        },
                        &mut effects,
                    );
                } else if matches!(take.stage, Stage::Preparing | Stage::Listening) {
                    self.interrupt(InterruptReason::SystemInterrupted, now, &mut effects);
                } else {
                    self.end(protected_end(), &mut effects);
                }
            }
            Input::PermissionPending(id) if self.take_id() == Some(id) => {
                self.take.as_mut().unwrap().open_budget_ms = OPEN_PERMISSION_MS;
            }
            Input::MicOpened(id) if self.take_id() == Some(id) => {
                let take = self.take.as_mut().unwrap();
                if take.opened.replace(now.mono).is_none() {
                    if take.stage == Stage::Preparing {
                        take.stage = Stage::Listening;
                        take.listening_started_unix = Some(now.unix);
                    } else if matches!(take.stage, Stage::Finalizing { .. }) {
                        // Release can win the race with open. Stop independently of
                        // the verdict, leaving the closed PCM source available locally.
                        effects.push(Effect::Stop(id));
                    }
                }
            }
            Input::SuppressedBeforeOpen(id) if self.take_id() == Some(id) => {
                let take = self.take.as_mut().unwrap();
                if matches!(take.stage, Stage::Finalizing { collected: false }) && !take.collecting
                {
                    take.suppressed_before_open = true;
                }
            }
            Input::MicOpenFailed(id, error) if self.take_id() == Some(id) => {
                self.pending_start = None;
                self.end(
                    TakeOutcome::Refused {
                        reason: RefusalReason::Microphone { error },
                    },
                    &mut effects,
                );
            }
            Input::MicFault(id, reason) if self.take_id() == Some(id) => {
                self.interrupt(reason, now, &mut effects)
            }
            Input::MicFree(id) if self.mic_owner == Some(id) => self.mic_owner = None,
            Input::Tick { last_frame } => self.tick(now, last_frame, &mut effects),
            Input::Delivered(id, segment) if self.take_id() == Some(id) => {
                let take = self.take.as_mut().unwrap();
                if take.collecting
                    && matches!(
                        take.stage,
                        Stage::Listening | Stage::Finalizing { collected: false }
                    )
                    && !take.segments.contains_key(&segment.index)
                {
                    let bytes = segment.part.text.as_ref().map_or(0, String::len);
                    if take.segments.len() >= MAX_PARTS || take.bytes + bytes > MAX_DRAFT_BYTES {
                        self.interrupt(InterruptReason::Service, now, &mut effects);
                    } else {
                        take.bytes += bytes;
                        take.segments.insert(segment.index, segment);
                    }
                }
            }
            Input::Collection(id, result)
                if self.take.as_ref().is_some_and(|t| {
                    t.id == id
                        && t.collecting
                        && matches!(
                            t.stage,
                            Stage::Listening | Stage::Finalizing { collected: false }
                        )
                }) =>
            {
                match result {
                    Ok(()) => {
                        let take = self.take.as_mut().unwrap();
                        if take.stage == (Stage::Finalizing { collected: false }) {
                            take.stage = Stage::Finalizing { collected: true };
                        } else {
                            // A clean EOF without a requested normal stop is not valid.
                            self.interrupt(InterruptReason::Service, now, &mut effects);
                        }
                    }
                    Err(reason) => {
                        let access_refused = reason == InterruptReason::AccessRefused;
                        let reconnect = matches!(
                            reason,
                            InterruptReason::Timeout
                                | InterruptReason::Network
                                | InterruptReason::Service
                        );
                        self.interrupt(reason, now, &mut effects);
                        if access_refused {
                            self.access_refused = true;
                            self.availability = Availability::Unavailable {
                                reason: UnavailableReason::AccessRefused,
                            };
                            effects.push(Effect::Reconfigure(None));
                        } else if reconnect {
                            // Proactively heal a dead/timed-out socket in the background
                            // instead of leaving it broken for the next take.
                            self.reconfigure(&mut effects);
                        }
                    }
                }
            }
            Input::Insertion(id, outcome, fallback)
                if self
                    .take
                    .as_ref()
                    .is_some_and(|t| t.id == id && t.stage == Stage::Inserting) =>
            {
                if matches!(
                    outcome,
                    Err(KeptReason::TargetChanged {
                        change: TargetChange::Protected,
                    })
                ) {
                    // Protected focus discards the current result and archive,
                    // without disturbing recents from other takes.
                    self.key_down = false;
                    self.pending_start = None;
                    self.end(protected_end(), &mut effects);
                } else {
                    let mut draft = self.take.as_mut().unwrap().pending_insert.take().unwrap();
                    let (outcome, delivered_app) = match outcome {
                        Ok(InsertionResult::Attempted {
                            rendered,
                            outcome,
                            app,
                        }) => {
                            draft.rendered = Ok(rendered);
                            match outcome {
                                InsertOutcome::Delivered => (TakeOutcome::Inserted, app),
                                InsertOutcome::CopiedToClipboard => {
                                    (TakeOutcome::CopiedToClipboard, app)
                                }
                                // We cannot tell how many words a partial write delivered.
                                InsertOutcome::Partial => (TakeOutcome::InsertedPartially, None),
                                InsertOutcome::NotWritten { reason } => {
                                    (fallback.outcome(KeptReason::NotWritten { reason }), None)
                                }
                            }
                        }
                        Ok(InsertionResult::Unrenderable(error)) => {
                            draft.rendered = Err(error);
                            (error.outcome(), None)
                        }
                        Err(reason) => (fallback.outcome(reason), None),
                    };
                    self.finish_draft(draft, outcome, delivered_app, now, &mut effects);
                }
            }
            Input::LateInsertion(id, outcome) if self.take.is_none() && self.has_draft(id) => {
                self.set_outcome(outcome);
            }
            // Corrects what is displayed, without announcing it anew.
            Input::WaitingOver => {
                if let Some(TakeOutcome::WaitingForField { copied }) = self.outcome {
                    self.outcome = Some(
                        Fallback {
                            copied,
                            waiting: false,
                        }
                        .outcome(KeptReason::TargetChanged {
                            change: TargetChange::FocusMoved,
                        }),
                    );
                }
            }
            Input::ClearDraft(id) => self
                .recents
                .retain(|draft| id.is_some_and(|id| draft.meta.take != id)),
            Input::Shutdown => {
                self.key_down = false;
                self.pending_start = None;
                self.recents.clear();
                if self.take.is_some() {
                    self.end(TakeOutcome::Cancelled, &mut effects);
                }
                effects.push(Effect::Reconfigure(None));
            }
            _ => (), // Stale or out-of-phase notification.
        }
        self.advance_capture(&mut effects);
        self.complete_if_stopped(now, &mut effects);
        if self.take.is_none()
            && let Some(pending) = self.pending_start.take()
        {
            let previous = self.outcome.clone();
            self.start(pending.hotkey, Some(pending), now, &mut effects);
            self.unseen = previous.and_then(chained_notice);
            self.advance_capture(&mut effects);
        }
        effects
    }

    fn start(
        &mut self,
        hotkey: bool,
        pending: Option<PendingStart>,
        now: Now,
        effects: &mut Vec<Effect>,
    ) {
        if self.take.is_some() {
            return;
        }
        if self.locked || self.suspended {
            // Say so: a lock that is never followed by an unlock (some Linux
            // lockers) would otherwise look like a dead shortcut.
            self.set_outcome(TakeOutcome::Refused {
                reason: RefusalReason::SessionLocked,
            });
            return;
        }
        let refusal = match self.availability {
            Availability::NeedsConsent => Some(RefusalReason::NeedsConsent),
            Availability::NeedsAccess => Some(RefusalReason::NeedsAccess),
            Availability::Connecting => Some(RefusalReason::Unavailable {
                reason: UnavailableReason::Network,
            }),
            Availability::Unavailable { reason } => {
                if matches!(
                    reason,
                    UnavailableReason::Network
                        | UnavailableReason::Service
                        | UnavailableReason::Throttled
                ) {
                    self.reconfigure(effects);
                }
                Some(RefusalReason::Unavailable { reason })
            }
            Availability::Ready => None,
        };
        if let Some(reason) = refusal {
            self.set_outcome(TakeOutcome::Refused { reason });
            return;
        }
        self.next_take = self
            .next_take
            .checked_add(1)
            .expect("take id space exhausted");
        let id = TakeId(self.next_take);
        let mut rules = TextRules::from_settings(&self.settings);
        if let Some(personal) = &self.personal_rules {
            rules.lexicon.clone_from(&personal.lexicon);
            rules.expressions.clone_from(&personal.expressions);
        }
        let (gesture, press_started) = match pending {
            Some(p) if p.promoted_toggle => (Gesture::Toggle, p.pressed_at),
            Some(p) => (self.settings.gesture, p.pressed_at),
            None => (self.settings.gesture, now.mono),
        };
        self.outcome = None;
        self.take = Some(Take {
            id,
            stage: Stage::Preparing,
            gesture,
            hotkey,
            mic: self.settings.microphone.clone(),
            rendering: Arc::new(Rendering {
                global: rules,
                rambler_instructions: self.settings.rambler_instructions.clone(),
                app_styles: self.settings.app_styles.clone(),
            }),
            always_keep: self.settings.always_keep_in_sambler,
            insertion_target: self.settings.insertion_target,
            destination: None,
            home: None,
            hint_app_id: None,
            protection_cleared: false,
            suppressed_before_open: false,
            pending_insert: None,
            started: now.mono,
            open_budget_ms: OPEN_MS,
            press_started,
            opened: None,
            listening_started_unix: None,
            collecting: false,
            listening_ms: 0,
            held_ms: 0,
            segments: BTreeMap::new(),
            bytes: 0,
        });
        // Protection still matters when insertion is disabled.
        effects.push(Effect::Probe(id));
    }

    fn reconfigure(&mut self, effects: &mut Vec<Effect>) {
        self.epoch += 1;
        let epoch = if !self.consent {
            self.availability = Availability::NeedsConsent;
            None
        } else if !self.access {
            self.availability = Availability::NeedsAccess;
            None
        } else if self.access_refused {
            self.availability = Availability::Unavailable {
                reason: UnavailableReason::AccessRefused,
            };
            None
        } else {
            self.availability = Availability::Connecting;
            Some(self.epoch)
        };
        effects.push(Effect::Reconfigure(epoch));
    }

    fn advance_capture(&mut self, effects: &mut Vec<Effect>) {
        let Some(take) = &mut self.take else {
            return;
        };
        if take.stage == Stage::Preparing && take.opened.is_none() && self.mic_owner.is_none() {
            self.mic_owner = Some(take.id);
            effects.push(Effect::Open {
                take: take.id,
                mic: take.mic.clone(),
            });
        }
        if take.suppressed_before_open {
            if matches!(take.stage, Stage::Finalizing { collected: false }) {
                // CaptureHealth::stop_before_first_frame confirmed zero frames
                // were accepted before release, so skip Effect::Collect and
                // conclude once MicFree and Input::Target arrive.
                take.stage = Stage::Finalizing { collected: true };
            }
            return;
        }
        if (take.protection_cleared || take.destination.is_some())
            && !take.collecting
            && matches!(
                take.stage,
                Stage::Preparing | Stage::Listening | Stage::Finalizing { collected: false }
            )
        {
            if take.opened.is_some() {
                take.collecting = true;
                let app_id = match &take.destination {
                    Some(Destination::Field(field)) => field.app_id(),
                    Some(Destination::Sambler(_)) => None,
                    None => take.hint_app_id.as_deref(),
                };
                effects.push(Effect::Collect {
                    take: take.id,
                    language: take.rendering.global.language,
                    hints: take.rendering.rambler_hints(app_id),
                });
            } else if matches!(take.stage, Stage::Finalizing { .. })
                && self.mic_owner != Some(take.id)
            {
                // The take was released while a previous microphone was being joined.
                take.stage = Stage::Finalizing { collected: true };
            }
        }
    }

    fn tick(&mut self, now: Now, last_frame: Option<u64>, effects: &mut Vec<Effect>) {
        let Some(take) = &mut self.take else {
            return;
        };
        let elapsed = now.mono.saturating_sub(take.started);
        if take.opened.is_none()
            && elapsed >= take.open_budget_ms
            && (take.stage == Stage::Preparing || self.mic_owner == Some(take.id))
        {
            self.pending_start = None;
            self.end(
                TakeOutcome::Refused {
                    reason: RefusalReason::Microphone {
                        error: MicError::OpenTimeout,
                    },
                },
                effects,
            );
        } else if take.stage == Stage::Listening {
            if let Some(opened) = take.opened
                && now.mono.saturating_sub(last_frame.unwrap_or(opened)) >= FRAME_WAIT_MS
            {
                self.interrupt(InterruptReason::MicrophoneStalled, now, effects);
            } else if let Some(opened) = take.opened
                && now.mono.saturating_sub(opened) >= MAX_LISTENING_MS
            {
                self.finish(true, now, effects);
            }
        }
    }

    fn finish(&mut self, limited: bool, now: Now, effects: &mut Vec<Effect>) {
        let take = self.take.as_mut().unwrap();
        if !matches!(take.stage, Stage::Preparing | Stage::Listening) {
            return;
        }
        let id = take.id;
        let opened = take.opened;
        take.listening_ms = opened.map_or(0, |opened| now.mono.saturating_sub(opened));
        take.held_ms = now.mono.saturating_sub(take.press_started);
        take.stage = Stage::Finalizing { collected: false };
        if limited {
            // IPC has one outcome; show the limit during finalization,
            // then publish the actual terminal delivery result.
            self.set_outcome(TakeOutcome::Interrupted {
                reason: InterruptReason::DurationLimit,
                recovered: false,
            });
        }
        effects.push(Effect::Stop(id));
    }

    fn complete_if_stopped(&mut self, now: Now, effects: &mut Vec<Effect>) {
        let Some(take) = &mut self.take else {
            return;
        };
        if self.mic_owner == Some(take.id) {
            return;
        }
        let Stage::Finalizing {
            collected: true, ..
        } = take.stage
        else {
            return;
        };
        if take.destination.is_none() {
            // Wait for full target qualification before concluding: both for
            // early fast-gate collections and for fast taps (a fast tap on a
            // password field must still resolve ProtectedField rather than NoText).
            return;
        }
        if take.suppressed_before_open && take.held_ms >= SMART_TAP_MS {
            // Not « no text »: the person may have spoken, nothing was recorded.
            self.end(
                TakeOutcome::Refused {
                    reason: RefusalReason::Microphone {
                        error: MicError::OpenTimeout,
                    },
                },
                effects,
            );
            return;
        }
        let segments = std::mem::take(&mut take.segments);
        let voice = segments
            .values()
            .filter(|segment| segment.part.status == PartStatus::Admitted)
            .map(|segment| segment.level)
            .max()
            .unwrap_or(0);
        // No text, although it sounds like the segments that have some: words
        // are missing, and a text with a hole must not pass for a whole one.
        let text_missing = segments.values().any(|segment| {
            segment.text_missing
                || (segment.part.status == PartStatus::NoText
                    && voice > 0
                    && segment.level >= voice / 2)
        });
        let mut parts = parts(segments, false);
        if !text_missing && parts.iter().any(|p| p.status == PartStatus::Admitted) {
            // Recognition heard nothing in a whole segment, typically the
            // silence left after a two-minute rollover: nothing is lost.
            parts.retain(|p| p.status != PartStatus::NoText);
        }
        let mut draft = FinalDraft {
            parts,
            rendered: Err(RenderError::Empty),
            created: now.unix,
        };
        let mut reason = KeptReason::Incomplete;
        if draft.parts.iter().any(|p| p.status == PartStatus::Admitted) {
            if draft.parts.iter().any(|p| p.status != PartStatus::Admitted)
                || ambiguous_numeric_seam(&draft.parts)
            {
                draft.rendered = Err(RenderError::Incomplete);
            } else {
                let joined =
                    join_segment_texts(draft.parts.iter().filter_map(|p| p.text.as_deref()));
                let destination = take
                    .destination
                    .as_ref()
                    .expect("collection requires a verdict");
                let app_id = match destination {
                    Destination::Field(field) => field.app_id(),
                    Destination::Sambler(kept) => {
                        reason = *kept;
                        None
                    }
                };
                draft.rendered = take.rendering.render(&joined, app_id);
                if let Some(plan) = take.insertion_plan(destination)
                    && (draft.rendered.is_ok() || matches!(plan, InsertionPlan::CursorAtEnd(_)))
                {
                    // Late or duplicate collection cannot start another attempt.
                    // A different final style can make an empty/oversize render valid.
                    take.stage = Stage::Inserting;
                    effects.push(Effect::Insert(
                        take.id,
                        InsertionRequest {
                            plan,
                            initial: draft.rendered.clone(),
                            joined,
                            rendering: take.rendering.clone(),
                        },
                    ));
                    take.pending_insert = Some(draft);
                    return;
                }
            }
        }
        self.finish_draft(
            draft,
            TakeOutcome::KeptInSambler { reason },
            None,
            now,
            effects,
        );
    }

    fn finish_draft(
        &mut self,
        draft: FinalDraft,
        outcome: TakeOutcome,
        delivered_app: Option<AppIdentity>,
        now: Now,
        effects: &mut Vec<Effect>,
    ) {
        let take = self.take.as_ref().unwrap();
        let id = take.id;
        let (text, outcome) = match draft.rendered {
            Ok(rendered) => {
                effects.push(Effect::Completed(Completion {
                    id,
                    words: rendered.text.unicode_words().count() as u64,
                    listening_ms: take.listening_ms,
                    delivered_app,
                    archive: self
                        .archive
                        .then(|| crate::storage::history::CompletedTake {
                            id,
                            created: draft.created,
                            text: rendered.text.clone(),
                            language: take.rendering.global.language,
                            profile: rendered.profile,
                        }),
                }));
                (Some(rendered.text), outcome)
            }
            Err(error) => (None, error.outcome()),
        };
        if !matches!(outcome, TakeOutcome::NoText)
            || draft.parts.iter().any(|p| {
                matches!(
                    p.status,
                    PartStatus::Blocked | PartStatus::NeedsReview | PartStatus::Missing
                )
            })
        {
            let mut draft = Draft::new(id, draft.parts, text);
            draft.set_lifetime(now, self.settings.draft_minutes);
            self.save_draft(draft);
        }
        self.end(outcome, effects);
    }

    fn interrupt(&mut self, reason: InterruptReason, now: Now, effects: &mut Vec<Effect>) {
        self.pending_start = None;
        let take = self.take.as_mut().unwrap();
        let draft = if let Some(draft) = take.pending_insert.take() {
            Some(Draft::new(
                take.id,
                draft.parts,
                draft.rendered.ok().map(|rendered| rendered.text),
            ))
        } else {
            let parts = parts(std::mem::take(&mut take.segments), true);
            (parts.len() > 1).then(|| Draft::new(take.id, parts, None))
        };
        let mut recovered = false;
        if let Some(mut draft) = draft {
            recovered = draft.parts.iter().any(|p| p.status == PartStatus::Admitted);
            draft.set_lifetime(now, self.settings.draft_minutes);
            self.save_draft(draft);
        }
        self.end(TakeOutcome::Interrupted { reason, recovered }, effects);
    }

    fn save_draft(&mut self, draft: Draft) {
        self.recents.truncate(MAX_RECENT - 1);
        self.recents.push_front(draft);
    }

    fn end(&mut self, outcome: TakeOutcome, effects: &mut Vec<Effect>) {
        let take = self.take.take().unwrap(); // Invalidate before any cleanup effect.
        effects.push(Effect::Retire(take.id));
        // The text that was written shows by itself. The one that was not, or
        // the sentence that was not heard, would vanish without a word.
        let missed = std::mem::take(&mut self.missed_press).then_some(TakeOutcome::Refused {
            reason: RefusalReason::Busy,
        });
        let unseen = self.unseen.take();
        self.set_outcome(match (unseen, missed) {
            (Some(unseen), _) if chained_notice(outcome.clone()).is_none() => unseen,
            (_, Some(missed)) if outcome == TakeOutcome::Inserted => missed,
            _ => outcome,
        });
    }
}

/// What is left to say about a take once the next one has been written.
fn chained_notice(outcome: TakeOutcome) -> Option<TakeOutcome> {
    match outcome {
        TakeOutcome::Inserted | TakeOutcome::NoText | TakeOutcome::Cancelled => None,
        // The next take gave it up.
        TakeOutcome::WaitingForField { copied } => Some(
            Fallback {
                copied,
                waiting: false,
            }
            .outcome(KeptReason::TargetChanged {
                change: TargetChange::FocusMoved,
            }),
        ),
        outcome => Some(outcome),
    }
}

fn protected_end() -> TakeOutcome {
    TakeOutcome::KeptInSambler {
        reason: KeptReason::TargetChanged {
            change: TargetChange::Protected,
        },
    }
}

fn missing() -> DraftPart {
    DraftPart {
        status: PartStatus::Missing,
        text: None,
    }
}

fn parts(segments: BTreeMap<usize, Segment>, interrupted: bool) -> Vec<DraftPart> {
    let mut parts = Vec::with_capacity(segments.len() + 1);
    let (mut index, mut end) = (0, 0);
    for segment in segments.into_values() {
        if index != segment.index || end != segment.range.start {
            parts.push(missing());
        }
        index = segment.index.saturating_add(1);
        if segment.range.end <= segment.range.start || segment.range.start < end {
            parts.push(missing());
        } else {
            end = segment.range.end;
            parts.push(segment.part);
        }
    }
    if interrupted {
        parts.push(missing());
    }
    parts
}

fn ambiguous_numeric_seam(parts: &[DraftPart]) -> bool {
    parts.windows(2).any(|pair| {
        let left = pair[0].text.as_deref().unwrap_or_default().trim_end();
        let right = pair[1].text.as_deref().unwrap_or_default().trim_start();
        let mut suffix = left.chars().rev();
        let last = suffix.next();
        let number = last.is_some_and(|ch| ch.is_ascii_digit())
            || (matches!(last, Some('.' | ','))
                && suffix.next().is_some_and(|ch| ch.is_ascii_digit()));
        number && right.starts_with(|ch: char| ch.is_ascii_digit())
    })
}
