//! Global shortcuts: on Windows, a single persistent `WH_KEYBOARD_LL` hook
//! (`KeyboardHook`) handles both combo/single-key Push-to-Talk bindings and
//! O(1) atomic Escape cancellation without spawning threads. On Linux,
//! `LinuxKeyboardHook` plays the same role over XInput2, evdev or the desktop
//! portal. On macOS, `MacKeyboardHook` uses a `CGEventTap`. Other platforms
//! fall back to `tauri-plugin-global-shortcut`.

use super::AppState;
use crate::i18n::{Locale, t};
use tauri::{AppHandle, Manager, Runtime};

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use crate::model::KeyEdge;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
const ESCAPE: &str = "Escape";
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
static ESCAPE_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Validate a dictation shortcut against Sambler's safety policy:
/// reserved Windows-key combos (other than `Ctrl+Win`), F12, bare left
/// modifiers, bare printable keys, Escape, and Ctrl+Alt (AltGr on AZERTY) are
/// refused.
///
/// On Windows and Linux, accepts the 2-key `Ctrl+Win` chord, classic combos
/// (`Alt+Space`, `Ctrl+Shift+F2`, …) and dedicated single-key Push-to-Talk
/// triggers (`RightCtrl`, `RightAlt`, `RightShift`, `CapsLock`, `F13`–`F24`).
#[allow(dead_code)]
pub fn check_policy(accelerator: &str) -> Result<(), String> {
    check_policy_for(accelerator, Locale::Fr)
}

pub fn check_policy_for(accelerator: &str, locale: Locale) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::platform::windows::keyboard::validate_shortcut_for(accelerator, locale)
    }
    #[cfg(target_os = "linux")]
    {
        crate::platform::linux::keyboard::validate_shortcut_for(accelerator, locale)
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::keyboard::validate_shortcut_for(accelerator, locale)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        check_policy_non_windows(accelerator, locale).map(|_| ())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn check_policy_non_windows(accelerator: &str, locale: Locale) -> Result<Shortcut, String> {
    let shortcut: Shortcut = accelerator
        .parse()
        .map_err(|_| t(locale, "raccourci illisible", "invalid shortcut").to_string())?;
    let upper = accelerator.to_ascii_uppercase();
    let parts: Vec<&str> = upper.split('+').map(str::trim).collect();
    let has = |names: &[&str]| parts.iter().any(|p| names.contains(p));
    if has(&["SUPER", "WIN", "META", "CMD", "COMMAND"]) {
        return Err(t(
            locale,
            "les combinaisons avec la touche Windows sont réservées",
            "combinations with the Windows key are reserved",
        )
        .into());
    }
    if has(&["CTRL", "CONTROL"]) && has(&["ALT", "OPTION"]) {
        return Err(t(
            locale,
            "Ctrl+Alt sert à AltGr sur certains claviers",
            "Ctrl+Alt is used for AltGr on some keyboards",
        )
        .into());
    }
    if parts.last().is_some_and(|k| *k == "F12") {
        return Err(t(
            locale,
            "F12 est réservée au débogage par Windows",
            "F12 is reserved for debugging by Windows",
        )
        .into());
    }
    Ok(shortcut)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn bind_dictation<R: Runtime>(
    app: &AppHandle<R>,
    accelerator: &str,
    locale: Locale,
) -> Result<(), String> {
    let shortcut = check_policy_non_windows(accelerator, locale)?;
    app.global_shortcut()
        .on_shortcut(shortcut, |app, _shortcut, event| {
            let edge = match event.state {
                ShortcutState::Pressed => KeyEdge::Pressed,
                ShortcutState::Released => KeyEdge::Released,
            };
            if let Some(state) = app.try_state::<AppState>() {
                if edge == KeyEdge::Pressed {
                    state.mic_test.stop();
                }
                state.controller.hotkey(edge);
            }
        })
        .map_err(|e| e.to_string())
}

/// Replace the dictation shortcut. On failure the previous binding stays active.
pub fn rebind_dictation<R: Runtime>(
    app: &AppHandle<R>,
    old: &str,
    new: &str,
    locale: Locale,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        check_policy_for(new, locale)?;
        let Some(state) = app.try_state::<AppState>() else {
            return Err(t(
                locale,
                "état applicatif indisponible",
                "application state unavailable",
            )
            .into());
        };
        let Some(hook) = &state.keyboard_hook else {
            return Err(t(
                locale,
                "crochet clavier indisponible",
                "keyboard hook unavailable",
            )
            .into());
        };
        if !hook.is_active() {
            return Err(t(locale, "crochet clavier inactif", "keyboard hook inactive").into());
        }
        if old.eq_ignore_ascii_case(new) {
            return Ok(());
        }
        hook.rebind_for(new, locale)
    }
    #[cfg(target_os = "linux")]
    {
        check_policy_for(new, locale)?;
        let Some(state) = app.try_state::<AppState>() else {
            return Err(t(
                locale,
                "état applicatif indisponible",
                "application state unavailable",
            )
            .into());
        };
        let Some(hook) = &state.linux_keyboard_hook else {
            return Err(t(
                locale,
                "surveillance du clavier indisponible",
                "keyboard monitoring unavailable",
            )
            .into());
        };
        // An inactive hook still accepts the change: it applies as soon as a
        // backend is available (input permissions, desktop portal).
        if old.eq_ignore_ascii_case(new) {
            return Ok(());
        }
        hook.rebind_for(new, locale)
    }
    #[cfg(target_os = "macos")]
    {
        check_policy_for(new, locale)?;
        let Some(state) = app.try_state::<AppState>() else {
            return Err(t(
                locale,
                "état applicatif indisponible",
                "application state unavailable",
            )
            .into());
        };
        let Some(hook) = &state.mac_keyboard_hook else {
            return Err(t(
                locale,
                "surveillance du clavier indisponible",
                "keyboard monitoring unavailable",
            )
            .into());
        };
        // An inactive hook (e.g. awaiting Accessibility permission) still
        // accepts the change and applies it once permission is granted.
        if old.eq_ignore_ascii_case(new) {
            return Ok(());
        }
        hook.rebind_for(new, locale)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        if old.eq_ignore_ascii_case(new) {
            return Ok(());
        }
        check_policy_non_windows(new, locale)?;
        if let Ok(old_shortcut) = old.parse::<Shortcut>() {
            let _ = app.global_shortcut().unregister(old_shortcut);
        }
        match bind_dictation(app, new, locale) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = bind_dictation(app, old, locale);
                Err(error)
            }
        }
    }
}

/// Arm or disarm global Escape cancellation while a take is active.
/// On Windows, Linux and macOS this is a lock-free O(1) atomic toggle on the
/// persistent hook.
pub fn set_escape_active<R: Runtime>(app: &AppHandle<R>, active: bool) {
    #[cfg(windows)]
    {
        if let Some(state) = app.try_state::<AppState>()
            && let Some(hook) = &state.keyboard_hook
        {
            hook.set_escape_active(active);
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(state) = app.try_state::<AppState>()
            && let Some(hook) = &state.linux_keyboard_hook
        {
            hook.set_escape_active(active);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(state) = app.try_state::<AppState>()
            && let Some(hook) = &state.mac_keyboard_hook
        {
            hook.set_escape_active(active);
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let shortcuts = app.global_shortcut();
        if active && !ESCAPE_REGISTERED.load(Ordering::SeqCst) {
            let ok = shortcuts
                .on_shortcut(ESCAPE, |app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        if let Some(state) = app.try_state::<AppState>() {
                            state.controller.cancel(None);
                        }
                    }
                })
                .is_ok();
            ESCAPE_REGISTERED.store(ok, Ordering::SeqCst);
        } else if !active && ESCAPE_REGISTERED.swap(false, Ordering::SeqCst) {
            let _ = shortcuts.unregister(ESCAPE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check_policy;

    #[test]
    fn default_shortcut_is_accepted() {
        #[cfg(any(windows, target_os = "linux"))]
        {
            assert!(check_policy("Ctrl+Win").is_ok());
            assert!(check_policy("Win+Ctrl").is_ok());
            assert!(check_policy("Ctrl+Super").is_ok());
        }
        #[cfg(target_os = "macos")]
        {
            assert!(check_policy("Ctrl+Cmd").is_ok());
            assert!(check_policy("Cmd+Ctrl").is_ok());
            assert!(check_policy("Ctrl+Command").is_ok());
        }
        assert!(check_policy("Ctrl+Shift+F2").is_ok());
        assert!(check_policy("Alt+Space").is_ok());
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn single_key_push_to_talk_shortcuts_are_accepted() {
        for key in [
            "RightCtrl",
            "RightAlt",
            "RightShift",
            "CapsLock",
            "F13",
            "F20",
        ] {
            assert!(check_policy(key).is_ok(), "expected {key} to be accepted");
        }
        #[cfg(any(windows, target_os = "linux"))]
        assert!(check_policy("F24").is_ok());
        #[cfg(target_os = "macos")]
        for key in ["RightOption", "RightCmd"] {
            assert!(check_policy(key).is_ok(), "expected {key} to be accepted");
        }
    }

    #[test]
    fn reserved_combinations_are_refused() {
        assert!(check_policy("Super+H").is_err());
        assert!(check_policy("Ctrl+Alt+D").is_err());
        assert!(check_policy("Shift+F12").is_err());
        assert!(check_policy("Ctrl+").is_err());
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            assert!(check_policy("LeftCtrl").is_err());
            assert!(check_policy("A").is_err());
            assert!(check_policy("Ctrl+Escape").is_err());
            assert!(check_policy("Alt+F4").is_err());
            assert!(check_policy("Alt+Tab").is_err());
            assert!(check_policy("Shift+Space").is_err());
            assert!(check_policy("Ctrl+CapsLock").is_err());
            assert!(check_policy("Ctrl+A").is_err());
            assert!(check_policy("Shift+1").is_err());
        }
    }
}
