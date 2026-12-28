//! Forwards controller state to the WebViews (main window and floating bar),
//! shows or hides the floating bar, plays acoustic earcons, updates the tray,
//! and manages the Escape hook. State and level are "latest wins" watches, so
//! a slow WebView never delays the controller.

use super::{hotkey, tray::TrayControls};
use crate::controller::ControllerHandle;
use crate::i18n::{Locale, t};
use crate::ipc::{
    EVENT_LEVEL, EVENT_OVERLAY_CLEARED, EVENT_OVERLAY_READY, EVENT_STATE, InterruptReason, Phase,
    TakeOutcome,
};
use crate::settings::IndicatorPosition;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};
use tokio::sync::Notify;
use tokio::time::Instant;

/// What the native capsule should show.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capsule {
    Hidden,
    Preparing,
    Listening,
    Processing,
    Inserted,
    CopiedToClipboard,
    WaitingForField,
    CheckField,
    KeptInSambler,
    NoText,
    Cancelled,
    Interrupted,
    Unavailable,
    Refused,
    RefusedSelection,
    RefusedProtected,
    RefusedUncertain,
    RefusedPending,
    RefusedConsent,
    RefusedMicrophone,
    RefusedLocked,
}

impl Capsule {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Capsule::Hidden => "",
            Capsule::Preparing => t(locale, "Préparation…", "Preparing…"),
            Capsule::Listening => t(locale, "Écoute", "Listening"),
            Capsule::Processing => t(locale, "Traitement…", "Processing…"),
            Capsule::Inserted => t(locale, "Texte transmis", "Text inserted"),
            Capsule::CopiedToClipboard => t(locale, "Copié — Ctrl+V", "Copied — Ctrl+V"),
            Capsule::WaitingForField => t(locale, "Revenez dans le champ", "Go back to the field"),
            Capsule::CheckField => t(locale, "Vérifiez le champ", "Check the field"),
            Capsule::KeptInSambler => t(
                locale,
                "Texte disponible dans Sambler",
                "Text available in Sambler",
            ),
            Capsule::NoText => t(locale, "Aucun texte obtenu", "No text recognized"),
            Capsule::Cancelled => t(locale, "Dictée annulée", "Dictation cancelled"),
            Capsule::Interrupted => t(locale, "Dictée interrompue", "Dictation interrupted"),
            Capsule::Unavailable => t(locale, "Dictée indisponible", "Dictation unavailable"),
            Capsule::Refused => t(locale, "Dictée non démarrée", "Dictation not started"),
            Capsule::RefusedSelection => t(
                locale,
                "Texte sélectionné : non démarrée",
                "Text selected: not started",
            ),
            Capsule::RefusedProtected => t(
                locale,
                "Champ protégé : rien n’a été envoyé",
                "Protected field: nothing was sent",
            ),
            Capsule::RefusedUncertain => t(
                locale,
                "Champ non reconnu : dictez dans Sambler",
                "Unrecognized field: dictate in Sambler",
            ),
            Capsule::RefusedPending => t(
                locale,
                "Un texte attend : rappuyez pour remplacer",
                "Text waiting: press again to replace",
            ),
            Capsule::RefusedConsent => t(
                locale,
                "Dictée non activée dans Sambler",
                "Dictation not enabled in Sambler",
            ),
            Capsule::RefusedMicrophone => t(locale, "Micro indisponible", "Microphone unavailable"),
            Capsule::RefusedLocked => t(locale, "Session verrouillée", "Session locked"),
        }
    }

    fn for_outcome(outcome: &TakeOutcome) -> Capsule {
        use crate::ipc::RefusalReason;
        match outcome {
            TakeOutcome::Inserted => Capsule::Inserted,
            TakeOutcome::CopiedToClipboard => Capsule::CopiedToClipboard,
            // What to do now, wherever the person is.
            TakeOutcome::WaitingForField { copied: true } => Capsule::CopiedToClipboard,
            TakeOutcome::WaitingForField { copied: false } => Capsule::WaitingForField,
            TakeOutcome::InsertedPartially => Capsule::CheckField,
            TakeOutcome::KeptInSambler { .. } => Capsule::KeptInSambler,
            TakeOutcome::NoText => Capsule::NoText,
            TakeOutcome::Cancelled => Capsule::Cancelled,
            TakeOutcome::Interrupted { .. } => Capsule::Interrupted,
            TakeOutcome::Refused { reason } => match reason {
                RefusalReason::Unavailable { .. } | RefusalReason::NeedsAccess => {
                    Capsule::Unavailable
                }
                RefusalReason::NeedsConsent => Capsule::RefusedConsent,
                RefusalReason::ProtectedField => Capsule::RefusedProtected,
                RefusalReason::UncertainTarget {
                    reason: crate::ports::UncertainReason::Selection,
                } => Capsule::RefusedSelection,
                RefusalReason::UncertainTarget { .. } => Capsule::RefusedUncertain,
                RefusalReason::PendingDraft => Capsule::RefusedPending,
                RefusalReason::Microphone { .. } => Capsule::RefusedMicrophone,
                RefusalReason::SessionLocked => Capsule::RefusedLocked,
                RefusalReason::Busy => Capsule::Refused,
            },
        }
    }
}

/// How long an outcome stays visible in the bar before the window is hidden:
/// matches the JS flash duration plus 500 ms headroom for the spring fade-out.
const OUTCOME_VISIBLE: Duration = Duration::from_millis(3000);
const OUTCOME_INSERTED_VISIBLE: Duration = Duration::from_millis(1850);
/// The overlay page reports when its canvas is clear, and is hidden then. This
/// margin only serves when that report never comes.
const CLEARED_WATCHDOG: Duration = Duration::from_secs(1);
/// Every flash lasts longer than this: an earlier report is about the previous
/// content, fading out when the new outcome arrived.
const CLEARED_STALE: Duration = Duration::from_secs(1);

/// The bar is on its way out: hidden at `deadline`, or as soon as the page
/// reports a clear canvas after `cleared_from`.
#[derive(Clone, Copy, Debug)]
struct Closing {
    cleared_from: Instant,
    deadline: Instant,
}

impl Closing {
    fn after_outcome(outcome: &TakeOutcome, reports_cleared: bool, now: Instant) -> Self {
        let visible = match outcome {
            TakeOutcome::Inserted => OUTCOME_INSERTED_VISIBLE,
            _ => OUTCOME_VISIBLE,
        };
        let margin = if reports_cleared {
            CLEARED_WATCHDOG
        } else {
            Duration::ZERO
        };
        Self {
            cleared_from: now + CLEARED_STALE,
            deadline: now + visible + margin,
        }
    }

    /// A take that ended with nothing to say: the page only has to fade out.
    fn fading(now: Instant) -> Self {
        Self {
            cleared_from: now,
            deadline: now + CLEARED_WATCHDOG,
        }
    }
}

/// Place and reveal the bar once per take, so that it neither blinks nor moves
/// from one phase to the next; each new refusal places it again.
fn needs_placement(
    desired: Capsule,
    last: Option<Capsule>,
    position_changed: bool,
    starting_from_idle: bool,
) -> bool {
    let was_hidden = last.is_none_or(|c| c == Capsule::Hidden);
    if desired == Capsule::Hidden {
        !was_hidden
    } else {
        was_hidden || position_changed || starting_from_idle
    }
}

/// The floating bar: the cross-platform WebView overlay, or the native Win32
/// capsule as a fallback when the overlay window cannot be created.
enum Bar<R: Runtime> {
    Overlay(super::overlay::Overlay<R>),
    #[cfg(windows)]
    Native(super::indicator::Indicator),
    #[cfg(not(windows))]
    None,
}

impl<R: Runtime> Clone for Bar<R> {
    fn clone(&self) -> Self {
        match self {
            Bar::Overlay(overlay) => Bar::Overlay(overlay.clone()),
            #[cfg(windows)]
            Bar::Native(indicator) => Bar::Native(indicator.clone()),
            #[cfg(not(windows))]
            Bar::None => Bar::None,
        }
    }
}

impl<R: Runtime> Bar<R> {
    fn new(app: &AppHandle<R>) -> Self {
        let webview_dir = app
            .try_state::<super::AppState>()
            .map(|state| state.store.root().webview_dir.clone());
        if let Some(dir) = webview_dir
            && let Some(overlay) = super::overlay::create(app, dir)
        {
            return Bar::Overlay(overlay);
        }
        #[cfg(windows)]
        return Bar::Native(super::indicator::Indicator::spawn());
        #[cfg(not(windows))]
        Bar::None
    }

    /// Whether the bar emits `EVENT_OVERLAY_CLEARED` once faded out.
    fn reports_cleared(&self) -> bool {
        matches!(self, Bar::Overlay(_))
    }

    /// The overlay page renders the state itself from the events.
    fn show(&self, capsule: Capsule, position: IndicatorPosition) {
        match self {
            Bar::Overlay(overlay) => {
                if capsule == Capsule::Hidden {
                    overlay.hide();
                } else {
                    overlay.show(position);
                }
            }
            #[cfg(windows)]
            Bar::Native(indicator) => indicator.show(capsule, position),
            #[cfg(not(windows))]
            Bar::None => {
                let _ = (capsule, position);
            }
        }
    }

    fn set_locale(&self, locale: Locale) {
        #[cfg(windows)]
        if let Bar::Native(indicator) = self {
            indicator.set_locale(locale);
        }
        let _ = locale;
    }

    fn update_state_only(&self, capsule: Capsule) {
        #[cfg(windows)]
        if let Bar::Native(indicator) = self {
            indicator.update_state_only(capsule);
        }
        let _ = capsule;
    }

    fn level(&self, level: f32) {
        #[cfg(windows)]
        if let Bar::Native(indicator) = self {
            indicator.level(level);
        }
        let _ = level;
    }
}

fn read_indicator_prefs<R: Runtime>(app: &AppHandle<R>) -> (bool, bool, IndicatorPosition) {
    app.try_state::<super::AppState>()
        .and_then(|s| {
            s.settings.lock().ok().map(|s| {
                (
                    s.cancel_with_escape,
                    s.indicator.sound,
                    s.indicator.position,
                )
            })
        })
        .unwrap_or((true, false, IndicatorPosition::BottomCenter))
}

pub fn start<R: Runtime>(app: AppHandle<R>, controller: ControllerHandle, tray: TrayControls<R>) {
    let overlay_ready_notify = Arc::new(Notify::new());
    let overlay_cleared_notify = Arc::new(Notify::new());

    // Register BEFORE creating the overlay WebView so a fast mount can never
    // emit EVENT_OVERLAY_READY before our listener is attached.
    {
        let app_for_ready = app.clone();
        let controller_for_ready = controller.clone();
        let ready_notify = overlay_ready_notify.clone();
        app.listen(EVENT_OVERLAY_READY, move |_| {
            let current = controller_for_ready.state().borrow().clone();
            let _ = app_for_ready.emit_to(super::overlay::OVERLAY_WINDOW, EVENT_STATE, &current);
            ready_notify.notify_one();
        });
        let cleared_notify = overlay_cleared_notify.clone();
        app.listen(EVENT_OVERLAY_CLEARED, move |_| cleared_notify.notify_one());
    }

    let capsule = Bar::new(&app);

    // State relay.
    {
        let app = app.clone();
        let mut rx = controller.state();
        let capsule = capsule.clone();
        let settings_notify = app
            .try_state::<super::AppState>()
            .map(|state| state.settings_notify.clone())
            .unwrap_or_else(|| Arc::new(Notify::new()));
        tauri::async_runtime::spawn(async move {
            let mut last_capsule: Option<Capsule> = None;
            let mut last_position: Option<IndicatorPosition> = None;
            let mut last_escape: Option<bool> = None;
            let mut last_phase = Phase::Idle;
            let mut last_outcome_seq: u64 = 0;
            let mut closing: Option<Closing> = None;
            let mut emit_state = true;
            loop {
                let state = rx.borrow_and_update().clone();
                let active = state.phase != Phase::Idle;
                let (escape_enabled, sound_enabled, position) = read_indicator_prefs(&app);
                let fresh_outcome =
                    state.last_outcome.is_some() && state.outcome_seq != last_outcome_seq;

                let desired_capsule = match state.phase {
                    Phase::Preparing => {
                        closing = None;
                        Capsule::Preparing
                    }
                    Phase::Listening => {
                        closing = None;
                        Capsule::Listening
                    }
                    Phase::Finalizing => {
                        closing = None;
                        Capsule::Processing
                    }
                    Phase::Idle => {
                        let shown = last_capsule.unwrap_or(Capsule::Hidden);
                        if fresh_outcome && let Some(outcome) = &state.last_outcome {
                            closing = Some(Closing::after_outcome(
                                outcome,
                                capsule.reports_cleared(),
                                Instant::now(),
                            ));
                            Capsule::for_outcome(outcome)
                        } else if closing.is_some() {
                            shown
                        } else if shown != Capsule::Hidden && capsule.reports_cleared() {
                            closing = Some(Closing::fading(Instant::now()));
                            shown
                        } else {
                            Capsule::Hidden
                        }
                    }
                };

                // 1. Push state to WebViews first so the overlay receives the
                // fresh phase before Win32 reveals the transparent HWND (zero
                // stale-frame flash on re-open).
                if emit_state {
                    let _ = app.emit(EVENT_STATE, &state);
                }
                capsule.set_locale(state.ui_language);

                // 2. Show/hide/place overlay.
                let starting_from_idle =
                    last_phase == Phase::Idle && (state.phase != Phase::Idle || fresh_outcome);
                if needs_placement(
                    desired_capsule,
                    last_capsule,
                    last_position != Some(position),
                    starting_from_idle,
                ) {
                    capsule.show(desired_capsule, position);
                    last_capsule = Some(desired_capsule);
                    if desired_capsule != Capsule::Hidden {
                        last_position = Some(position);
                    }
                } else if last_capsule != Some(desired_capsule) {
                    capsule.update_state_only(desired_capsule);
                    last_capsule = Some(desired_capsule);
                }

                // 3. O(1) Escape hook update only when state changes.
                let want_escape = active && escape_enabled;
                if last_escape != Some(want_escape) {
                    hotkey::set_escape_active(&app, want_escape);
                    last_escape = Some(want_escape);
                }

                // 4. Subtle non-blocking earcons when enabled.
                if sound_enabled {
                    use crate::platform::{Earcon, play_earcon};
                    let is_error_outcome = fresh_outcome
                        && match state.last_outcome.as_ref() {
                            Some(TakeOutcome::Refused { .. }) => true,
                            Some(TakeOutcome::Interrupted { reason, .. }) => {
                                *reason != InterruptReason::DurationLimit
                            }
                            _ => false,
                        };
                    if is_error_outcome {
                        play_earcon(Earcon::Error);
                    } else if last_phase != Phase::Listening && state.phase == Phase::Listening {
                        play_earcon(Earcon::Start);
                    } else if last_phase == Phase::Listening
                        && matches!(state.phase, Phase::Finalizing | Phase::Idle)
                        && !matches!(state.last_outcome, Some(TakeOutcome::Cancelled))
                    {
                        play_earcon(Earcon::Stop);
                    }
                }

                // 5. Dynamic tray tooltip and enabled menu items.
                tray.update(&state);

                last_phase = state.phase;
                last_outcome_seq = state.outcome_seq;

                // Wait for the next state change, live settings update, overlay
                // notification, or outcome hide timeout.
                enum Wake {
                    State(Result<(), tokio::sync::watch::error::RecvError>),
                    Settings,
                    OverlayReady,
                    OverlayCleared,
                    HideTimeout,
                }
                loop {
                    let deadline = async {
                        match closing {
                            Some(closing) => tokio::time::sleep_until(closing.deadline).await,
                            None => std::future::pending().await,
                        }
                    };
                    let wake = tokio::select! {
                        r = rx.changed() => Wake::State(r),
                        _ = settings_notify.notified() => Wake::Settings,
                        _ = overlay_ready_notify.notified() => Wake::OverlayReady,
                        _ = overlay_cleared_notify.notified() => Wake::OverlayCleared,
                        _ = deadline => Wake::HideTimeout,
                    };
                    match wake {
                        Wake::State(Ok(())) => {
                            emit_state = true;
                            break;
                        }
                        Wake::State(Err(_)) => return,
                        Wake::Settings => {
                            emit_state = false;
                            break;
                        }
                        Wake::OverlayReady => {
                            if let Some(closing) = &mut closing {
                                closing.deadline =
                                    Instant::now() + OUTCOME_VISIBLE + CLEARED_WATCHDOG;
                            }
                        }
                        Wake::OverlayCleared
                            if closing.is_none_or(|c| Instant::now() < c.cleared_from) => {}
                        Wake::OverlayCleared | Wake::HideTimeout => {
                            closing = None;
                            if last_capsule != Some(Capsule::Hidden) {
                                capsule.show(Capsule::Hidden, position);
                                last_capsule = Some(Capsule::Hidden);
                            }
                        }
                    }
                }
            }
        });
    }

    // Level relay: completely idle when not listening; while listening, follows
    // the controller's own cadence, targeting the overlay always and the main
    // window only when visible (known without a round trip to the UI thread).
    {
        let main_visible = app
            .try_state::<super::AppState>()
            .map(|state| state.main_window_visible.clone())
            .unwrap_or_else(|| Arc::new(AtomicBool::new(true)));
        let mut state_rx = controller.state();
        let mut level_rx = controller.level();
        tauri::async_runtime::spawn(async move {
            let mut sent_nonzero = false;
            loop {
                let listening = state_rx.borrow_and_update().phase == Phase::Listening;
                if !listening {
                    if sent_nonzero {
                        sent_nonzero = false;
                        capsule.level(0.0);
                        let _ = app.emit_to(super::overlay::OVERLAY_WINDOW, EVENT_LEVEL, 0.0_f32);
                        if main_visible.load(Ordering::Acquire) {
                            let _ = app.emit_to(super::MAIN_WINDOW, EVENT_LEVEL, 0.0_f32);
                        }
                    }
                    if state_rx.changed().await.is_err() {
                        break;
                    }
                    continue;
                }
                loop {
                    tokio::select! {
                        biased;
                        changed = state_rx.changed() => {
                            match changed {
                                Ok(()) if state_rx.borrow_and_update().phase == Phase::Listening => {}
                                Ok(()) => break,
                                Err(_) => return,
                            }
                        }
                        changed = level_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            let level = *level_rx.borrow_and_update();
                            if level > 0.0 || sent_nonzero {
                                sent_nonzero = level > 0.0;
                                capsule.level(level);
                                let _ = app.emit_to(
                                    super::overlay::OVERLAY_WINDOW,
                                    EVENT_LEVEL,
                                    level,
                                );
                                if main_visible.load(Ordering::Acquire) {
                                    let _ = app.emit_to(super::MAIN_WINDOW, EVENT_LEVEL, level);
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::RefusalReason;

    #[test]
    fn the_bar_is_placed_once_per_take() {
        use Capsule::*;
        assert!(needs_placement(Preparing, None, true, true));
        for (last, next) in [
            (Preparing, Listening),
            (Listening, Processing),
            (Processing, Inserted),
        ] {
            assert!(!needs_placement(next, Some(last), false, false));
        }
        // A new take or a new refusal over the previous flash, or a new setting.
        assert!(needs_placement(Preparing, Some(Inserted), false, true));
        assert!(needs_placement(
            RefusedLocked,
            Some(RefusedLocked),
            false,
            true
        ));
        assert!(needs_placement(Listening, Some(Listening), true, false));
        assert!(needs_placement(Hidden, Some(Inserted), false, false));
        assert!(!needs_placement(Hidden, Some(Hidden), true, false));
        assert!(!needs_placement(Hidden, None, true, false));
    }

    #[test]
    fn the_page_report_hides_the_bar_before_the_watchdog() {
        let now = Instant::now();
        for (outcome, flash) in [
            (TakeOutcome::Inserted, OUTCOME_INSERTED_VISIBLE),
            (TakeOutcome::NoText, OUTCOME_VISIBLE),
        ] {
            let overlay = Closing::after_outcome(&outcome, true, now);
            assert!(overlay.cleared_from > now, "a late report is ignored");
            assert!(overlay.cleared_from < now + flash);
            assert_eq!(overlay.deadline, now + flash + CLEARED_WATCHDOG);
            // The native capsule reports nothing.
            let native = Closing::after_outcome(&outcome, false, now);
            assert_eq!(native.deadline, now + flash);
        }
        assert_eq!(Closing::fading(now).cleared_from, now);
    }

    #[test]
    fn a_locked_session_has_its_own_label() {
        let capsule = Capsule::for_outcome(&TakeOutcome::Refused {
            reason: RefusalReason::SessionLocked,
        });
        assert_eq!(capsule, Capsule::RefusedLocked);
        assert_eq!(capsule.label(Locale::Fr), "Session verrouillée");
        assert_eq!(capsule.label(Locale::En), "Session locked");
    }
}
