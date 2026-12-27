//! Notification-area icon and menu: open, dictate into Sambler, copy last
//! dictation, cancel, quit, with dynamic tooltip and enabled states.

use super::{AppState, show_main_window};
use crate::ipc::{Availability, Phase, UiState};
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Runtime};

const TRAY_ID: &str = "sambler";

#[derive(Clone, Copy, PartialEq, Eq)]
struct TraySnapshot {
    tooltip: &'static str,
    cancel_enabled: bool,
    copy_enabled: bool,
}

/// Live handles allowing `relay` to update the tray tooltip and item enabled
/// states cleanly without rebuilding the menu.
pub struct TrayControls<R: Runtime> {
    tray: TrayIcon<R>,
    cancel: MenuItem<R>,
    copy_last: MenuItem<R>,
    last: Mutex<Option<TraySnapshot>>,
}

impl<R: Runtime> TrayControls<R> {
    pub fn update(&self, state: &UiState) {
        let tooltip = match state.phase {
            Phase::Listening => "Sambler — Écoute en cours",
            Phase::Preparing => "Sambler — Préparation",
            Phase::Finalizing => "Sambler — Traitement",
            Phase::Idle => match state.availability {
                Availability::Ready => "Sambler — Disponible",
                Availability::Connecting => "Sambler — Connexion…",
                Availability::NeedsConsent
                | Availability::NeedsAccess
                | Availability::Unavailable { .. } => "Sambler — Indisponible",
            },
        };
        let next = TraySnapshot {
            tooltip,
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

        if prev.is_none_or(|p| p.tooltip != next.tooltip) {
            let _ = self.tray.set_tooltip(Some(next.tooltip));
        }
        if prev.is_none_or(|p| p.cancel_enabled != next.cancel_enabled) {
            let _ = self.cancel.set_enabled(next.cancel_enabled);
        }
        if prev.is_none_or(|p| p.copy_enabled != next.copy_enabled) {
            let _ = self.copy_last.set_enabled(next.copy_enabled);
        }
    }
}

pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<TrayControls<R>> {
    let open = MenuItem::with_id(app, "open", "Ouvrir Sambler", true, None::<&str>)?;
    let dictate = MenuItem::with_id(app, "dictate", "Dicter dans Sambler", true, None::<&str>)?;
    let copy_last = MenuItem::with_id(
        app,
        "copy_last",
        "Copier la dernière dictée",
        false,
        None::<&str>,
    )?;
    let cancel = MenuItem::with_id(app, "cancel", "Annuler la dictée", false, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quitter Sambler", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&open, &dictate, &copy_last, &cancel, &separator, &quit],
    )?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Sambler — Connexion…")
        .menu(&menu)
        .show_menu_on_left_click(false)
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
                            #[cfg(windows)]
                            {
                                let sound_enabled = app
                                    .try_state::<AppState>()
                                    .and_then(|s| s.settings.lock().ok().map(|s| s.indicator.sound))
                                    .unwrap_or(false);
                                if sound_enabled {
                                    use crate::platform::windows::sound::{Earcon, play};
                                    play(Earcon::Error);
                                }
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
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let tray = builder.build(app)?;
    Ok(TrayControls {
        tray,
        cancel,
        copy_last,
        last: Mutex::new(None),
    })
}
