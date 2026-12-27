//! Notification-area icon and menu: open, dictate into Sambler, copy last
//! dictation, cancel, quit, with dynamic localized tooltip, labels and enabled
//! states.

use super::{AppState, show_main_window};
use crate::i18n::{Locale, t};
use crate::ipc::{Availability, Phase, UiState};
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Manager, Runtime};

const TRAY_ID: &str = "sambler";

#[derive(Clone, Copy, PartialEq, Eq)]
struct TraySnapshot {
    locale: Locale,
    tooltip: &'static str,
    dictate_enabled: bool,
    cancel_enabled: bool,
    copy_enabled: bool,
}

fn label_open(locale: Locale) -> &'static str {
    t(locale, "Ouvrir Sambler", "Open Sambler")
}

fn label_dictate(locale: Locale) -> &'static str {
    t(locale, "Dicter dans Sambler", "Dictate in Sambler")
}

fn label_copy_last(locale: Locale) -> &'static str {
    t(locale, "Copier la dernière dictée", "Copy last dictation")
}

fn label_cancel(locale: Locale) -> &'static str {
    t(locale, "Annuler la dictée", "Cancel dictation")
}

fn label_quit(locale: Locale) -> &'static str {
    t(locale, "Quitter Sambler", "Quit Sambler")
}

fn tooltip_for(state: &UiState) -> &'static str {
    let locale = state.ui_language;
    match state.phase {
        Phase::Listening => t(locale, "Sambler — Écoute en cours", "Sambler — Listening"),
        Phase::Preparing => t(locale, "Sambler — Préparation", "Sambler — Preparing"),
        Phase::Finalizing => t(locale, "Sambler — Traitement", "Sambler — Processing"),
        Phase::Idle => match state.availability {
            Availability::Ready => t(locale, "Sambler — Disponible", "Sambler — Ready"),
            Availability::Connecting => t(locale, "Sambler — Connexion…", "Sambler — Connecting…"),
            Availability::NeedsConsent
            | Availability::NeedsAccess
            | Availability::Unavailable { .. } => {
                t(locale, "Sambler — Indisponible", "Sambler — Unavailable")
            }
        },
    }
}

/// Live handles allowing `relay` to update the tray tooltip, menu labels, and
/// item enabled states cleanly without rebuilding the menu.
pub struct TrayControls<R: Runtime> {
    tray: TrayIcon<R>,
    open: MenuItem<R>,
    dictate: MenuItem<R>,
    copy_last: MenuItem<R>,
    cancel: MenuItem<R>,
    quit: MenuItem<R>,
    menu_locale: Mutex<Locale>,
    last: Mutex<Option<TraySnapshot>>,
}

impl<R: Runtime> TrayControls<R> {
    pub fn update(&self, state: &UiState) {
        let locale = state.ui_language;
        let next = TraySnapshot {
            locale,
            tooltip: tooltip_for(state),
            dictate_enabled: state.phase == Phase::Idle,
            cancel_enabled: state.phase != Phase::Idle,
            copy_enabled: state.recent_count > 0 && state.draft.is_some(),
        };
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(next) {
            return;
        }
        let prev = *last;
        *last = Some(next);
        drop(last);

        let locale_changed = {
            let mut current_locale = self.menu_locale.lock().unwrap_or_else(|e| e.into_inner());
            if *current_locale != locale {
                *current_locale = locale;
                true
            } else {
                false
            }
        };
        if locale_changed {
            let _ = self.open.set_text(label_open(locale));
            let _ = self.dictate.set_text(label_dictate(locale));
            let _ = self.copy_last.set_text(label_copy_last(locale));
            let _ = self.cancel.set_text(label_cancel(locale));
            let _ = self.quit.set_text(label_quit(locale));
        }

        if prev.is_none_or(|p| p.tooltip != next.tooltip) {
            let _ = self.tray.set_tooltip(Some(next.tooltip));
        }
        if prev.is_none_or(|p| p.dictate_enabled != next.dictate_enabled) {
            let _ = self.dictate.set_enabled(next.dictate_enabled);
        }
        if prev.is_none_or(|p| p.cancel_enabled != next.cancel_enabled) {
            let _ = self.cancel.set_enabled(next.cancel_enabled);
        }
        if prev.is_none_or(|p| p.copy_enabled != next.copy_enabled) {
            let _ = self.copy_last.set_enabled(next.copy_enabled);
        }
    }
}

pub fn create<R: Runtime>(
    app: &AppHandle<R>,
    initial_locale: Locale,
) -> tauri::Result<TrayControls<R>> {
    let open = MenuItem::with_id(app, "open", label_open(initial_locale), true, None::<&str>)?;
    let dictate = MenuItem::with_id(
        app,
        "dictate",
        label_dictate(initial_locale),
        true,
        None::<&str>,
    )?;
    let copy_last = MenuItem::with_id(
        app,
        "copy_last",
        label_copy_last(initial_locale),
        false,
        None::<&str>,
    )?;
    let cancel = MenuItem::with_id(
        app,
        "cancel",
        label_cancel(initial_locale),
        false,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", label_quit(initial_locale), true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&open, &dictate, &copy_last, &cancel, &separator, &quit],
    )?;

    let initial_tooltip = t(
        initial_locale,
        "Sambler — Connexion…",
        "Sambler — Connecting…",
    );
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(initial_tooltip)
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main_window(app),
            "dictate" => {
                show_main_window(app);
                if let Some(state) = app.try_state::<AppState>() {
                    state.mic_test.stop();
                    state.controller.dictate_in_sambler();
                }
            }
            "copy_last" => {
                if let Some(state) = app.try_state::<AppState>() {
                    let controller = state.controller.clone();
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if controller.copy_draft(None).await.is_err() {
                            let sound_enabled = app
                                .try_state::<AppState>()
                                .and_then(|s| s.settings.lock().ok().map(|s| s.indicator.sound))
                                .unwrap_or(false);
                            if sound_enabled {
                                crate::platform::play_earcon(crate::platform::Earcon::Error);
                            }
                            show_main_window(&app);
                        }
                    });
                }
            }
            "cancel" => {
                if let Some(state) = app.try_state::<AppState>() {
                    state.controller.cancel(None);
                }
            }
            "quit" => app.exit(0),
            _ => {}
        });
    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    }
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let tray = builder.build(app)?;
    Ok(TrayControls {
        tray,
        open,
        dictate,
        copy_last,
        cancel,
        quit,
        menu_locale: Mutex::new(initial_locale),
        last: Mutex::new(None),
    })
}
