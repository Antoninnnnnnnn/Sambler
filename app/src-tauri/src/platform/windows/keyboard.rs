//! Native Windows persistent low-level keyboard hook (`WH_KEYBOARD_LL`) for
//! dictation shortcut detection (both combos and single-key Push-to-Talk) and
//! zero-cost atomic Escape cancellation.
//!
//! Architecture:
//! - One persistent message-pump thread (`sambler-kbd-hook`, elevated to
//!   `THREAD_PRIORITY_ABOVE_NORMAL`) running the `WH_KEYBOARD_LL` hook.
//! - One persistent dispatcher thread (`sambler-kbd-dispatch`) invoking the
//!   caller's `on_shortcut` and `on_cancel` callbacks off the hook thread.
//! - The hook callback is strictly lock-free and allocation-free (< 10 µs): it
//!   only updates thread-local state and atomics, pushing ordered events into a
//!   fixed-size lock-free SPSC ring buffer and unparking the dispatcher thread.
//!
//! Privacy rule: never logs or prints keystrokes or user text.

use crate::i18n::{Locale, t};
use crate::model::KeyEdge;
use std::{
    cell::RefCell,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle, Thread},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{
            GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        },
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetKeyState, GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD,
            KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, LASTINPUTINFO,
            SendInput, VIRTUAL_KEY, VK_ADD, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DECIMAL, VK_DELETE,
            VK_DIVIDE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F4, VK_F11, VK_F12, VK_F13, VK_F24,
            VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
            VK_MULTIPLY, VK_NEXT, VK_NUMPAD0, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5,
            VK_OEM_6, VK_OEM_7, VK_OEM_102, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS,
            VK_PAUSE, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN,
            VK_SCROLL, VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetMessageW, HC_ACTION,
            HHOOK, KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, PM_NOREMOVE,
            PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
            WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
        },
    },
};

const WM_APP_REINSTALL: u32 = WM_APP + 10;

/// Windows silently removes a low-level hook whose callback once ran late, and
/// reports nothing. Check at this period...
const HOOK_CHECK_PERIOD_MS: u32 = 30_000;
/// ...and renew the hook when it saw no key for this long although the session
/// did receive input meanwhile.
const HOOK_SILENCE_MS: u64 = 60_000;

/// Longest gap between two downs of one held key: the slowest auto-repeat delay
/// is 1 s. A later down is a new press whose key-up was lost.
const HELD_REPEAT_GAP_MS: u64 = 1_500;

/// Unassigned virtual key code (`0xE8`, standard Windows menu/Start/layout-chord mask key).
/// Sending a synthetic KEYDOWN+KEYUP of this unassigned VK on the dispatcher thread while
/// `Win`, `Ctrl+Shift`, or `Alt` is held prevents Windows from interpreting the swallowed
/// hotkey chord as a bare `Win` Start Menu tap, bare `Ctrl+Shift` layout switch, or bare
/// `Alt` menu activation.
const VK_CHORD_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Scan code emitted by Windows for the synthetic `VK_LCONTROL` accompanying
/// physical Right Alt (AltGr) on AZERTY and other European keyboard layouts.
const ALTGR_FAKE_LCTRL_SCANCODE: u32 = 0x021D;

/// Time window (ms) after a `ModifierChord` (`Ctrl+Win`) activates during which
/// pressing a non-modifier, non-Escape key aborts dictation and replays the
/// swallowed modifier so native shortcuts (`Ctrl+Win+D/←/→/F4/V`) work intact.
const CHORD_ABORT_WINDOW_MS: u64 = 1000;

// Modifier bitmask for `ShortcutSpec` combos and modifier chords.
pub const MOD_CTRL: u8 = 1 << 0;
pub const MOD_SHIFT: u8 = 1 << 1;
pub const MOD_ALT: u8 = 1 << 2;
pub const MOD_WIN: u8 = 1 << 3;

// Physical modifier tracking bits (distinguishing left vs right).
const BIT_LCTRL: u8 = 1 << 0;
const BIT_RCTRL: u8 = 1 << 1;
const BIT_LSHIFT: u8 = 1 << 2;
const BIT_RSHIFT: u8 = 1 << 3;
const BIT_LALT: u8 = 1 << 4;
const BIT_RALT: u8 = 1 << 5;
const BIT_LWIN: u8 = 1 << 6;
const BIT_RWIN: u8 = 1 << 7;

const SPEC_KIND_NONE: u8 = 0;
const SPEC_KIND_COMBO: u8 = 1;
const SPEC_KIND_SINGLE: u8 = 2;
const SPEC_KIND_MOD_CHORD: u8 = 3;

/// Parsed dictation shortcut specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutSpec {
    /// Traditional modifier+key combination (e.g. `Ctrl+Shift+F2`, `Alt+Space`).
    Combo { mods: u8, trigger_vk: u16 },
    /// Dedicated single-key Push-to-Talk binding (`RightCtrl`, `RightAlt`,
    /// `RightShift`, `CapsLock`, `F13`–`F24`).
    SingleKey { vk: u16 },
    /// 2-modifier Push-to-Talk chord (`Ctrl+Win`, in either press order).
    ModifierChord { mods: u8 },
}

impl ShortcutSpec {
    pub fn is_single_key(self) -> bool {
        matches!(self, Self::SingleKey { .. })
    }

    pub fn trigger_vk(self) -> u16 {
        match self {
            Self::Combo { trigger_vk, .. } => trigger_vk,
            Self::SingleKey { vk } => vk,
            Self::ModifierChord { .. } => 0,
        }
    }

    pub fn modifiers(self) -> u8 {
        match self {
            Self::Combo { mods, .. } | Self::ModifierChord { mods } => mods,
            Self::SingleKey { .. } => 0,
        }
    }

    fn pack(spec: Option<Self>) -> u64 {
        let (kind, mods, vk) = match spec {
            None => (SPEC_KIND_NONE, 0u8, 0u16),
            Some(Self::Combo { mods, trigger_vk }) => (SPEC_KIND_COMBO, mods, trigger_vk),
            Some(Self::SingleKey { vk }) => (SPEC_KIND_SINGLE, 0u8, vk),
            Some(Self::ModifierChord { mods }) => (SPEC_KIND_MOD_CHORD, mods, 0u16),
        };
        u64::from(mods) | (u64::from(vk) << 8) | (u64::from(kind) << 24)
    }

    fn unpack(raw: u64) -> Option<Self> {
        let mods = (raw & 0xFF) as u8;
        let vk = ((raw >> 8) & 0xFFFF) as u16;
        let kind = ((raw >> 24) & 0xFF) as u8;
        match kind {
            SPEC_KIND_COMBO if mods != 0 && vk != 0 => Some(Self::Combo {
                mods,
                trigger_vk: vk,
            }),
            SPEC_KIND_SINGLE if vk != 0 => Some(Self::SingleKey { vk }),
            SPEC_KIND_MOD_CHORD if mods != 0 => Some(Self::ModifierChord { mods }),
            _ => None,
        }
    }
}

/// Returns `true` when the non-swallowed modifiers already observed by Windows
/// require a synthetic `0xE8` mask key to suppress Start Menu, Alt menu, or
/// Ctrl+Shift layout switching on key-up.
fn mods_need_chord_mask(mods: u8) -> bool {
    (mods & (MOD_WIN | MOD_ALT)) != 0 || (mods & (MOD_CTRL | MOD_SHIFT)) == (MOD_CTRL | MOD_SHIFT)
}

fn is_letter_or_digit_vk(vk: u16) -> bool {
    (u16::from(b'A')..=u16::from(b'Z')).contains(&vk)
        || (u16::from(b'0')..=u16::from(b'9')).contains(&vk)
}

fn is_win_token(up: &str) -> bool {
    matches!(
        up,
        "SUPER"
            | "WIN"
            | "WINDOWS"
            | "META"
            | "CMD"
            | "COMMAND"
            | "CMDORCTRL"
            | "LWIN"
            | "RWIN"
            | "LEFTWIN"
            | "RIGHTWIN"
            | "METALEFT"
            | "METARIGHT"
    )
}

/// Parse and validate a dictation shortcut specification.
///
/// Accepts:
/// - The 2-key modifier chord `Ctrl+Win` (in either order, e.g. `Ctrl+Win`, `Ctrl+Super`)
/// - Modifier combinations (`Alt+Space`, `Ctrl+Shift+F2`, `Shift+F9`, etc.)
/// - Dedicated single-key Push-to-Talk bindings (`RightCtrl`/`RControl`,
///   `RightAlt`/`RAlt`, `RightShift`/`RShift`, `CapsLock`, `F13`–`F24`).
///
/// Refuses unsafe Windows combinations: other `Super`/`Win` shortcuts (`Win+H`,
/// `Win+D`, `Win+Space`, …), `Ctrl+Alt` (AltGr), `F12` (Windows debugger key),
/// `Escape` (reserved for cancellation), bare printable/navigation keys without
/// modifiers, and bare left modifiers.
pub fn parse_shortcut(spec: &str) -> Result<ShortcutSpec, String> {
    parse_shortcut_for(spec, Locale::Fr)
}

pub fn parse_shortcut_for(spec: &str, locale: Locale) -> Result<ShortcutSpec, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(t(locale, "raccourci vide", "empty shortcut").into());
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(t(locale, "raccourci illisible", "invalid shortcut").into());
    }

    // Dedicated 2-key Ctrl+Win Push-to-Talk chord (Wispr-style, Start Menu masked).
    if parts.len() == 2 {
        let a = parts[0].to_ascii_uppercase();
        let b = parts[1].to_ascii_uppercase();
        let is_ctrl = |s: &str| matches!(s, "CTRL" | "CONTROL");
        let is_win = |s: &str| matches!(s, "WIN" | "WINDOWS" | "SUPER" | "META");
        if (is_ctrl(&a) && is_win(&b)) || (is_win(&a) && is_ctrl(&b)) {
            return Ok(ShortcutSpec::ModifierChord {
                mods: MOD_CTRL | MOD_WIN,
            });
        }
    }

    for part in &parts {
        let up = part.to_ascii_uppercase();
        if is_win_token(&up) {
            return Err(t(
                locale,
                "les combinaisons avec la touche Windows sont réservées",
                "combinations with the Windows key are reserved",
            )
            .into());
        }
    }

    if parts.len() == 1 {
        let up = parts[0].to_ascii_uppercase();
        return parse_single_key(&up, locale);
    }

    let mut mods = 0u8;
    for part in &parts[..parts.len() - 1] {
        let up = part.to_ascii_uppercase();
        let bit = match up.as_str() {
            "CTRL" | "CONTROL" => MOD_CTRL,
            "SHIFT" => MOD_SHIFT,
            "ALT" | "OPTION" => MOD_ALT,
            _ => return Err(t(locale, "raccourci illisible", "invalid shortcut").into()),
        };
        if (mods & bit) != 0 {
            return Err(t(locale, "modificateur en double", "duplicate modifier").into());
        }
        mods |= bit;
    }

    if mods == 0 {
        return Err(t(
            locale,
            "un raccourci doit inclure au moins un modificateur",
            "a shortcut must include at least one modifier",
        )
        .into());
    }
    if (mods & MOD_CTRL) != 0 && (mods & MOD_ALT) != 0 {
        return Err(t(
            locale,
            "Ctrl+Alt sert à AltGr sur certains claviers",
            "Ctrl+Alt is used for AltGr on some keyboards",
        )
        .into());
    }

    let key_up = parts[parts.len() - 1].to_ascii_uppercase();
    if key_up == "F12" {
        return Err(t(
            locale,
            "F12 est réservée au débogage par Windows",
            "F12 is reserved for debugging by Windows",
        )
        .into());
    }
    if matches!(key_up.as_str(), "ESCAPE" | "ESC") {
        return Err(t(
            locale,
            "Échap est réservée à l'annulation",
            "Escape is reserved for cancellation",
        )
        .into());
    }
    if matches!(key_up.as_str(), "CAPSLOCK" | "CAPS" | "CAPS_LOCK") {
        return Err(t(
            locale,
            "Verr. Maj s'utilise seule sans modificateur",
            "Caps Lock is used alone without modifiers",
        )
        .into());
    }
    let trigger_vk = parse_combo_trigger_vk(&key_up, locale)?;
    if (mods & MOD_ALT) != 0 && trigger_vk == VK_F4.0 {
        return Err(t(
            locale,
            "Alt+F4 est réservée par Windows",
            "Alt+F4 is reserved by Windows",
        )
        .into());
    }
    if (mods & MOD_ALT) != 0 && trigger_vk == VK_TAB.0 {
        return Err(t(
            locale,
            "Alt+Tab est réservée par Windows",
            "Alt+Tab is reserved by Windows",
        )
        .into());
    }
    if mods == MOD_SHIFT && trigger_vk == VK_SPACE.0 {
        return Err(t(
            locale,
            "Maj+Espace interfère avec la frappe",
            "Shift+Space interferes with typing",
        )
        .into());
    }
    if is_letter_or_digit_vk(trigger_vk) && mods.count_ones() < 2 {
        return Err(t(
            locale,
            "les lettres et chiffres exigent deux modificateurs",
            "letters and digits require two modifiers",
        )
        .into());
    }
    Ok(ShortcutSpec::Combo { mods, trigger_vk })
}

/// Validate a dictation shortcut specification without constructing a hook.
pub fn validate_shortcut(spec: &str) -> Result<(), String> {
    parse_shortcut(spec).map(|_| ())
}

/// Validate a dictation shortcut specification with localized error messages.
pub fn validate_shortcut_for(spec: &str, locale: Locale) -> Result<(), String> {
    parse_shortcut_for(spec, locale).map(|_| ())
}

fn parse_single_key(up: &str, locale: Locale) -> Result<ShortcutSpec, String> {
    match up {
        "RIGHTCTRL" | "RCONTROL" | "RCTRL" | "CONTROLRIGHT" | "CONTROL_RIGHT" | "RIGHTCONTROL" => {
            Ok(ShortcutSpec::SingleKey { vk: VK_RCONTROL.0 })
        }
        "RIGHTALT" | "RALT" | "RMENU" | "ALTRIGHT" | "ALT_RIGHT" => {
            Ok(ShortcutSpec::SingleKey { vk: VK_RMENU.0 })
        }
        "RIGHTSHIFT" | "RSHIFT" | "SHIFTRIGHT" | "SHIFT_RIGHT" => {
            Ok(ShortcutSpec::SingleKey { vk: VK_RSHIFT.0 })
        }
        "CAPSLOCK" | "CAPS" | "CAPS_LOCK" => Ok(ShortcutSpec::SingleKey { vk: VK_CAPITAL.0 }),
        "F12" => Err(t(
            locale,
            "F12 est réservée au débogage par Windows",
            "F12 is reserved for debugging by Windows",
        )
        .into()),
        "CTRL" | "CONTROL" | "LEFTCTRL" | "LCTRL" | "LCONTROL" | "CONTROLLEFT" | "CONTROL_LEFT"
        | "LEFTCONTROL" | "SHIFT" | "LEFTSHIFT" | "LSHIFT" | "SHIFTLEFT" | "SHIFT_LEFT" | "ALT"
        | "OPTION" | "LEFTALT" | "LALT" | "LMENU" | "ALTLEFT" | "ALT_LEFT" => Err(t(
            locale,
            "les modificateurs gauches seuls ne peuvent pas servir de raccourci",
            "left modifiers alone cannot be used as a shortcut",
        )
        .into()),
        _ => {
            if let Some(vk) = parse_f13_to_f24(up) {
                Ok(ShortcutSpec::SingleKey { vk })
            } else {
                Err(t(
                    locale,
                    "un raccourci doit inclure un modificateur ou utiliser une touche dédiée (Ctrl droit, Alt droit, Maj droit, Verr. Maj, F13–F24)",
                    "a shortcut must include a modifier or use a dedicated key (Right Ctrl, Right Alt, Right Shift, Caps Lock, F13–F24)",
                )
                .into())
            }
        }
    }
}

fn parse_f13_to_f24(up: &str) -> Option<u16> {
    let rest = up.strip_prefix('F')?;
    let n: u16 = rest.parse().ok()?;
    (13..=24).contains(&n).then(|| VK_F13.0 + (n - 13))
}

fn parse_combo_trigger_vk(up: &str, locale: Locale) -> Result<u16, String> {
    if let Some(rest) = up.strip_prefix('F')
        && let Ok(n) = rest.parse::<u16>()
    {
        if (1..=11).contains(&n) {
            return Ok(VK_F1.0 + (n - 1));
        }
        if (13..=24).contains(&n) {
            return Ok(VK_F13.0 + (n - 13));
        }
    }
    if up.len() == 1 {
        let b = up.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Ok(u16::from(b));
        }
    }
    if let Some(letter) = up.strip_prefix("KEY")
        && letter.len() == 1
        && letter.as_bytes()[0].is_ascii_uppercase()
    {
        return Ok(u16::from(letter.as_bytes()[0]));
    }
    if let Some(digit) = up.strip_prefix("DIGIT")
        && digit.len() == 1
        && digit.as_bytes()[0].is_ascii_digit()
    {
        return Ok(u16::from(digit.as_bytes()[0]));
    }
    if let Some(num) = up.strip_prefix("NUMPAD")
        && num.len() == 1
        && num.as_bytes()[0].is_ascii_digit()
    {
        return Ok(VK_NUMPAD0.0 + u16::from(num.as_bytes()[0] - b'0'));
    }

    let vk = match up {
        "SPACE" => VK_SPACE.0,
        "TAB" => VK_TAB.0,
        "ENTER" | "RETURN" => VK_RETURN.0,
        "BACKSPACE" => VK_BACK.0,
        "INSERT" | "INS" => VK_INSERT.0,
        "DELETE" | "DEL" => VK_DELETE.0,
        "HOME" => VK_HOME.0,
        "END" => VK_END.0,
        "PAGEUP" | "PGUP" => VK_PRIOR.0,
        "PAGEDOWN" | "PGDN" | "PGDOWN" => VK_NEXT.0,
        "UP" | "ARROWUP" => VK_UP.0,
        "DOWN" | "ARROWDOWN" => VK_DOWN.0,
        "LEFT" | "ARROWLEFT" => VK_LEFT.0,
        "RIGHT" | "ARROWRIGHT" => VK_RIGHT.0,
        "PAUSE" => VK_PAUSE.0,
        "SCROLLLOCK" => VK_SCROLL.0,
        "PRINTSCREEN" => VK_SNAPSHOT.0,
        "NUMPADADD" => VK_ADD.0,
        "NUMPADSUBTRACT" => VK_SUBTRACT.0,
        "NUMPADMULTIPLY" => VK_MULTIPLY.0,
        "NUMPADDIVIDE" => VK_DIVIDE.0,
        "NUMPADDECIMAL" => VK_DECIMAL.0,
        "MINUS" | "-" => VK_OEM_MINUS.0,
        "EQUAL" | "=" => VK_OEM_PLUS.0,
        "BRACKETLEFT" | "[" => VK_OEM_4.0,
        "BRACKETRIGHT" | "]" => VK_OEM_6.0,
        "BACKSLASH" | "\\" => VK_OEM_5.0,
        "SEMICOLON" | ";" => VK_OEM_1.0,
        "QUOTE" | "'" => VK_OEM_7.0,
        "BACKQUOTE" | "`" => VK_OEM_3.0,
        "COMMA" | "," => VK_OEM_COMMA.0,
        "PERIOD" | "." => VK_OEM_PERIOD.0,
        "SLASH" | "/" => VK_OEM_2.0,
        "INTLBACKSLASH" | "OEM102" => VK_OEM_102.0,
        _ => return Err(t(locale, "raccourci illisible", "invalid shortcut").into()),
    };
    debug_assert!(vk != VK_F12.0 && vk != VK_F11.0 + 1);
    debug_assert!(vk <= VK_F24.0 || vk >= VK_OEM_1.0 || vk == VK_OEM_102.0);
    Ok(vk)
}

// ---------------------------------------------------------------- lock-free queue

const RING_CAP: usize = 64;
const RING_MASK: usize = RING_CAP - 1;

const EV_PRESSED: u8 = 1;
const EV_RELEASED: u8 = 2;
const EV_CANCEL: u8 = 3;
const EV_ABORTED: u8 = 4;

struct EventRing {
    slots: [AtomicU8; RING_CAP],
    head: AtomicUsize,
    tail: AtomicUsize,
    cancel_fallback: AtomicBool,
    abort_fallback: AtomicBool,
}

impl EventRing {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| AtomicU8::new(0)),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            cancel_fallback: AtomicBool::new(false),
            abort_fallback: AtomicBool::new(false),
        }
    }

    /// Lock-free, O(1), allocation-free push called strictly from the single hook thread.
    fn push(&self, event: u8) {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) < RING_CAP {
            self.slots[tail & RING_MASK].store(event, Ordering::Relaxed);
            self.tail.store(tail.wrapping_add(1), Ordering::Release);
        } else if event == EV_CANCEL {
            self.cancel_fallback.store(true, Ordering::Release);
        } else if event == EV_ABORTED {
            self.abort_fallback.store(true, Ordering::Release);
        }
    }

    /// Lock-free pop called strictly from the single dispatcher thread.
    fn pop(&self) -> Option<u8> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head != tail {
            let ev = self.slots[head & RING_MASK].load(Ordering::Relaxed);
            self.head.store(head.wrapping_add(1), Ordering::Release);
            return Some(ev);
        }
        if self.cancel_fallback.swap(false, Ordering::AcqRel) {
            return Some(EV_CANCEL);
        }
        if self.abort_fallback.swap(false, Ordering::AcqRel) {
            return Some(EV_ABORTED);
        }
        None
    }
}

// ---------------------------------------------------------------- state machine

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawKeyEvent {
    vk: u32,
    scan_code: u32,
    extended: bool,
    injected: bool,
    down: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookEvent {
    Pressed,
    Released,
    Cancel,
    Aborted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookAction {
    None,
    /// Inject `[VK_CHORD_MASK DOWN, VK_CHORD_MASK UP]` synchronously inside `hook_proc`
    /// right after releasing the `HOOK_STATE` borrow.
    InjectMask,
    /// Preempt a hardware `Win` or `Alt` key-up that arrived while a chord mask was
    /// still pending: inject `[0xE8 DOWN, 0xE8 UP, mod_vk UP]` atomically. If all 3
    /// events are accepted by `SendInput`, swallow the hardware key-up; otherwise
    /// fall through to `CallNextHookEx` so the modifier never sticks.
    InjectMaskThenKeyUp {
        vk: u16,
        scan_code: u32,
        extended: bool,
    },
    /// Replay a previously swallowed modifier key-down before passing the incoming
    /// key through to Windows (`Ctrl+Win+X` native shortcuts).
    ReplayKeyDown {
        vk: u16,
        scan_code: u32,
        extended: bool,
    },
    /// Free the modifiers (`BIT_*`) that Windows still holds although their keys
    /// are up, before passing the incoming key through.
    ReleaseStuck {
        mods: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HookDecision {
    swallow: bool,
    emit: Option<HookEvent>,
    pre_emit: Option<HookEvent>,
    action: HookAction,
}

impl HookDecision {
    const PASS: Self = Self {
        swallow: false,
        emit: None,
        pre_emit: None,
        action: HookAction::None,
    };
    const SWALLOW: Self = Self {
        swallow: true,
        emit: None,
        pre_emit: None,
        action: HookAction::None,
    };

    const fn swallow_emit(event: HookEvent) -> Self {
        Self {
            swallow: true,
            emit: Some(event),
            pre_emit: None,
            action: HookAction::None,
        }
    }
}

#[derive(Clone, Copy)]
struct HookCtx<'a> {
    spec: Option<ShortcutSpec>,
    reset_gen: u32,
    escape_armed: bool,
    capture_paused: bool,
    now_ms: u64,
    is_physically_down: Option<&'a dyn Fn(u16) -> bool>,
}

fn set_vk_bit(bits: &mut [u64; 4], vk: u16) {
    let idx = usize::from(vk);
    if idx < 256 {
        bits[idx >> 6] |= 1u64 << (idx & 63);
    }
}

fn clear_vk_bit(bits: &mut [u64; 4], vk: u16) {
    let idx = usize::from(vk);
    if idx < 256 {
        bits[idx >> 6] &= !(1u64 << (idx & 63));
    }
}

fn has_vk_bit(bits: &[u64; 4], vk: u16) -> bool {
    let idx = usize::from(vk);
    idx < 256 && (bits[idx >> 6] & (1u64 << (idx & 63))) != 0
}

fn normalize_vk(vk: u32, scan_code: u32, extended: bool) -> u16 {
    match vk as u16 {
        x if x == VK_CONTROL.0 => {
            if extended {
                VK_RCONTROL.0
            } else {
                VK_LCONTROL.0
            }
        }
        x if x == VK_MENU.0 => {
            if extended {
                VK_RMENU.0
            } else {
                VK_LMENU.0
            }
        }
        x if x == VK_SHIFT.0 => {
            if scan_code == 0x36 {
                VK_RSHIFT.0
            } else {
                VK_LSHIFT.0
            }
        }
        other => other,
    }
}

fn modifier_bit(vk: u16) -> u8 {
    if vk == VK_LCONTROL.0 {
        BIT_LCTRL
    } else if vk == VK_RCONTROL.0 {
        BIT_RCTRL
    } else if vk == VK_LSHIFT.0 {
        BIT_LSHIFT
    } else if vk == VK_RSHIFT.0 {
        BIT_RSHIFT
    } else if vk == VK_LMENU.0 {
        BIT_LALT
    } else if vk == VK_RMENU.0 {
        BIT_RALT
    } else if vk == VK_LWIN.0 {
        BIT_LWIN
    } else if vk == VK_RWIN.0 {
        BIT_RWIN
    } else {
        0
    }
}

/// Pure, deterministic keyboard state machine executed on the hook thread.
#[derive(Default)]
struct HookMachine {
    mod_bits: u8,
    altgr_fake_ctrl: bool,
    shortcut_active: bool,
    active_combo_mods: u8,
    chord_started_at: Option<u64>,
    pending_chord_mask: bool,
    swallowed_trigger_vk: u16,
    swallowed_trigger_scan: u32,
    swallowed_trigger_ext: bool,
    /// Last down of the swallowed trigger (first press or auto-repeat).
    swallowed_trigger_seen_ms: u64,
    /// The take was reset while the trigger stayed down: swallow it in silence
    /// until its key-up.
    swallowed_orphan: bool,
    swallowed_altgr_ctrl: bool,
    swallowed_escape: bool,
    was_capture_paused: bool,
    paused_down_vks: [u64; 4],
    suppressed_until_up: [u64; 4],
    last_reset: u32,
    /// Modifiers of the last shortcut, until they are pressed again: Windows
    /// may still hold one after its key-up (see [`Self::stuck_modifiers`]).
    shortcut_mods: u8,
}

const MODIFIER_KEYS: [(u8, u16); 8] = [
    (BIT_LCTRL, VK_LCONTROL.0),
    (BIT_RCTRL, VK_RCONTROL.0),
    (BIT_LSHIFT, VK_LSHIFT.0),
    (BIT_RSHIFT, VK_RSHIFT.0),
    (BIT_LALT, VK_LMENU.0),
    (BIT_RALT, VK_RMENU.0),
    (BIT_LWIN, VK_LWIN.0),
    (BIT_RWIN, VK_RWIN.0),
];

impl HookMachine {
    fn clear_active_shortcut(&mut self) {
        self.shortcut_active = false;
        self.active_combo_mods = 0;
        self.chord_started_at = None;
        self.pending_chord_mask = false;
        self.swallowed_trigger_vk = 0;
        self.swallowed_trigger_scan = 0;
        self.swallowed_trigger_ext = false;
        self.swallowed_orphan = false;
        self.swallowed_altgr_ctrl = false;
        self.swallowed_escape = false;
    }

    fn reset_state(&mut self) {
        self.mod_bits = 0;
        self.shortcut_mods = 0;
        self.altgr_fake_ctrl = false;
        self.clear_active_shortcut();
        self.paused_down_vks = [0; 4];
        self.suppressed_until_up = [0; 4];
    }

    /// Forget the current take but keep swallowing a trigger that is still held:
    /// its auto-repeats must neither start (and refuse) new takes nor reach the
    /// focused application. Modifiers are kept only when still physically down.
    fn reset_keeping_held(&mut self, is_physically_down: Option<&dyn Fn(u16) -> bool>) {
        let trigger = (
            self.swallowed_trigger_vk,
            self.swallowed_trigger_scan,
            self.swallowed_trigger_ext,
        );
        let altgr_ctrl = self.swallowed_altgr_ctrl;
        let modifiers = (self.mod_bits, self.altgr_fake_ctrl);
        let shortcut_mods = self.shortcut_mods;
        self.reset_state();
        if let Some(check) = is_physically_down {
            (self.mod_bits, self.altgr_fake_ctrl) = modifiers;
            // A lock or a password field right after a take hides nothing.
            self.shortcut_mods = shortcut_mods;
            self.prune_stale_modifiers(check);
        }
        if trigger.0 != 0 {
            (
                self.swallowed_trigger_vk,
                self.swallowed_trigger_scan,
                self.swallowed_trigger_ext,
            ) = trigger;
            self.swallowed_orphan = true;
            self.swallowed_altgr_ctrl = altgr_ctrl;
        }
    }

    /// The foreground now belongs to a window that hides the keyboard from this
    /// hook: end a held shortcut, whose key-up will never be seen.
    /// Returns `true` when a take was being held.
    fn lose_keyboard(&mut self) -> bool {
        let was_active = self.shortcut_active;
        self.reset_state();
        was_active
    }

    fn holds_shortcut(&self) -> bool {
        self.shortcut_active || self.swallowed_trigger_vk != 0
    }

    fn held_combo_mods(&self) -> u8 {
        let mut mods = 0u8;
        if (self.mod_bits & (BIT_LCTRL | BIT_RCTRL)) != 0 || self.altgr_fake_ctrl {
            mods |= MOD_CTRL;
        }
        if (self.mod_bits & (BIT_LSHIFT | BIT_RSHIFT)) != 0 {
            mods |= MOD_SHIFT;
        }
        if (self.mod_bits & (BIT_LALT | BIT_RALT)) != 0 {
            mods |= MOD_ALT;
        }
        mods
    }

    fn has_win_held(&self) -> bool {
        (self.mod_bits & (BIT_LWIN | BIT_RWIN)) != 0
    }

    fn held_all_mods(&self) -> u8 {
        let mut mods = self.held_combo_mods();
        if self.has_win_held() {
            mods |= MOD_WIN;
        }
        mods
    }

    fn vk_to_mod_flag(vk: u16) -> u8 {
        if vk == VK_LCONTROL.0 || vk == VK_RCONTROL.0 {
            MOD_CTRL
        } else if vk == VK_LSHIFT.0 || vk == VK_RSHIFT.0 {
            MOD_SHIFT
        } else if vk == VK_LMENU.0 || vk == VK_RMENU.0 {
            MOD_ALT
        } else if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
            MOD_WIN
        } else {
            0
        }
    }

    /// Reconcile tracked non-swallowed modifier bits against live OS async state,
    /// clearing any modifier whose key-up was consumed by an elevated window
    /// (UAC / Task Manager). Returns `true` if any bit was pruned.
    fn prune_stale_modifiers(&mut self, is_physically_down: impl Fn(u16) -> bool) -> bool {
        let mut pruned = false;
        for (bit, vk) in MODIFIER_KEYS {
            if (self.mod_bits & bit) != 0 && !is_physically_down(vk) {
                self.mod_bits &= !bit;
                pruned = true;
            }
        }
        if self.altgr_fake_ctrl && !is_physically_down(VK_RMENU.0) {
            self.altgr_fake_ctrl = false;
            pruned = true;
        }
        pruned
    }

    /// Modifiers of the last shortcut whose key is up for this hook but down
    /// for Windows: every key typed would be a Win or Ctrl shortcut. Happens
    /// when Windows ignores a late answer of the hook, or when another keyboard
    /// tool swallows the key-up injected here.
    fn stuck_modifiers(&mut self, is_physically_down: impl Fn(u16) -> bool) -> u8 {
        if self.holds_shortcut() {
            return 0;
        }
        let released = self.shortcut_mods & !self.mod_bits;
        let stuck = MODIFIER_KEYS
            .into_iter()
            .filter(|&(bit, vk)| released & bit != 0 && is_physically_down(vk))
            .fold(0, |stuck, (bit, _)| stuck | bit);
        // The others are up for Windows too: from now on, one of them that is
        // down is held by the person, even if its key-down was never seen here.
        self.shortcut_mods &= !released;
        stuck
    }

    fn prune_suppressed(&mut self, is_physically_down: impl Fn(u16) -> bool, skip_vk: Option<u16>) {
        for (word_idx, word) in self.suppressed_until_up.iter_mut().enumerate() {
            let mut bits = *word;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                let vk = (word_idx * 64 + tz) as u16;
                if skip_vk != Some(vk) && !is_physically_down(vk) {
                    *word &= !(1u64 << tz);
                }
                bits &= bits - 1;
            }
        }
    }

    fn process(&mut self, ev: RawKeyEvent, ctx: HookCtx<'_>) -> HookDecision {
        // Synthetic 0xE8 key-up clears `pending_chord_mask` before ignoring injected events.
        if ev.injected {
            if ev.vk == u32::from(VK_CHORD_MASK.0) && !ev.down {
                self.pending_chord_mask = false;
            } else if ev.down {
                // Another tool holds this modifier on purpose.
                self.shortcut_mods &= !modifier_bit(normalize_vk(ev.vk, ev.scan_code, ev.extended));
            }
            return HookDecision::PASS;
        }

        if ctx.reset_gen != self.last_reset {
            self.last_reset = ctx.reset_gen;
            self.reset_keeping_held(ctx.is_physically_down);
        }

        let vk = normalize_vk(ev.vk, ev.scan_code, ev.extended);

        // The key-up of a trigger kept after a reset can be lost (lock screen).
        // Without auto-repeat for that long it is no longer held.
        if self.swallowed_orphan
            && ctx.now_ms.saturating_sub(self.swallowed_trigger_seen_ms) > HELD_REPEAT_GAP_MS
            && (ev.down || vk != self.swallowed_trigger_vk)
        {
            self.clear_active_shortcut();
        }

        // Pause hook during ShortcutField capture: track physical modifier state
        // and held keys, swallow nothing, emit nothing, ignore Escape.
        if ctx.capture_paused {
            // A take held when the capture starts ends here: its key-up is only
            // recorded below, and the microphone would stay open.
            let emit = self.shortcut_active.then_some(HookEvent::Released);
            if !self.was_capture_paused {
                self.was_capture_paused = true;
                self.paused_down_vks = [0; 4];
                self.suppressed_until_up = [0; 4];
                self.clear_active_shortcut();
            }
            if vk == VK_LCONTROL.0 && ev.scan_code == ALTGR_FAKE_LCTRL_SCANCODE {
                self.altgr_fake_ctrl = ev.down;
            } else {
                let mod_bit = modifier_bit(vk);
                if mod_bit != 0 {
                    if ev.down {
                        self.mod_bits |= mod_bit;
                    } else {
                        self.mod_bits &= !mod_bit;
                    }
                }
            }
            if ev.down {
                set_vk_bit(&mut self.paused_down_vks, vk);
            } else {
                clear_vk_bit(&mut self.paused_down_vks, vk);
            }
            return HookDecision {
                emit,
                ..HookDecision::PASS
            };
        }

        if self.was_capture_paused {
            self.was_capture_paused = false;
            self.clear_active_shortcut();
            self.suppressed_until_up = std::mem::take(&mut self.paused_down_vks);
            if let Some(check) = ctx.is_physically_down {
                self.prune_suppressed(check, None);
            }
        }

        // Ignore auto-repeats of keys that were already held when capture resumed,
        // until their key-up arrives (keeping physical modifier tracking clean).
        if self.suppressed_until_up != [0; 4] {
            if let Some(check) = ctx.is_physically_down {
                self.prune_suppressed(check, Some(vk));
            }
            if has_vk_bit(&self.suppressed_until_up, vk) {
                if vk == VK_LCONTROL.0 && ev.scan_code == ALTGR_FAKE_LCTRL_SCANCODE {
                    self.altgr_fake_ctrl = ev.down;
                } else {
                    let mod_bit = modifier_bit(vk);
                    if mod_bit != 0 {
                        if ev.down {
                            self.mod_bits |= mod_bit;
                        } else {
                            self.mod_bits &= !mod_bit;
                        }
                    }
                }
                if !ev.down {
                    clear_vk_bit(&mut self.suppressed_until_up, vk);
                }
                return HookDecision::PASS;
            }
        }

        // Prune stale modifiers & swallowed state lost to UAC / elevated windows
        // before step 3 so a returning user's next shortcut (e.g. Ctrl+C) is never
        // hijacked or swallowed.
        let mut stale_released = false;
        if self.mod_bits != 0
            && (self.shortcut_active || self.swallowed_trigger_vk != 0)
            && let Some(check) = ctx.is_physically_down
        {
            let pruned = self.prune_stale_modifiers(check);
            let combo_broken = self.active_combo_mods != 0
                && (self.held_all_mods() & self.active_combo_mods) != self.active_combo_mods;
            let zombie_swallowed = !self.shortcut_active && self.swallowed_trigger_vk != 0;
            if pruned && (combo_broken || zombie_swallowed) {
                let was_active = self.shortcut_active;
                self.clear_active_shortcut();
                if was_active {
                    stale_released = true;
                }
            }
        }

        if ev.down {
            self.shortcut_mods &= !modifier_bit(vk);
        }
        let mut decision = self.process_inner(ev, vk, &ctx);
        if decision.emit == Some(HookEvent::Pressed) {
            self.shortcut_mods = self.mod_bits | modifier_bit(vk);
        } else if ev.down
            && modifier_bit(vk) == 0
            && decision == HookDecision::PASS
            && let Some(check) = ctx.is_physically_down
            && let mods @ 1.. = self.stuck_modifiers(check)
        {
            decision.action = HookAction::ReleaseStuck { mods };
        }
        if ev.down && vk == self.swallowed_trigger_vk {
            self.swallowed_trigger_seen_ms = ctx.now_ms;
        }
        if stale_released {
            if decision.emit.is_none() {
                decision.emit = Some(HookEvent::Released);
            } else {
                decision.pre_emit = Some(HookEvent::Released);
            }
        }
        decision
    }

    fn process_inner(&mut self, ev: RawKeyEvent, vk: u16, ctx: &HookCtx<'_>) -> HookDecision {
        // 1. Escape cancellation takes priority even while holding Ctrl+Shift
        //    (preventing Ctrl+Shift+Esc from launching Task Manager). Also swallow
        //    a second Escape while `shortcut_active` (prevents Ctrl+Esc opening Start).
        if vk == VK_ESCAPE.0 {
            return if ev.down {
                if self.swallowed_escape {
                    HookDecision::SWALLOW
                } else if ctx.escape_armed {
                    self.swallowed_escape = true;
                    HookDecision::swallow_emit(HookEvent::Cancel)
                } else if self.shortcut_active {
                    self.swallowed_escape = true;
                    HookDecision::SWALLOW
                } else {
                    HookDecision::PASS
                }
            } else if self.swallowed_escape {
                self.swallowed_escape = false;
                HookDecision::SWALLOW
            } else {
                HookDecision::PASS
            };
        }

        // 2. Handle AZERTY/AltGr's synthetic VK_LCONTROL (scanCode 0x21D).
        //    Swallow when RightAlt is bound as single-key PTT; otherwise track
        //    separately in `altgr_fake_ctrl` without mutating `BIT_LCTRL` or
        //    false-triggering `Ctrl+Win`.
        if vk == VK_LCONTROL.0 && ev.scan_code == ALTGR_FAKE_LCTRL_SCANCODE {
            if ev.down {
                if matches!(ctx.spec, Some(ShortcutSpec::SingleKey { vk: k }) if k == VK_RMENU.0) {
                    self.swallowed_altgr_ctrl = true;
                    return HookDecision::SWALLOW;
                }
                if self.swallowed_altgr_ctrl {
                    return HookDecision::SWALLOW;
                }
                self.altgr_fake_ctrl = true;
                return HookDecision::PASS;
            } else if self.swallowed_altgr_ctrl {
                self.swallowed_altgr_ctrl = false;
                return HookDecision::SWALLOW;
            } else {
                self.altgr_fake_ctrl = false;
                return HookDecision::PASS;
            }
        }

        // 3. Always pair any previously swallowed trigger key's repeat or up,
        //    even if modifiers were released first or the shortcut was rebound!
        if self.swallowed_trigger_vk != 0 && vk == self.swallowed_trigger_vk {
            if ev.down {
                return HookDecision::SWALLOW;
            }
            self.swallowed_trigger_vk = 0;
            self.swallowed_trigger_scan = 0;
            self.swallowed_trigger_ext = false;
            self.swallowed_orphan = false;
            let emit = if self.shortcut_active {
                self.shortcut_active = false;
                self.active_combo_mods = 0;
                self.chord_started_at = None;
                Some(HookEvent::Released)
            } else {
                None
            };
            // Windows ignores the answer of a hook that took too long (busy
            // PC): the key went down for everyone although we swallowed it.
            // Swallowing its key-up as well would leave it stuck, and every
            // later key would become a Win or Ctrl shortcut.
            if ctx.is_physically_down.is_some_and(|down| down(vk)) {
                let masked = (Self::vk_to_mod_flag(vk) & (MOD_WIN | MOD_ALT)) != 0;
                self.pending_chord_mask = false;
                return HookDecision {
                    swallow: masked,
                    emit,
                    pre_emit: None,
                    action: if masked {
                        HookAction::InjectMaskThenKeyUp {
                            vk,
                            scan_code: ev.scan_code,
                            extended: ev.extended,
                        }
                    } else {
                        HookAction::None
                    },
                };
            }
            return HookDecision {
                swallow: true,
                emit,
                pre_emit: None,
                action: HookAction::None,
            };
        }

        // 4. Dedicated Single-Key Push-to-Talk bindings.
        if let Some(ShortcutSpec::SingleKey { vk: trigger }) = ctx.spec
            && vk == trigger
        {
            if ev.down {
                if self.shortcut_active {
                    return HookDecision::SWALLOW;
                }
                self.shortcut_active = true;
                self.swallowed_trigger_vk = vk;
                self.swallowed_trigger_scan = ev.scan_code;
                self.swallowed_trigger_ext = ev.extended;
                return HookDecision::swallow_emit(HookEvent::Pressed);
            }
            // Key-up for single-key without a swallowed down: clear any stale
            // modifier bit (e.g. RightCtrl/RightAlt/RightShift held across rebind).
            self.mod_bits &= !modifier_bit(vk);
            return HookDecision::PASS;
        }

        // 5. Physical modifier tracking, 2-modifier chords (Ctrl+Win) including
        //    re-tap while the swallowed partner stays held, modifier-first release,
        //    and synchronous 0xE8 preemption guard.
        let mod_bit = modifier_bit(vk);
        if mod_bit != 0 {
            if ev.down {
                if let Some(ShortcutSpec::ModifierChord { mods: chord_mods }) = ctx.spec
                    && !self.shortcut_active
                {
                    let this_mod = Self::vk_to_mod_flag(vk);
                    if (chord_mods & this_mod) != 0 {
                        if let Some(check) = ctx.is_physically_down {
                            self.prune_stale_modifiers(check);
                        }
                        if !self.altgr_fake_ctrl {
                            let effective_held = self.held_all_mods()
                                | Self::vk_to_mod_flag(self.swallowed_trigger_vk);
                            if (effective_held & this_mod) == 0
                                && (effective_held | this_mod) == chord_mods
                            {
                                if self.swallowed_trigger_vk == 0 {
                                    self.shortcut_active = true;
                                    self.active_combo_mods = effective_held;
                                    self.swallowed_trigger_vk = vk;
                                    self.swallowed_trigger_scan = ev.scan_code;
                                    self.swallowed_trigger_ext = ev.extended;
                                    self.chord_started_at = Some(ctx.now_ms);
                                    let action = if mods_need_chord_mask(effective_held) {
                                        self.pending_chord_mask = true;
                                        HookAction::InjectMask
                                    } else {
                                        HookAction::None
                                    };
                                    return HookDecision {
                                        swallow: true,
                                        emit: Some(HookEvent::Pressed),
                                        pre_emit: None,
                                        action,
                                    };
                                } else {
                                    // Re-tap while the other modifier is still physically
                                    // down and already swallowed: keep `swallowed_trigger_vk`
                                    // intact, let this key pass, and mask if needed (e.g. Win).
                                    self.mod_bits |= mod_bit;
                                    self.shortcut_active = true;
                                    self.active_combo_mods = this_mod;
                                    self.chord_started_at = Some(ctx.now_ms);
                                    let action = if mods_need_chord_mask(this_mod) {
                                        self.pending_chord_mask = true;
                                        HookAction::InjectMask
                                    } else {
                                        HookAction::None
                                    };
                                    return HookDecision {
                                        swallow: false,
                                        emit: Some(HookEvent::Pressed),
                                        pre_emit: None,
                                        action,
                                    };
                                }
                            }
                        }
                    }
                }
                self.mod_bits |= mod_bit;
                return HookDecision::PASS;
            } else {
                self.mod_bits &= !mod_bit;
                let emit = if self.shortcut_active
                    && self.active_combo_mods != 0
                    && (self.held_all_mods() & self.active_combo_mods) != self.active_combo_mods
                {
                    self.shortcut_active = false;
                    self.active_combo_mods = 0;
                    self.chord_started_at = None;
                    Some(HookEvent::Released)
                } else {
                    None
                };
                let this_mod = Self::vk_to_mod_flag(vk);
                if self.pending_chord_mask && (this_mod & (MOD_WIN | MOD_ALT)) != 0 {
                    self.pending_chord_mask = false;
                    return HookDecision {
                        swallow: true,
                        emit,
                        pre_emit: None,
                        action: HookAction::InjectMaskThenKeyUp {
                            vk,
                            scan_code: ev.scan_code,
                            extended: ev.extended,
                        },
                    };
                }
                return HookDecision {
                    swallow: false,
                    emit,
                    pre_emit: None,
                    action: HookAction::None,
                };
            }
        }

        // 5.5. Preserve native `Ctrl+Win+X` (`Ctrl+Win+D/←/→/F4/V`) shortcuts:
        //      a non-modifier, non-Escape keydown within 1000 ms of chord activation
        //      aborts the nascent take and replays the swallowed modifier DOWN before
        //      letting the incoming key pass through to Windows.
        if ev.down
            && self.shortcut_active
            && self.swallowed_trigger_vk != 0
            && matches!(ctx.spec, Some(ShortcutSpec::ModifierChord { .. }))
            && self
                .chord_started_at
                .is_some_and(|started| ctx.now_ms.saturating_sub(started) <= CHORD_ABORT_WINDOW_MS)
        {
            let swallowed_vk = std::mem::take(&mut self.swallowed_trigger_vk);
            let scan_code = std::mem::take(&mut self.swallowed_trigger_scan);
            let extended = std::mem::take(&mut self.swallowed_trigger_ext);
            self.shortcut_active = false;
            self.active_combo_mods = 0;
            self.chord_started_at = None;
            self.pending_chord_mask = false;
            self.mod_bits |= modifier_bit(swallowed_vk);
            return HookDecision {
                swallow: false,
                emit: Some(HookEvent::Aborted),
                pre_emit: None,
                action: HookAction::ReplayKeyDown {
                    vk: swallowed_vk,
                    scan_code,
                    extended,
                },
            };
        }

        // 6. Combo trigger key down.
        if ev.down
            && !self.shortcut_active
            && self.swallowed_trigger_vk == 0
            && let Some(ShortcutSpec::Combo { mods, trigger_vk }) = ctx.spec
            && vk == trigger_vk
        {
            if let Some(check) = ctx.is_physically_down {
                self.prune_stale_modifiers(check);
            }
            if !self.has_win_held() && self.held_combo_mods() == mods {
                self.shortcut_active = true;
                self.active_combo_mods = mods;
                self.swallowed_trigger_vk = vk;
                self.swallowed_trigger_scan = ev.scan_code;
                self.swallowed_trigger_ext = ev.extended;
                let action = if mods_need_chord_mask(mods) {
                    self.pending_chord_mask = true;
                    HookAction::InjectMask
                } else {
                    HookAction::None
                };
                return HookDecision {
                    swallow: true,
                    emit: Some(HookEvent::Pressed),
                    pre_emit: None,
                    action,
                };
            }
        }

        HookDecision::PASS
    }
}

// ---------------------------------------------------------------- hook runtime

struct SharedState {
    spec: AtomicU64,
    reset_gen: AtomicU32,
    escape_armed: AtomicBool,
    capture_paused: AtomicBool,
    hook_installed: AtomicBool,
    stopped: AtomicBool,
    ring: EventRing,
}

struct HookThreadState {
    shared: Arc<SharedState>,
    dispatcher: Thread,
    origin: Instant,
    /// System tick count of the last physical key seen by the hook.
    last_event_tick: u32,
    machine: HookMachine,
}

impl HookThreadState {
    fn emit(&self, event: HookEvent) {
        self.shared.ring.push(match event {
            HookEvent::Pressed => EV_PRESSED,
            HookEvent::Released => EV_RELEASED,
            HookEvent::Cancel => EV_CANCEL,
            HookEvent::Aborted => EV_ABORTED,
        });
        self.dispatcher.unpark();
    }
}

thread_local! {
    static HOOK_STATE: RefCell<Option<HookThreadState>> = const { RefCell::new(None) };
}

fn live_key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

/// Keys typed by the person, without the modifiers and the shortcut of
/// Sambler: how many, never which ones.
static KEYS_TYPED: AtomicU32 = AtomicU32::new(0);

pub(super) fn keys_typed() -> u32 {
    KEYS_TYPED.load(Ordering::Acquire)
}

unsafe extern "system" fn hook_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && l.0 != 0 {
        let msg = w.0 as u32;
        let down = match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
            WM_KEYUP | WM_SYSKEYUP => Some(false),
            _ => None,
        };
        if let Some(down) = down {
            let kb = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
            let ev = RawKeyEvent {
                vk: kb.vkCode,
                scan_code: kb.scanCode,
                extended: kb.flags.contains(LLKHF_EXTENDED),
                injected: kb.flags.contains(LLKHF_INJECTED),
                down,
            };
            let (swallow, action) = HOOK_STATE.with(|cell| {
                let Ok(mut slot) = cell.try_borrow_mut() else {
                    return (false, HookAction::None);
                };
                let Some(state) = slot.as_mut() else {
                    return (false, HookAction::None);
                };
                if state.shared.stopped.load(Ordering::Acquire) {
                    return (false, HookAction::None);
                }
                let spec = ShortcutSpec::unpack(state.shared.spec.load(Ordering::Acquire));
                let reset_gen = state.shared.reset_gen.load(Ordering::Acquire);
                let escape_armed = state.shared.escape_armed.load(Ordering::Acquire);
                let capture_paused = state.shared.capture_paused.load(Ordering::Acquire);
                let now_ms = state.origin.elapsed().as_millis() as u64;
                if !ev.injected {
                    state.last_event_tick = kb.time;
                }
                let decision = state.machine.process(
                    ev,
                    HookCtx {
                        spec,
                        reset_gen,
                        escape_armed,
                        capture_paused,
                        now_ms,
                        is_physically_down: Some(&live_key_down),
                    },
                );
                for event in [decision.pre_emit, decision.emit].into_iter().flatten() {
                    state.emit(event);
                }
                (decision.swallow, decision.action)
            });
            if down
                && !swallow
                && !ev.injected
                && modifier_bit(normalize_vk(ev.vk, ev.scan_code, ev.extended)) == 0
            {
                KEYS_TYPED.fetch_add(1, Ordering::AcqRel);
            }
            // Execute synchronous SendInput side effects strictly AFTER dropping
            // the HOOK_STATE RefCell borrow so any re-entrant hook callback succeeds.
            match action {
                HookAction::None => {
                    if swallow {
                        return LRESULT(1);
                    }
                }
                HookAction::InjectMask => {
                    send_chord_mask();
                    if swallow {
                        return LRESULT(1);
                    }
                }
                HookAction::InjectMaskThenKeyUp {
                    vk,
                    scan_code,
                    extended,
                } => {
                    if send_chord_mask_then_keyup(vk, scan_code, extended) {
                        return LRESULT(1);
                    }
                }
                HookAction::ReplayKeyDown {
                    vk,
                    scan_code,
                    extended,
                } => {
                    send_key_down(vk, scan_code, extended);
                }
                HookAction::ReleaseStuck { mods } => {
                    for (_, vk) in MODIFIER_KEYS.into_iter().filter(|(bit, _)| mods & bit != 0) {
                        let extended = [VK_LWIN, VK_RWIN, VK_RCONTROL, VK_RMENU]
                            .iter()
                            .any(|key| key.0 == vk);
                        let _ = send_chord_mask_then_keyup(vk, 0, extended);
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn send_chord_mask() {
    // Send both KEYDOWN and KEYUP of unassigned VK 0xE8 synchronously inside hook_proc
    // so Start Menu, Alt menu, and Ctrl+Shift layout switches are suppressed before
    // the user can release the held modifier.
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CHORD_MASK,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CHORD_MASK,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    let _ = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
}

fn send_chord_mask_then_keyup(vk: u16, scan_code: u32, extended: bool) -> bool {
    let mut up_flags = KEYEVENTF_KEYUP;
    if extended {
        up_flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CHORD_MASK,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CHORD_MASK,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan_code as u16,
                    dwFlags: up_flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) == 3 }
}

fn send_key_down(vk: u16, scan_code: u32, extended: bool) {
    let flags = if extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan_code as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let _ = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
}

fn install_hook(module: HINSTANCE) -> Option<HHOOK> {
    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(module), 0) }.ok()
}

/// Runs on the hook thread, from its message loop. Low-level hooks receive no
/// key while a window of higher integrity (Task Manager, an administrator
/// console) has the foreground, so the key-up of a held shortcut would be lost:
/// recording would go on and Escape stay swallowed everywhere.
unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    HOOK_STATE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(state) = slot.as_mut()
            && (state.machine.holds_shortcut() || state.machine.shortcut_mods != 0)
            && super::target::outranks_us(hwnd)
        {
            // Keys pressed from here on are not seen: nothing can tell a stuck
            // modifier from one held by the person anymore.
            let was_active = state.machine.holds_shortcut() && state.machine.lose_keyboard();
            state.machine.shortcut_mods = 0;
            if was_active {
                state.emit(HookEvent::Released);
            }
        }
    });
}

/// Whether the hook looks dropped: it has been silent for long although the
/// session received input since. Tick counts wrap after 49.7 days.
fn hook_looks_dropped(now: u32, last_event: u32, last_input: u32) -> bool {
    let silence = now.wrapping_sub(last_event);
    let since_input = now.wrapping_sub(last_input);
    u64::from(silence) >= HOOK_SILENCE_MS && since_input < silence
}

fn last_input_tick() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetLastInputInfo(&mut info) }
        .as_bool()
        .then_some(info.dwTime)
}

/// Caps Lock may have been toggled before Sambler started or on the lock screen;
/// once the key is the shortcut, the user can no longer switch it off.
fn release_caps_lock_if_bound(shared: &SharedState) {
    if matches!(
        ShortcutSpec::unpack(shared.spec.load(Ordering::Acquire)),
        Some(ShortcutSpec::SingleKey { vk }) if vk == VK_CAPITAL.0
    ) {
        release_caps_lock_toggle_if_on();
    }
}

fn release_caps_lock_toggle_if_on() {
    // Low bit of GetKeyState(VK_CAPITAL) is 1 when Caps Lock is toggled ON.
    // Inject a synthetic down+up (ignored by our hook via LLKHF_INJECTED) so
    // binding CapsLock as Push-to-Talk never leaves the user trapped in ALL CAPS.
    if unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) & 1 != 0 } {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CAPITAL,
                        wScan: 0,
                        dwFlags: Default::default(),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CAPITAL,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let _ = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    }
}

/// Persistent low-level keyboard hook handling both the dictation shortcut
/// (combo or single-key Push-to-Talk) and zero-cost atomic Escape cancellation.
pub struct KeyboardHook {
    shared: Arc<SharedState>,
    pump_tid: u32,
    pump: Option<JoinHandle<()>>,
    dispatcher: Option<JoinHandle<()>>,
}

impl KeyboardHook {
    /// Start the persistent hook bound to `shortcut`.
    pub fn start(
        shortcut: &str,
        on_shortcut: impl Fn(KeyEdge) + Send + Sync + 'static,
        on_cancel: impl Fn() + Send + Sync + 'static,
        on_abort: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let parsed = parse_shortcut(shortcut)?;
        Self::start_inner(Some(parsed), on_shortcut, on_cancel, on_abort)
    }

    /// Start the persistent hook without an active dictation shortcut yet.
    /// Escape cancellation works immediately; call [`Self::rebind`] to bind a shortcut.
    pub fn start_unbound(
        on_shortcut: impl Fn(KeyEdge) + Send + Sync + 'static,
        on_cancel: impl Fn() + Send + Sync + 'static,
        on_abort: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::start_inner(None, on_shortcut, on_cancel, on_abort)
    }

    fn start_inner(
        initial: Option<ShortcutSpec>,
        on_shortcut: impl Fn(KeyEdge) + Send + Sync + 'static,
        on_cancel: impl Fn() + Send + Sync + 'static,
        on_abort: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let shared = Arc::new(SharedState {
            spec: AtomicU64::new(ShortcutSpec::pack(initial)),
            reset_gen: AtomicU32::new(0),
            escape_armed: AtomicBool::new(false),
            capture_paused: AtomicBool::new(false),
            hook_installed: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            ring: EventRing::new(),
        });

        let dispatch_shared = shared.clone();
        let dispatcher = thread::Builder::new()
            .name("sambler-kbd-dispatch".into())
            .spawn(move || {
                loop {
                    while let Some(ev) = dispatch_shared.ring.pop() {
                        match ev {
                            EV_PRESSED => {
                                let _ = catch_unwind(AssertUnwindSafe(|| {
                                    on_shortcut(KeyEdge::Pressed)
                                }));
                            }
                            EV_RELEASED => {
                                let _ = catch_unwind(AssertUnwindSafe(|| {
                                    on_shortcut(KeyEdge::Released)
                                }));
                            }
                            EV_CANCEL => {
                                let _ = catch_unwind(AssertUnwindSafe(&on_cancel));
                            }
                            EV_ABORTED => {
                                let _ = catch_unwind(AssertUnwindSafe(&on_abort));
                            }
                            _ => {}
                        }
                    }
                    if dispatch_shared.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    thread::park();
                }
            })
            .map_err(|_| "impossible de démarrer le répartiteur clavier".to_string())?;

        let dispatcher_thread = dispatcher.thread().clone();
        let pump_shared = shared.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let pump = thread::Builder::new()
            .name("sambler-kbd-hook".into())
            .spawn(move || {
                let _ =
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
                let mut msg = MSG::default();
                let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };

                let module = match unsafe { GetModuleHandleW(None) } {
                    Ok(m) => m,
                    Err(_) => {
                        let _ = ready_tx.send(Err("module introuvable".into()));
                        return;
                    }
                };
                let module: HINSTANCE = module.into();
                let mut handle = install_hook(module);
                if handle.is_none() {
                    pump_shared.hook_installed.store(false, Ordering::Release);
                    let _ = ready_tx.send(Err("impossible d'installer le crochet clavier".into()));
                    return;
                }
                pump_shared.hook_installed.store(true, Ordering::Release);

                HOOK_STATE.with(|cell| {
                    *cell.borrow_mut() = Some(HookThreadState {
                        shared: pump_shared.clone(),
                        dispatcher: dispatcher_thread,
                        origin: Instant::now(),
                        last_event_tick: last_input_tick().unwrap_or_default(),
                        machine: HookMachine::default(),
                    });
                });
                release_caps_lock_if_bound(&pump_shared);
                let foreground_hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(foreground_changed),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                let check_timer = unsafe { SetTimer(None, 0, HOOK_CHECK_PERIOD_MS, None) };

                let tid = unsafe { GetCurrentThreadId() };
                if ready_tx.send(Ok(tid)).is_ok() {
                    while !pump_shared.stopped.load(Ordering::Acquire)
                        && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0
                    {
                        if pump_shared.stopped.load(Ordering::Acquire) {
                            break;
                        }
                        if msg.message == WM_APP_REINSTALL {
                            if let Some(old) = handle.take() {
                                let _ = unsafe { UnhookWindowsHookEx(old) };
                            }
                            HOOK_STATE.with(|cell| {
                                if let Ok(mut slot) = cell.try_borrow_mut()
                                    && let Some(st) = slot.as_mut()
                                {
                                    // The key-up may fall between the two hooks.
                                    if st.machine.lose_keyboard() {
                                        st.emit(HookEvent::Released);
                                    }
                                    st.machine.last_reset =
                                        st.shared.reset_gen.load(Ordering::Acquire);
                                }
                            });
                            handle = install_hook(module);
                            pump_shared
                                .hook_installed
                                .store(handle.is_some(), Ordering::Release);
                            release_caps_lock_if_bound(&pump_shared);
                        } else if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
                            let renew = HOOK_STATE.with(|cell| {
                                let Ok(mut slot) = cell.try_borrow_mut() else {
                                    return false;
                                };
                                let (Some(state), Some(input)) = (slot.as_mut(), last_input_tick())
                                else {
                                    return false;
                                };
                                let now = msg.time;
                                let dropped = handle.is_none()
                                    || hook_looks_dropped(now, state.last_event_tick, input);
                                if dropped {
                                    state.last_event_tick = now;
                                }
                                dropped
                            });
                            // Key state is kept: a mouse-only user has a healthy hook,
                            // and renewing it must stay invisible. The new hook exists
                            // before the old one goes, so no key can slip through.
                            if renew && let Some(new) = install_hook(module) {
                                if let Some(old) = handle.replace(new) {
                                    let _ = unsafe { UnhookWindowsHookEx(old) };
                                }
                                pump_shared.hook_installed.store(true, Ordering::Release);
                            }
                        } else {
                            unsafe { DispatchMessageW(&msg) };
                        }
                    }
                }

                pump_shared.hook_installed.store(false, Ordering::Release);
                let _ = unsafe { KillTimer(None, check_timer) };
                if !foreground_hook.0.is_null() {
                    let _ = unsafe { UnhookWinEvent(foreground_hook) };
                }
                if let Some(h) = handle.take() {
                    let _ = unsafe { UnhookWindowsHookEx(h) };
                }
                HOOK_STATE.with(|cell| {
                    *cell.borrow_mut() = None;
                });
            })
            .map_err(|_| "impossible de démarrer le thread clavier".to_string())?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(pump_tid)) => Ok(Self {
                shared,
                pump_tid,
                pump: Some(pump),
                dispatcher: Some(dispatcher),
            }),
            Ok(Err(err)) => {
                shared.stopped.store(true, Ordering::Release);
                dispatcher.thread().unpark();
                let _ = pump.join();
                let _ = dispatcher.join();
                Err(err)
            }
            Err(_) => {
                shared.stopped.store(true, Ordering::Release);
                dispatcher.thread().unpark();
                Err("délai dépassé lors de l'installation du crochet clavier".into())
            }
        }
    }

    /// Returns `true` if the persistent hook pump thread is alive and the hook is installed.
    pub fn is_active(&self) -> bool {
        self.pump
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
            && self.shared.hook_installed.load(Ordering::Acquire)
    }

    /// Atomically update the active dictation shortcut without restarting threads.
    #[allow(dead_code)]
    pub fn rebind(&self, spec: &str) -> Result<(), String> {
        self.rebind_for(spec, Locale::Fr)
    }

    /// Atomically update the active dictation shortcut with localized errors.
    pub fn rebind_for(&self, spec: &str, locale: Locale) -> Result<(), String> {
        let parsed = parse_shortcut_for(spec, locale)?;
        self.shared
            .spec
            .store(ShortcutSpec::pack(Some(parsed)), Ordering::Release);
        if matches!(parsed, ShortcutSpec::SingleKey { vk } if vk == VK_CAPITAL.0) {
            release_caps_lock_toggle_if_on();
        }
        Ok(())
    }

    /// Disable the dictation shortcut atomically while keeping Escape active.
    pub fn unbind(&self) {
        self.shared
            .spec
            .store(ShortcutSpec::pack(None), Ordering::Release);
    }

    /// Arm or disarm physical Escape cancellation in O(1) (zero thread spawns, zero blocking).
    pub fn set_escape_active(&self, active: bool) {
        self.shared.escape_armed.store(active, Ordering::Release);
    }

    /// Pause or resume shortcut swallowing/emission while the user is capturing
    /// a new shortcut in `ShortcutField`.
    pub fn set_capture_paused(&self, paused: bool) {
        self.shared.capture_paused.store(paused, Ordering::Release);
    }

    /// Clear tracked physical modifier and active chord state (call on `SessionLocked` / `Suspending`).
    pub fn reset_keys(&self) {
        self.shared.reset_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Cleanly unhook and reinstall `WH_KEYBOARD_LL` on the pump thread (call on `Resumed` / `SessionUnlocked`).
    pub fn reinstall_hook(&self) {
        self.reset_keys();
        if self.pump_tid != 0 {
            let _ = unsafe {
                PostThreadMessageW(self.pump_tid, WM_APP_REINSTALL, WPARAM(0), LPARAM(0))
            };
        }
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        if let Some(pump) = self.pump.take() {
            if !pump.is_finished() && self.pump_tid != 0 {
                let _ = unsafe { PostThreadMessageW(self.pump_tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
            }
            if pump.thread().id() != thread::current().id() {
                let _ = pump.join();
            }
        }
        if let Some(dispatcher) = self.dispatcher.take() {
            dispatcher.thread().unpark();
            if dispatcher.thread().id() != thread::current().id() {
                let _ = dispatcher.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(vk: VIRTUAL_KEY, down: bool) -> RawKeyEvent {
        RawKeyEvent {
            vk: u32::from(vk.0),
            scan_code: 0,
            extended: false,
            injected: false,
            down,
        }
    }

    fn raw_ext(vk: VIRTUAL_KEY, scan_code: u32, extended: bool, down: bool) -> RawKeyEvent {
        RawKeyEvent {
            vk: u32::from(vk.0),
            scan_code,
            extended,
            injected: false,
            down,
        }
    }

    fn injected_mask_up() -> RawKeyEvent {
        RawKeyEvent {
            vk: u32::from(VK_CHORD_MASK.0),
            scan_code: 0,
            extended: false,
            injected: true,
            down: false,
        }
    }

    fn ctx(spec: Option<ShortcutSpec>) -> HookCtx<'static> {
        HookCtx {
            spec,
            reset_gen: 0,
            escape_armed: false,
            capture_paused: false,
            now_ms: 0,
            is_physically_down: None,
        }
    }

    fn ctx_at(spec: Option<ShortcutSpec>, now_ms: u64) -> HookCtx<'static> {
        HookCtx {
            now_ms,
            ..ctx(spec)
        }
    }

    fn pressed(swallow: bool, action: HookAction) -> HookDecision {
        HookDecision {
            swallow,
            emit: Some(HookEvent::Pressed),
            pre_emit: None,
            action,
        }
    }

    fn released(swallow: bool) -> HookDecision {
        HookDecision {
            swallow,
            emit: Some(HookEvent::Released),
            pre_emit: None,
            action: HookAction::None,
        }
    }

    #[test]
    fn parses_combos_modifier_chords_and_single_key_push_to_talk() {
        assert_eq!(
            parse_shortcut("Ctrl+Win"),
            Ok(ShortcutSpec::ModifierChord {
                mods: MOD_CTRL | MOD_WIN,
            })
        );
        assert_eq!(
            parse_shortcut("Win+Ctrl"),
            Ok(ShortcutSpec::ModifierChord {
                mods: MOD_CTRL | MOD_WIN,
            })
        );
        assert_eq!(
            parse_shortcut("Control+Super"),
            Ok(ShortcutSpec::ModifierChord {
                mods: MOD_CTRL | MOD_WIN,
            })
        );
        assert_eq!(
            parse_shortcut("Ctrl+Shift+F2"),
            Ok(ShortcutSpec::Combo {
                mods: MOD_CTRL | MOD_SHIFT,
                trigger_vk: VK_F1.0 + 1,
            })
        );
        assert_eq!(
            parse_shortcut("Alt+Space"),
            Ok(ShortcutSpec::Combo {
                mods: MOD_ALT,
                trigger_vk: VK_SPACE.0,
            })
        );
        assert_eq!(
            parse_shortcut("Ctrl+Space"),
            Ok(ShortcutSpec::Combo {
                mods: MOD_CTRL,
                trigger_vk: VK_SPACE.0,
            })
        );
        assert_eq!(
            parse_shortcut("Ctrl+F2"),
            Ok(ShortcutSpec::Combo {
                mods: MOD_CTRL,
                trigger_vk: VK_F1.0 + 1,
            })
        );
        assert_eq!(
            parse_shortcut("RightCtrl"),
            Ok(ShortcutSpec::SingleKey { vk: VK_RCONTROL.0 })
        );
        assert_eq!(
            parse_shortcut("RControl"),
            Ok(ShortcutSpec::SingleKey { vk: VK_RCONTROL.0 })
        );
        assert_eq!(
            parse_shortcut("RightAlt"),
            Ok(ShortcutSpec::SingleKey { vk: VK_RMENU.0 })
        );
        assert_eq!(
            parse_shortcut("RAlt"),
            Ok(ShortcutSpec::SingleKey { vk: VK_RMENU.0 })
        );
        assert_eq!(
            parse_shortcut("RightShift"),
            Ok(ShortcutSpec::SingleKey { vk: VK_RSHIFT.0 })
        );
        assert_eq!(
            parse_shortcut("RShift"),
            Ok(ShortcutSpec::SingleKey { vk: VK_RSHIFT.0 })
        );
        assert_eq!(
            parse_shortcut("CapsLock"),
            Ok(ShortcutSpec::SingleKey { vk: VK_CAPITAL.0 })
        );
        assert_eq!(
            parse_shortcut("F13"),
            Ok(ShortcutSpec::SingleKey { vk: VK_F13.0 })
        );
        assert_eq!(
            parse_shortcut("F24"),
            Ok(ShortcutSpec::SingleKey { vk: VK_F24.0 })
        );
        assert!(validate_shortcut("Ctrl+Shift+KeyA").is_ok());
        assert!(validate_shortcut("Ctrl+Shift+1").is_ok());
        assert!(validate_shortcut("Alt+Shift+D").is_ok());
    }

    #[test]
    fn refuses_unsafe_shortcut_policies_matching_frontend() {
        for bad in [
            "",
            "Ctrl+",
            "Super+H",
            "Win+Space",
            "Ctrl+Alt+D",
            "Ctrl+Shift+Alt+F2",
            "F12",
            "Shift+F12",
            "Ctrl+Escape",
            "A",
            "1",
            "Space",
            "F2",
            "Ctrl",
            "LeftCtrl",
            "Shift",
            "LeftShift",
            "Alt",
            "LeftAlt",
            "Ctrl+Ctrl+F2",
            // Policy parity with shortcut.ts:
            "Alt+F4",
            "Alt+Shift+F4",
            "Alt+Tab",
            "Alt+Shift+Tab",
            "Shift+Space",
            "Ctrl+CapsLock",
            "Shift+CapsLock",
            "Alt+CapsLock",
            "Ctrl+A",
            "Ctrl+C",
            "Shift+A",
            "Alt+F",
            "Ctrl+1",
            "Shift+0",
            "Alt+9",
            "Ctrl+KeyA",
            "Alt+Digit5",
        ] {
            assert!(
                validate_shortcut(bad).is_err(),
                "expected policy rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn combo_press_repeat_and_modifier_first_release_swallows_trigger() {
        let spec = parse_shortcut("Ctrl+Shift+F2").unwrap();
        let f2 = VIRTUAL_KEY(VK_F1.0 + 1);
        let mut m = HookMachine::default();

        // Modifiers pass through.
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LSHIFT, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        // Trigger fires Pressed immediately and requests synchronous 0xE8 chord mask.
        assert_eq!(
            m.process(raw(f2, true), ctx(Some(spec))),
            pressed(true, HookAction::InjectMask)
        );
        // Synthetic 0xE8 key-up clears pending_chord_mask.
        assert_eq!(
            m.process(injected_mask_up(), ctx(Some(spec))),
            HookDecision::PASS
        );
        // Auto-repeat of F2 is swallowed with no duplicate Pressed.
        assert_eq!(
            m.process(raw(f2, true), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        // User releases Ctrl BEFORE F2 -> immediate Released!
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            released(false)
        );
        // Releasing Shift emits nothing extra.
        assert_eq!(
            m.process(raw(VK_LSHIFT, false), ctx(Some(spec))),
            HookDecision::PASS
        );
        // Any late F2 repeat or F2 up MUST still be swallowed (no F2 leak to VS Code / Explorer / Excel!).
        assert_eq!(
            m.process(raw(f2, true), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(f2, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        // Subsequent normal F2 without modifiers passes through!
        assert_eq!(
            m.process(raw(f2, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(f2, false), ctx(Some(spec))),
            HookDecision::PASS
        );
    }

    #[test]
    fn combo_trigger_first_release_emits_released_once() {
        let spec = parse_shortcut("Alt+Space").unwrap();
        let mut m = HookMachine::default();

        assert_eq!(
            m.process(raw(VK_LMENU, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_SPACE, true), ctx(Some(spec))),
            pressed(true, HookAction::InjectMask)
        );
        assert_eq!(
            m.process(injected_mask_up(), ctx(Some(spec))),
            HookDecision::PASS
        );
        // Release Space first -> Released + swallow.
        assert_eq!(
            m.process(raw(VK_SPACE, false), ctx(Some(spec))),
            released(true)
        );
        // Releasing Alt afterwards does not emit a second Released.
        assert_eq!(
            m.process(raw(VK_LMENU, false), ctx(Some(spec))),
            HookDecision::PASS
        );
    }

    #[test]
    fn single_key_push_to_talk_swallows_down_repeat_up_and_azerty_altgr() {
        // CapsLock
        let caps = parse_shortcut("CapsLock").unwrap();
        let mut m = HookMachine::default();
        assert_eq!(
            m.process(raw(VK_CAPITAL, true), ctx(Some(caps))),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VK_CAPITAL, true), ctx(Some(caps))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(VK_CAPITAL, false), ctx(Some(caps))),
            released(true)
        );

        // RightCtrl via generic VK_CONTROL + extended flag
        let rctrl = parse_shortcut("RightCtrl").unwrap();
        let rctrl_down = RawKeyEvent {
            vk: u32::from(VK_CONTROL.0),
            scan_code: 0x1D,
            extended: true,
            injected: false,
            down: true,
        };
        let rctrl_up = RawKeyEvent {
            down: false,
            ..rctrl_down
        };
        assert_eq!(
            m.process(rctrl_down, ctx(Some(rctrl))),
            pressed(true, HookAction::None)
        );
        assert_eq!(m.process(rctrl_up, ctx(Some(rctrl))), released(true));
        // LeftCtrl must NOT trigger RightCtrl binding.
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(rctrl))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(rctrl))),
            HookDecision::PASS
        );

        // Step 4 key-up clears stale modifier bit when RightCtrl was held across rebind.
        assert_eq!(
            m.process(raw(VK_RCONTROL, true), ctx(None)),
            HookDecision::PASS
        );
        assert_eq!(m.mod_bits & BIT_RCTRL, BIT_RCTRL);
        assert_eq!(
            m.process(raw(VK_RCONTROL, false), ctx(Some(rctrl))),
            HookDecision::PASS
        );
        assert_eq!(m.mod_bits & BIT_RCTRL, 0);

        // RightAlt on French AZERTY (fake VK_LCONTROL scanCode 0x21D + VK_RMENU)
        let ralt = parse_shortcut("RightAlt").unwrap();
        let fake_ctrl_down = RawKeyEvent {
            vk: u32::from(VK_LCONTROL.0),
            scan_code: ALTGR_FAKE_LCTRL_SCANCODE,
            extended: false,
            injected: false,
            down: true,
        };
        let fake_ctrl_up = RawKeyEvent {
            down: false,
            ..fake_ctrl_down
        };
        assert_eq!(
            m.process(fake_ctrl_down, ctx(Some(ralt))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(VK_RMENU, true), ctx(Some(ralt))),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(fake_ctrl_up, ctx(Some(ralt))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(VK_RMENU, false), ctx(Some(ralt))),
            released(true)
        );
    }

    #[test]
    fn escape_cancels_when_armed_and_swallows_second_escape_while_shortcut_active() {
        let spec = parse_shortcut("Ctrl+Win").unwrap();
        let mut m = HookMachine::default();
        let armed = HookCtx {
            escape_armed: true,
            ..ctx(Some(spec))
        };
        // Disarmed & idle: Escape passes through untouched.
        assert_eq!(
            m.process(raw(VK_ESCAPE, true), ctx(None)),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_ESCAPE, false), ctx(None)),
            HookDecision::PASS
        );

        // Hold Ctrl+Win -> active.
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            pressed(true, HookAction::None)
        );
        // First Escape cancels and swallows.
        assert_eq!(
            m.process(raw(VK_ESCAPE, true), armed),
            HookDecision::swallow_emit(HookEvent::Cancel)
        );
        assert_eq!(
            m.process(raw(VK_ESCAPE, true), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(VK_ESCAPE, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );

        // Second Escape while Ctrl+Win is STILL active (disarmed now!) MUST still
        // be swallowed so Ctrl+Esc never opens the Start Menu.
        assert_eq!(
            m.process(raw(VK_ESCAPE, true), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(VK_ESCAPE, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );

        // Release Ctrl+Win -> next Escape passes through normally.
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            released(true)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_ESCAPE, true), ctx(Some(spec))),
            HookDecision::PASS
        );
    }

    #[test]
    fn injected_keys_are_always_ignored() {
        let spec = parse_shortcut("RightCtrl").unwrap();
        let mut m = HookMachine::default();
        let armed = HookCtx {
            escape_armed: true,
            ..ctx(Some(spec))
        };
        let injected_rctrl = RawKeyEvent {
            vk: u32::from(VK_RCONTROL.0),
            scan_code: 0,
            extended: true,
            injected: true,
            down: true,
        };
        let injected_esc = RawKeyEvent {
            vk: u32::from(VK_ESCAPE.0),
            scan_code: 0,
            extended: false,
            injected: true,
            down: true,
        };
        assert_eq!(m.process(injected_rctrl, armed), HookDecision::PASS);
        assert_eq!(m.process(injected_esc, armed), HookDecision::PASS);
    }

    #[test]
    fn reset_keys_clears_stuck_modifiers() {
        let spec = parse_shortcut("Ctrl+Shift+F2").unwrap();
        let f2 = VIRTUAL_KEY(VK_F1.0 + 1);
        let mut m = HookMachine::default();
        m.process(raw(VK_LCONTROL, true), ctx(Some(spec)));
        m.process(raw(VK_LSHIFT, true), ctx(Some(spec)));
        // After SessionLocked reset_gen increments to 1, bare F2 must NOT fire!
        let after_reset = HookCtx {
            reset_gen: 1,
            ..ctx(Some(spec))
        };
        assert_eq!(m.process(raw(f2, true), after_reset), HookDecision::PASS);
    }

    #[test]
    fn a_trigger_held_across_a_reset_stays_swallowed_until_its_release() {
        for (shortcut, modifier, trigger) in [
            ("F13", None, VK_F13),
            ("RightCtrl", None, VK_RCONTROL),
            ("Alt+Space", Some(VK_LMENU), VK_SPACE),
        ] {
            let spec = Some(parse_shortcut(shortcut).unwrap());
            let alt_down = |vk: u16| Some(vk) == modifier.map(|m| m.0);
            let at = |now_ms, reset_gen| HookCtx {
                now_ms,
                reset_gen,
                is_physically_down: Some(&alt_down),
                ..ctx(spec)
            };
            let mut m = HookMachine::default();
            if let Some(modifier) = modifier {
                m.process(raw(modifier, true), at(0, 0));
            }
            assert_eq!(
                m.process(raw(trigger, true), at(10, 0)).emit,
                Some(HookEvent::Pressed)
            );
            // The refusal resets the hook while the key keeps repeating: no new
            // press, and nothing reaches the focused field.
            for now in (500..5_000).step_by(33) {
                assert_eq!(
                    m.process(raw(trigger, true), at(now, 1)),
                    HookDecision::SWALLOW,
                    "{shortcut}"
                );
            }
            assert_eq!(
                m.process(raw(trigger, false), at(5_010, 1)),
                HookDecision::SWALLOW
            );
            // The next real press works, with the modifier still down.
            assert_eq!(
                m.process(raw(trigger, true), at(5_300, 1)).emit,
                Some(HookEvent::Pressed),
                "{shortcut}"
            );
        }
    }

    #[test]
    fn a_key_up_lost_after_a_reset_does_not_eat_the_next_press() {
        let spec = Some(parse_shortcut("F13").unwrap());
        let at = |now_ms, reset_gen| HookCtx {
            reset_gen,
            ..ctx_at(spec, now_ms)
        };
        let mut m = HookMachine::default();
        m.process(raw(VK_F13, true), at(0, 0));
        m.process(raw(VK_F13, true), at(30, 1));
        assert_eq!(
            m.process(raw(VK_F13, true), at(9_000, 1)),
            HookDecision::swallow_emit(HookEvent::Pressed)
        );
    }

    #[test]
    fn an_elevated_foreground_ends_a_held_single_key() {
        let spec = Some(parse_shortcut("RightCtrl").unwrap());
        let mut m = HookMachine::default();
        assert!(!m.holds_shortcut());
        m.process(raw(VK_RCONTROL, true), ctx(spec));
        assert!(m.holds_shortcut());
        assert!(m.lose_keyboard());
        assert!(!m.holds_shortcut() && !m.lose_keyboard());
        // Escape is free again and the shortcut still works.
        assert_eq!(
            m.process(raw(VK_ESCAPE, true), ctx(spec)),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RCONTROL, true), ctx(spec)),
            HookDecision::swallow_emit(HookEvent::Pressed)
        );
    }

    #[test]
    fn a_silent_hook_is_renewed_only_when_input_went_on() {
        let long = HOOK_SILENCE_MS as u32;
        assert!(hook_looks_dropped(long + 500, 100, long));
        // Nobody at the computer: nothing to detect.
        assert!(!hook_looks_dropped(long * 10, 100, 100));
        // A recent key proves the hook works.
        assert!(!hook_looks_dropped(long + 500, long, long + 400));
        // Across the 49.7-day wrap of the tick count.
        assert!(hook_looks_dropped(long, 0u32.wrapping_sub(100), long - 5));
    }

    #[test]
    fn ctrl_win_chord_works_in_both_press_and_release_orders_with_minimal_mask() {
        let spec = parse_shortcut("Ctrl+Win").unwrap();
        let mut m = HookMachine::default();

        // 1) Ctrl down -> Win down -> Win up -> Ctrl up.
        //    Explorer never saw Win down, so NO 0xE8 mask is needed!
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            released(true)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::PASS
        );

        // 2) Ctrl down -> Win down -> Ctrl up FIRST -> Win up (Win up STILL swallowed!).
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            released(false)
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );

        // 3) Win down FIRST -> Ctrl down -> Win up FIRST -> Ctrl up.
        //    Explorer DID see Win down, so InjectMask runs immediately!
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            pressed(true, HookAction::InjectMask)
        );
        // 3a) Preemption/burst guard: if Win up arrives BEFORE injected 0xE8 up clears
        //     pending_chord_mask, hook_proc injects [0xE8 DOWN, 0xE8 UP, Win UP] atomically!
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, false), ctx(Some(spec))),
            HookDecision {
                swallow: true,
                emit: Some(HookEvent::Released),
                pre_emit: None,
                action: HookAction::InjectMaskThenKeyUp {
                    vk: VK_LWIN.0,
                    scan_code: 0x5B,
                    extended: true,
                },
            }
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );

        // 3b) Normal case where 0xE8 up lands before Win up -> plain pass-through on Win up.
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            pressed(true, HookAction::InjectMask)
        );
        assert_eq!(
            m.process(injected_mask_up(), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            released(false)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );

        // 4) Bare Win tap passes through untouched (Start Menu works normally).
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            HookDecision::PASS
        );

        // 5) Ctrl+Shift+Win passes through (extra modifier does not trigger Ctrl+Win).
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LSHIFT, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LSHIFT, false), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::PASS
        );

        // 6) Stale Ctrl bit (missed key-up in elevated window) is pruned so bare Win is not hijacked.
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        let ctrl_not_down = |vk: u16| vk == VK_LWIN.0;
        let check_ctx = HookCtx {
            is_physically_down: Some(&ctrl_not_down),
            ..ctx(Some(spec))
        };
        assert_eq!(m.process(raw(VK_LWIN, true), check_ctx), HookDecision::PASS);
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            HookDecision::PASS
        );
    }

    #[test]
    fn late_hook_answer_does_not_leave_the_trigger_stuck() {
        let spec = parse_shortcut("Ctrl+Win").ok();
        let mut m = HookMachine::default();
        // Windows gave up waiting: Win went down for everyone.
        let ignored = |vk: u16| vk == VK_LCONTROL.0 || vk == VK_LWIN.0;
        let late = HookCtx {
            is_physically_down: Some(&ignored),
            ..ctx(spec)
        };
        assert_eq!(m.process(raw(VK_LCONTROL, true), late), HookDecision::PASS);
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, true), late),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, false), late),
            HookDecision {
                swallow: true,
                emit: Some(HookEvent::Released),
                pre_emit: None,
                action: HookAction::InjectMaskThenKeyUp {
                    vk: VK_LWIN.0,
                    scan_code: 0x5B,
                    extended: true,
                },
            }
        );

        // Those key-ups were lost as well: the next key typed frees both keys,
        // once.
        m.process(raw(VK_LCONTROL, false), late);
        let stuck = HookCtx {
            is_physically_down: Some(&ignored),
            ..late
        };
        assert_eq!(
            m.process(raw(VK_SPACE, true), stuck),
            HookDecision {
                action: HookAction::ReleaseStuck {
                    mods: BIT_LCTRL | BIT_LWIN
                },
                ..HookDecision::PASS
            }
        );
        assert_eq!(m.process(raw(VK_SPACE, true), stuck), HookDecision::PASS);
    }

    #[test]
    fn a_reset_still_frees_a_stuck_modifier() {
        let spec = parse_shortcut("Ctrl+Win").ok();
        let mut m = HookMachine::default();
        m.process(raw(VK_LCONTROL, true), ctx(spec));
        m.process(raw(VK_LWIN, true), ctx(spec));
        m.process(raw(VK_LWIN, false), ctx(spec));
        m.process(raw(VK_LCONTROL, false), ctx(spec));
        let win = |vk: u16| vk == VK_LWIN.0;
        let after_reset = HookCtx {
            is_physically_down: Some(&win),
            reset_gen: 1,
            ..ctx(spec)
        };
        assert_eq!(
            m.process(raw(VK_SPACE, true), after_reset).action,
            HookAction::ReleaseStuck { mods: BIT_LWIN }
        );
    }

    #[test]
    fn capturing_a_new_shortcut_ends_a_held_take_once() {
        let spec = parse_shortcut("Ctrl+Win").ok();
        let mut m = HookMachine::default();
        m.process(raw(VK_LCONTROL, true), ctx(spec));
        let started = m.process(raw(VK_LWIN, true), ctx(spec));
        assert_eq!(started.emit, Some(HookEvent::Pressed));
        let paused = HookCtx {
            capture_paused: true,
            ..ctx(spec)
        };
        let up = m.process(raw(VK_LWIN, false), paused);
        assert_eq!(up.emit, Some(HookEvent::Released));
        assert!(!up.swallow);
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), paused),
            HookDecision::PASS
        );
    }

    #[test]
    fn a_modifier_pressed_out_of_sight_is_not_released() {
        let spec = parse_shortcut("Ctrl+Win").ok();
        let mut m = HookMachine::default();
        for (key, down) in [
            (VK_LCONTROL, true),
            (VK_LWIN, true),
            (VK_LWIN, false),
            (VK_LCONTROL, false),
        ] {
            m.process(raw(key, down), ctx(spec));
        }
        let up = |_: u16| false;
        let nothing_held = HookCtx {
            is_physically_down: Some(&up),
            ..ctx(spec)
        };
        assert_eq!(
            m.process(raw(VK_SPACE, true), nothing_held),
            HookDecision::PASS
        );
        // Ctrl went down over an administrator window, which this hook never saw.
        let ctrl = |vk: u16| vk == VK_LCONTROL.0;
        let ctrl_held = HookCtx {
            is_physically_down: Some(&ctrl),
            ..ctx(spec)
        };
        assert_eq!(
            m.process(raw(VK_SPACE, true), ctrl_held),
            HookDecision::PASS
        );
    }

    #[test]
    fn a_modifier_really_held_is_never_released() {
        let spec = parse_shortcut("Ctrl+Win").ok();
        let win = |vk: u16| vk == VK_LWIN.0;
        let held = HookCtx {
            is_physically_down: Some(&win),
            ..ctx(spec)
        };
        // Pressed again by the person after a take, or held by another tool.
        for injected in [false, true] {
            let mut m = HookMachine::default();
            m.process(raw(VK_LCONTROL, true), ctx(spec));
            m.process(raw(VK_LWIN, true), ctx(spec));
            m.process(raw(VK_LWIN, false), ctx(spec));
            m.process(raw(VK_LCONTROL, false), ctx(spec));
            let again = RawKeyEvent {
                injected,
                ..raw(VK_LWIN, true)
            };
            assert_eq!(m.process(again, held), HookDecision::PASS);
            assert_eq!(m.process(raw(VK_SPACE, true), held), HookDecision::PASS);
        }
    }

    #[test]
    fn ctrl_win_plus_key_within_1000ms_aborts_and_replays_swallowed_modifier() {
        let spec = parse_shortcut("Ctrl+Win").unwrap();
        let mut m = HookMachine::default();

        // 1) Ctrl↓ -> Win↓ (swallowed) -> D↓ at +150ms (virtual desktop):
        //    emits Aborted, replays Win↓ with original scan/extended, lets D↓ pass!
        assert_eq!(
            m.process(
                raw_ext(VK_LCONTROL, 0x1D, false, true),
                ctx_at(Some(spec), 100)
            ),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, true), ctx_at(Some(spec), 120)),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VIRTUAL_KEY(b'D' as u16), true), ctx_at(Some(spec), 270)),
            HookDecision {
                swallow: false,
                emit: Some(HookEvent::Aborted),
                pre_emit: None,
                action: HookAction::ReplayKeyDown {
                    vk: VK_LWIN.0,
                    scan_code: 0x5B,
                    extended: true,
                },
            }
        );
        // Subsequent Ctrl+Win+← while still holding Ctrl+Win passes through untouched!
        assert_eq!(
            m.process(raw(VK_LEFT, true), ctx_at(Some(spec), 400)),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LEFT, false), ctx_at(Some(spec), 450)),
            HookDecision::PASS
        );
        // Releasing Win and Ctrl passes both key-ups through cleanly (matching replayed Win↓).
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, false), ctx_at(Some(spec), 500)),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(
                raw_ext(VK_LCONTROL, 0x1D, false, false),
                ctx_at(Some(spec), 520)
            ),
            HookDecision::PASS
        );
        assert_eq!(m.mod_bits, 0);

        // 2) Win↓ -> Ctrl↓ (swallowed) -> Left↓ at +200ms: replays Ctrl↓!
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, true), ctx_at(Some(spec), 1000)),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(
                raw_ext(VK_LCONTROL, 0x1D, false, true),
                ctx_at(Some(spec), 1050)
            ),
            pressed(true, HookAction::InjectMask)
        );
        assert_eq!(
            m.process(raw(VK_LEFT, true), ctx_at(Some(spec), 1250)),
            HookDecision {
                swallow: false,
                emit: Some(HookEvent::Aborted),
                pre_emit: None,
                action: HookAction::ReplayKeyDown {
                    vk: VK_LCONTROL.0,
                    scan_code: 0x1D,
                    extended: false,
                },
            }
        );
        assert_eq!(
            m.process(
                raw_ext(VK_LCONTROL, 0x1D, false, false),
                ctx_at(Some(spec), 1300)
            ),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(
                raw_ext(VK_LWIN, 0x5B, true, false),
                ctx_at(Some(spec), 1320)
            ),
            HookDecision::PASS
        );

        // 3) Key pressed AFTER > 1000 ms of dictation does NOT abort the active take!
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx_at(Some(spec), 2000)),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw_ext(VK_LWIN, 0x5B, true, true), ctx_at(Some(spec), 2010)),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(
                raw(VIRTUAL_KEY(b'D' as u16), true),
                ctx_at(Some(spec), 3500)
            ),
            HookDecision::PASS
        );
        assert!(m.shortcut_active);
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx_at(Some(spec), 3600)),
            released(true)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx_at(Some(spec), 3620)),
            HookDecision::PASS
        );
    }

    #[test]
    fn retapping_win_or_ctrl_while_partner_stays_held_retriggers_cleanly() {
        let spec = parse_shortcut("Ctrl+Win").unwrap();
        let mut m = HookMachine::default();

        // Scenario A: Win↓ Ctrl↓ Win↑ Win↓ Win↑ Ctrl↑
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            pressed(true, HookAction::InjectMask)
        );
        assert_eq!(
            m.process(injected_mask_up(), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            released(false)
        );
        // Re-tap Win while Ctrl is still physically held & swallowed:
        // passes Win↓, emits Pressed, AND injects 0xE8 mask so Win↑ won't open Start!
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            pressed(false, HookAction::InjectMask)
        );
        assert_eq!(
            m.process(injected_mask_up(), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            released(false)
        );
        // Final Ctrl↑ still pairs the originally swallowed Ctrl↓ cleanly.
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        assert_eq!(m.mod_bits, 0);
        assert_eq!(m.swallowed_trigger_vk, 0);

        // Scenario B (mirror): Ctrl↓ Win↓ Ctrl↑ Ctrl↓ Ctrl↑ Win↑
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            released(false)
        );
        // Re-tap Ctrl while Win is still swallowed: no 0xE8 mask needed!
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            pressed(false, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            released(false)
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(spec))),
            HookDecision::SWALLOW
        );
        assert_eq!(m.mod_bits, 0);
        assert_eq!(m.swallowed_trigger_vk, 0);
    }

    #[test]
    fn azerty_altgr_does_not_trigger_ctrl_win_or_alt_space() {
        let ctrl_win = parse_shortcut("Ctrl+Win").unwrap();
        let alt_space = parse_shortcut("Alt+Space").unwrap();
        let fake_ctrl_down = RawKeyEvent {
            vk: u32::from(VK_LCONTROL.0),
            scan_code: ALTGR_FAKE_LCTRL_SCANCODE,
            extended: false,
            injected: false,
            down: true,
        };
        let fake_ctrl_up = RawKeyEvent {
            down: false,
            ..fake_ctrl_down
        };

        // 1) Win↓ + AltGr↓ must NOT trigger Ctrl+Win!
        let mut m = HookMachine::default();
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(fake_ctrl_down, ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RMENU, true), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(m.mod_bits & BIT_LCTRL, 0);
        assert!(m.altgr_fake_ctrl);
        assert_eq!(
            m.process(fake_ctrl_up, ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RMENU, false), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert!(!m.altgr_fake_ctrl);

        // 2) AltGr↓ + Win↓ must NOT trigger Ctrl+Win!
        assert_eq!(
            m.process(fake_ctrl_down, ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RMENU, true), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, false), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(fake_ctrl_up, ctx(Some(ctrl_win))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RMENU, false), ctx(Some(ctrl_win))),
            HookDecision::PASS
        );

        // 3) AltGr + Space must NOT trigger Alt+Space!
        assert_eq!(
            m.process(fake_ctrl_down, ctx(Some(alt_space))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RMENU, true), ctx(Some(alt_space))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_SPACE, true), ctx(Some(alt_space))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_SPACE, false), ctx(Some(alt_space))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(fake_ctrl_up, ctx(Some(alt_space))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_RMENU, false), ctx(Some(alt_space))),
            HookDecision::PASS
        );
    }

    #[test]
    fn stale_uac_swallowed_trigger_is_pruned_and_ctrl_c_passes_cleanly() {
        let spec = parse_shortcut("Ctrl+Win").unwrap();
        let mut m = HookMachine::default();

        // User activates Ctrl+Win, then UAC pops up and eats both key-ups.
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LWIN, true), ctx(Some(spec))),
            pressed(true, HookAction::None)
        );
        assert!(m.shortcut_active);
        assert_eq!(m.swallowed_trigger_vk, VK_LWIN.0);

        // User closes UAC and presses Ctrl+C: live OS state reports nothing held before Ctrl↓.
        let none_held = |_vk: u16| false;
        let check_ctx = HookCtx {
            is_physically_down: Some(&none_held),
            ..ctx(Some(spec))
        };
        // Ctrl↓ prunes stale BIT_LCTRL & swallowed VK_LWIN, emits Released, and passes Ctrl↓!
        assert_eq!(
            m.process(raw(VK_LCONTROL, true), check_ctx),
            released(false)
        );
        assert!(!m.shortcut_active);
        assert_eq!(m.swallowed_trigger_vk, 0);
        // C↓ passes through completely unswallowed!
        assert_eq!(
            m.process(raw(VIRTUAL_KEY(b'C' as u16), true), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VIRTUAL_KEY(b'C' as u16), false), ctx(Some(spec))),
            HookDecision::PASS
        );
        assert_eq!(
            m.process(raw(VK_LCONTROL, false), ctx(Some(spec))),
            HookDecision::PASS
        );
    }

    #[test]
    fn capture_paused_swallows_nothing_and_suppresses_autorepeat_after_resume() {
        let caps = parse_shortcut("CapsLock").unwrap();
        let mut m = HookMachine::default();
        let paused = HookCtx {
            spec: Some(caps),
            escape_armed: true,
            capture_paused: true,
            ..ctx(Some(caps))
        };

        // While capturing: Escape and CapsLock both pass through with zero emissions.
        assert_eq!(m.process(raw(VK_ESCAPE, true), paused), HookDecision::PASS);
        assert_eq!(m.process(raw(VK_ESCAPE, false), paused), HookDecision::PASS);
        assert_eq!(m.process(raw(VK_CAPITAL, true), paused), HookDecision::PASS);

        // Capture resumes while user is STILL holding CapsLock: auto-repeat MUST NOT trigger!
        assert_eq!(
            m.process(raw(VK_CAPITAL, true), ctx(Some(caps))),
            HookDecision::PASS
        );
        // Key-up passes cleanly and lifts suppression.
        assert_eq!(
            m.process(raw(VK_CAPITAL, false), ctx(Some(caps))),
            HookDecision::PASS
        );

        // Next fresh CapsLock press triggers Push-to-Talk normally!
        assert_eq!(
            m.process(raw(VK_CAPITAL, true), ctx(Some(caps))),
            pressed(true, HookAction::None)
        );
        assert_eq!(
            m.process(raw(VK_CAPITAL, false), ctx(Some(caps))),
            released(true)
        );
    }

    #[test]
    fn real_hook_starts_rebinds_toggles_escape_pauses_reinstalls_and_drops() {
        let hook = KeyboardHook::start("Ctrl+Win", |_| {}, || {}, || {}).unwrap();
        assert!(hook.is_active());
        hook.set_escape_active(true);
        hook.set_escape_active(false);
        hook.set_capture_paused(true);
        hook.set_capture_paused(false);
        assert!(hook.rebind("RightCtrl").is_ok());
        assert!(hook.rebind("Ctrl+Win").is_ok());
        assert!(hook.rebind("Super+H").is_err());
        assert!(hook.rebind("Alt+F4").is_err());
        hook.reset_keys();
        hook.reinstall_hook();
        assert!(hook.is_active());
        drop(hook);
    }
}
