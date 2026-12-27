//! Forwards controller state to the WebViews (main window and floating bar),
//! shows or hides the floating bar, plays acoustic earcons, updates the tray,
//! and manages the Escape hook. State and level are "latest wins" watches, so
//! a slow WebView never delays the controller.

use super::{hotkey, tray::TrayControls};
use crate::controller::ControllerHandle;
use crate::i18n::{Locale, t};
use crate::ipc::{
    EVENT_LEVEL, EVENT_OVERLAY_READY, EVENT_STATE, InterruptReason, Phase, TakeOutcome,
};
use crate::settings::IndicatorPosition;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};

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
                "Champ protégé : micro non ouvert",
                "Protected field: mic not opened",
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
        }
    }

    fn for_outcome(outcome: &TakeOutcome) -> Capsule {
        use crate::ipc::RefusalReason;
        match outcome {
            TakeOutcome::Inserted => Capsule::Inserted,
            TakeOutcome::CopiedToClipboard => Capsule::CopiedToClipboard,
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
            },
        }
    }
}

/// How long an outcome stays visible in the bar before the HWND is hidden:
/// matches the JS flash duration plus 500 ms headroom for the spring fade-out.
const OUTCOME_VISIBLE: Duration = Duration::from_millis(3000);
const OUTCOME_INSERTED_VISIBLE: Duration = Duration::from_millis(1850);
const LEVEL_INTERVAL: Duration = Duration::from_millis(16);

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

fn main_window_visible<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window(super::MAIN_WINDOW)
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

pub fn start<R: Runtime>(app: AppHandle<R>, controller: ControllerHandle, tray: TrayControls<R>) {
    let overlay_ready_notify = std::sync::Arc::new(tokio::sync::Notify::new());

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
            .unwrap_or_else(|| std::sync::Arc::new(tokio::sync::Notify::new()));
        let overlay_ready_notify = overlay_ready_notify.clone();
        tauri::async_runtime::spawn(async move {
            let mut last_capsule: Option<Capsule> = None;
            let mut last_position: Option<IndicatorPosition> = None;
            let mut last_escape: Option<bool> = None;
            let mut last_phase = Phase::Idle;
            let mut last_outcome_seq: u64 = 0;
            let mut hide_at: Option<tokio::time::Instant> = None;
            let mut emit_state = true;
            loop {
                let state = rx.borrow_and_update().clone();
                let active = state.phase != Phase::Idle;
                let (escape_enabled, sound_enabled, position) = read_indicator_prefs(&app);
                let fresh_outcome =
                    state.last_outcome.is_some() && state.outcome_seq != last_outcome_seq;

                let desired_capsule = match state.phase {
                    Phase::Preparing => {
                        hide_at = None;
                        Capsule::Preparing
                    }
                    Phase::Listening => {
                        hide_at = None;
                        Capsule::Listening
                    }
                    Phase::Finalizing => {
                        hide_at = None;
                        Capsule::Processing
                    }
                    Phase::Idle => {
                        if fresh_outcome {
                            let visible_for = match state.last_outcome {
                                Some(TakeOutcome::Inserted) => OUTCOME_INSERTED_VISIBLE,
                                _ => OUTCOME_VISIBLE,
                            };
                            hide_at = Some(tokio::time::Instant::now() + visible_for);
                            state
                                .last_outcome
                                .as_ref()
                                .map_or(Capsule::Hidden, Capsule::for_outcome)
                        } else if hide_at.is_some() {
                            last_capsule.unwrap_or(Capsule::Hidden)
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
                // In NearCursor mode, anchor once when transitioning from Hidden,
                // changing position, or starting a new take / fresh Idle refusal
                // (so Preparing -> Listening -> Processing -> Inserted stays calm
                // without teleporting 4x, while repeated refusals reposition).
                let was_hidden = last_capsule.is_none_or(|c| c == Capsule::Hidden);
                let position_changed = last_position != Some(position);
                let starting_from_idle =
                    last_phase == Phase::Idle && (state.phase != Phase::Idle || fresh_outcome);
                let needs_placement = if desired_capsule == Capsule::Hidden {
                    !was_hidden
                } else if position == IndicatorPosition::NearCursor {
                    was_hidden || position_changed || starting_from_idle
                } else {
                    last_capsule != Some(desired_capsule) || position_changed || starting_from_idle
                };
                if needs_placement {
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
                // mount notification, or outcome hide timeout.
                enum Wake {
                    State(Result<(), tokio::sync::watch::error::RecvError>),
                    Settings,
                    OverlayReady,
                    HideTimeout,
                }
                loop {
                    let wake = match hide_at {
                        Some(deadline) => {
                            tokio::select! {
                                r = rx.changed() => Wake::State(r),
                                _ = settings_notify.notified() => Wake::Settings,
                                _ = overlay_ready_notify.notified() => Wake::OverlayReady,
                                _ = tokio::time::sleep_until(deadline) => Wake::HideTimeout,
                            }
                        }
                        None => {
                            tokio::select! {
                                r = rx.changed() => Wake::State(r),
                                _ = settings_notify.notified() => Wake::Settings,
                                _ = overlay_ready_notify.notified() => Wake::OverlayReady,
                            }
                        }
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
                            if hide_at.is_some() {
                                hide_at = Some(tokio::time::Instant::now() + OUTCOME_VISIBLE);
                            }
                        }
                        Wake::HideTimeout => {
                            hide_at = None;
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

    // Level relay: completely idle when not listening; clean 60 Hz (16 ms) while
    // listening, targeting the overlay always and the main window only when visible.
    {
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
                        if main_window_visible(&app) {
                            let _ = app.emit_to(super::MAIN_WINDOW, EVENT_LEVEL, 0.0_f32);
                        }
                    }
                    if state_rx.changed().await.is_err() {
                        break;
                    }
                    continue;
                }
                let mut tick = tokio::time::interval(LEVEL_INTERVAL);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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
                        _ = tick.tick() => {
                            let level = *level_rx.borrow_and_update();
                            if level > 0.0 || sent_nonzero {
                                sent_nonzero = level > 0.0;
                                capsule.level(level);
                                let _ = app.emit_to(
                                    super::overlay::OVERLAY_WINDOW,
                                    EVENT_LEVEL,
                                    level,
                                );
                                if main_window_visible(&app) {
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
