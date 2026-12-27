//! Linux global dictation shortcut and Escape cancellation.
//!
//! Architecture:
//! - One supervisor thread (`sambler-kbd-hook`) runs the first backend that
//!   works and reconnects with a backoff when it is lost:
//!   - X11: XInput2 raw key events on the root window (no grab, any focus);
//!   - Wayland: evdev, when `/dev/input/event*` is readable;
//!   - Wayland fallback: the `GlobalShortcuts` desktop portal.
//! - One dispatcher thread (`sambler-kbd-dispatch`) runs the caller's callbacks
//!   in order, off the input thread.
//! - [`LinuxHookMachine`] turns key edges into shortcut events. It is pure: no
//!   clock, no I/O.
//!
//! Unlike the Windows hook, these backends only observe: the shortcut is never
//! swallowed and still reaches the focused application.
//!
//! Privacy rule: key events are matched against the bound shortcut in memory
//! and immediately forgotten. Nothing here logs or records keystrokes.

use super::session;
use crate::i18n::{Locale, t};
use crate::ipc::DisplayServer;
use crate::model::KeyEdge;
use std::{
    cell::Cell,
    collections::HashMap,
    error::Error,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type BackendResult = Result<(), Box<dyn Error>>;

/// Window after activation during which another key means the user wanted a
/// desktop shortcut (`Ctrl+Super+Left`), so the nascent take is aborted.
const CHORD_ABORT_WINDOW_MS: u64 = 1000;
/// Age after which held keys are checked against the real keyboard state, in
/// case a key-up was lost (VT switch, unplugged keyboard).
const RECONCILE_AFTER_MS: u64 = 1500;

const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------- key identity

// Keys are identified by their Linux input event code (`linux/input-event-codes.h`).
const KEY_ESC: u16 = 1;
const KEY_TAB: u16 = 15;
const KEY_ENTER: u16 = 28;
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTALT: u16 = 56;
const KEY_SPACE: u16 = 57;
const KEY_CAPSLOCK: u16 = 58;
const KEY_F1: u16 = 59;
const KEY_F4: u16 = 62;
const KEY_F11: u16 = 87;
const KEY_KPENTER: u16 = 96;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_RIGHTALT: u16 = 100;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;
const KEY_F13: u16 = 183;
const KEY_F24: u16 = 194;
/// Stand-in for a key that must not be mistaken for the letter at its position.
const KEY_UNKNOWN: u16 = 240;

/// `KEY_A` to `KEY_Z`.
const LETTERS: [u16; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45,
    21, 44,
];
/// `KEY_0` to `KEY_9`.
const DIGITS: [u16; 10] = [11, 2, 3, 4, 5, 6, 7, 8, 9, 10];
/// `KEY_KP0` to `KEY_KP9`.
const KEYPAD: [u16; 10] = [82, 79, 80, 81, 75, 76, 77, 71, 72, 73];

/// Other keys usable in a combination: code, accepted spellings, X keysym name.
const NAMED_KEYS: &[(u16, &[&str], &str)] = &[
    (KEY_SPACE, &["SPACE"], "space"),
    (KEY_TAB, &["TAB"], "Tab"),
    (KEY_ENTER, &["ENTER", "RETURN"], "Return"),
    (14, &["BACKSPACE"], "BackSpace"),
    (110, &["INSERT", "INS"], "Insert"),
    (111, &["DELETE", "DEL"], "Delete"),
    (102, &["HOME"], "Home"),
    (107, &["END"], "End"),
    (104, &["PAGEUP", "PGUP"], "Page_Up"),
    (109, &["PAGEDOWN", "PGDN", "PGDOWN"], "Page_Down"),
    (103, &["UP", "ARROWUP"], "Up"),
    (108, &["DOWN", "ARROWDOWN"], "Down"),
    (105, &["LEFT", "ARROWLEFT"], "Left"),
    (106, &["RIGHT", "ARROWRIGHT"], "Right"),
    (119, &["PAUSE"], "Pause"),
    (70, &["SCROLLLOCK"], "Scroll_Lock"),
    (99, &["PRINTSCREEN"], "Print"),
    (78, &["NUMPADADD"], "KP_Add"),
    (74, &["NUMPADSUBTRACT"], "KP_Subtract"),
    (55, &["NUMPADMULTIPLY"], "KP_Multiply"),
    (98, &["NUMPADDIVIDE"], "KP_Divide"),
    (83, &["NUMPADDECIMAL"], "KP_Decimal"),
    (12, &["MINUS", "-"], "minus"),
    (13, &["EQUAL", "="], "equal"),
    (26, &["BRACKETLEFT", "["], "bracketleft"),
    (27, &["BRACKETRIGHT", "]"], "bracketright"),
    (43, &["BACKSLASH", "\\"], "backslash"),
    (39, &["SEMICOLON", ";"], "semicolon"),
    (40, &["QUOTE", "'"], "apostrophe"),
    (41, &["BACKQUOTE", "`"], "grave"),
    (51, &["COMMA", ","], "comma"),
    (52, &["PERIOD", "."], "period"),
    (53, &["SLASH", "/"], "slash"),
    (86, &["INTLBACKSLASH", "OEM102"], "less"),
];

fn function_key(n: u16) -> Option<u16> {
    match n {
        1..=10 => Some(KEY_F1 + n - 1),
        11 | 12 => Some(KEY_F11 + n - 11),
        13..=24 => Some(KEY_F13 + n - 13),
        _ => None,
    }
}

const MOD_CTRL: u8 = 1 << 0;
const MOD_SHIFT: u8 = 1 << 1;
const MOD_ALT: u8 = 1 << 2;
const MOD_SUPER: u8 = 1 << 3;
/// Right Alt acting as AltGr: never part of a shortcut, but prevents a match.
const MOD_ALTGR: u8 = 1 << 4;

const MODIFIER_KEYS: [(u16, u8); 8] = [
    (KEY_LEFTCTRL, MOD_CTRL),
    (KEY_RIGHTCTRL, MOD_CTRL),
    (KEY_LEFTSHIFT, MOD_SHIFT),
    (KEY_RIGHTSHIFT, MOD_SHIFT),
    (KEY_LEFTALT, MOD_ALT),
    (KEY_RIGHTALT, MOD_ALT),
    (KEY_LEFTMETA, MOD_SUPER),
    (KEY_RIGHTMETA, MOD_SUPER),
];

fn modifier_index(key: u16) -> Option<usize> {
    MODIFIER_KEYS.iter().position(|&(code, _)| code == key)
}

/// Keyboard layout as seen by the X server (native X11 or XWayland).
///
/// Shortcut letters follow the character printed on the key, as on Windows:
/// `Ctrl+Shift+A` is the "A" key on AZERTY too. Digits follow the position.
#[derive(Clone, Debug, PartialEq, Eq)]
struct KeyLayout {
    /// Key identity for each X keycode (evdev code + 8).
    by_keycode: [u16; 256],
    /// Right Alt types third-level characters instead of acting as Alt.
    altgr: bool,
}

impl KeyLayout {
    /// US positions, used until (or unless) the real layout is known.
    fn physical() -> Self {
        Self {
            by_keycode: std::array::from_fn(|keycode| canonical_key(keycode as u8, 0)),
            altgr: false,
        }
    }

    fn from_keysyms(first_keycode: u8, per_keycode: usize, keysyms: &[u32]) -> Self {
        let mut layout = Self::physical();
        if per_keycode == 0 {
            return layout;
        }
        for (keycode, symbols) in (first_keycode..=255).zip(keysyms.chunks(per_keycode)) {
            let key = canonical_key(keycode, symbols[0]);
            layout.by_keycode[usize::from(keycode)] = key;
            // ISO_Level3_Shift or Mode_switch.
            if key == KEY_RIGHTALT && matches!(symbols[0], 0xfe03 | 0xff7e) {
                layout.altgr = true;
            }
        }
        layout
    }

    fn key_at_keycode(&self, keycode: u8) -> u16 {
        self.by_keycode[usize::from(keycode)]
    }

    fn key_at_evdev(&self, code: u16) -> u16 {
        match u8::try_from(code + 8) {
            Ok(keycode) => self.key_at_keycode(keycode),
            Err(_) => code,
        }
    }
}

/// Identify a key from its X keycode and unshifted keysym (0 when unknown).
fn canonical_key(keycode: u8, keysym: u32) -> u16 {
    let physical = match u16::from(keycode).saturating_sub(8) {
        KEY_KPENTER => KEY_ENTER,
        code => code,
    };
    match keysym {
        0x61..=0x7a => LETTERS[(keysym - 0x61) as usize],
        0x41..=0x5a => LETTERS[(keysym - 0x41) as usize],
        0x20 => KEY_SPACE,
        0xffbe..=0xffd5 => function_key((keysym - 0xffbe) as u16 + 1).unwrap_or(physical),
        0xff1b => KEY_ESC,
        0xffe1 => KEY_LEFTSHIFT,
        0xffe2 => KEY_RIGHTSHIFT,
        0xffe3 => KEY_LEFTCTRL,
        0xffe4 => KEY_RIGHTCTRL,
        0xffe5 => KEY_CAPSLOCK,
        0xffe9 => KEY_LEFTALT,
        0xffea => KEY_RIGHTALT,
        // Super, or Meta when the layout puts it on the logo key.
        0xffeb | 0xffe7 => KEY_LEFTMETA,
        0xffec | 0xffe8 => KEY_RIGHTMETA,
        // Punctuation or a dead key where US keyboards have a letter (AZERTY
        // "," on the M position). Other scripts keep the physical position.
        0x21..=0xff | 0xfe50..=0xfe93 if LETTERS.contains(&physical) => KEY_UNKNOWN,
        _ => physical,
    }
}

// ------------------------------------------------------------- shortcut parsing

/// Parsed dictation shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutSpec {
    /// Modifiers and one key (`Alt+Space`, `Ctrl+Shift+F2`).
    Combo { mods: u8, trigger: u16 },
    /// One dedicated Push-to-Talk key (`RightCtrl`, `RightAlt`, `RightShift`,
    /// `CapsLock`, `F13` to `F24`).
    SingleKey { key: u16 },
    /// Two modifiers in either order (`Ctrl+Super`).
    ModifierChord { mods: u8 },
}

impl ShortcutSpec {
    /// Whether matching needs the real layout rather than US positions.
    fn depends_on_layout(self) -> bool {
        matches!(self, Self::Combo { mods, trigger }
            if mods & MOD_ALT != 0 || LETTERS.contains(&trigger))
    }

    /// Trigger in the XDG shortcuts format, as a hint for the desktop portal.
    /// The format requires a key, so the chord ends with the Super keysym.
    fn portal_trigger(self) -> String {
        let (mods, key) = match self {
            Self::ModifierChord { mods } => (mods & !MOD_SUPER, "Super_L".to_string()),
            Self::SingleKey { key } => (0, keysym_name(key)),
            Self::Combo { mods, trigger } => (mods, keysym_name(trigger)),
        };
        let mut out = String::new();
        for (bit, name) in [
            (MOD_CTRL, "CTRL+"),
            (MOD_ALT, "ALT+"),
            (MOD_SHIFT, "SHIFT+"),
        ] {
            if mods & bit != 0 {
                out.push_str(name);
            }
        }
        out + &key
    }
}

fn keysym_name(key: u16) -> String {
    let index = |table: &[u16]| table.iter().position(|&code| code == key);
    if let Some(i) = index(&LETTERS) {
        return char::from(b'a' + i as u8).to_string();
    }
    if let Some(i) = index(&DIGITS) {
        return i.to_string();
    }
    if let Some(i) = index(&KEYPAD) {
        return format!("KP_{i}");
    }
    if let Some(n) = (1..=24).find(|&n| function_key(n) == Some(key)) {
        return format!("F{n}");
    }
    match key {
        KEY_RIGHTCTRL => "Control_R",
        KEY_RIGHTALT => "Alt_R",
        KEY_RIGHTSHIFT => "Shift_R",
        KEY_CAPSLOCK => "Caps_Lock",
        _ => NAMED_KEYS
            .iter()
            .find(|(code, ..)| *code == key)
            .map_or("", |(_, _, name)| name),
    }
    .to_string()
}

/// Parse and validate a dictation shortcut, with the same policy as Windows
/// (`platform/windows/keyboard.rs`) and the settings page (`shortcut.ts`).
pub fn parse_shortcut_for(spec: &str, locale: Locale) -> Result<ShortcutSpec, String> {
    let fail = |fr: &'static str, en: &'static str| Err(t(locale, fr, en).to_string());

    let upper = spec.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return fail("raccourci vide", "empty shortcut");
    }
    let parts: Vec<&str> = upper.split('+').map(str::trim).collect();
    if parts.iter().any(|part| part.is_empty()) {
        return fail("raccourci illisible", "invalid shortcut");
    }

    if let [a, b] = parts[..] {
        let is_ctrl = |s: &str| matches!(s, "CTRL" | "CONTROL");
        let is_super = |s: &str| matches!(s, "SUPER" | "WIN" | "WINDOWS" | "META");
        if (is_ctrl(a) && is_super(b)) || (is_super(a) && is_ctrl(b)) {
            return Ok(ShortcutSpec::ModifierChord {
                mods: MOD_CTRL | MOD_SUPER,
            });
        }
    }
    if parts.iter().any(|part| is_super_token(part)) {
        return fail(
            "les combinaisons avec la touche Super (Windows) sont réservées",
            "combinations with the Super (Windows) key are reserved",
        );
    }

    let Some((&key, modifiers)) = parts.split_last() else {
        return fail("raccourci illisible", "invalid shortcut");
    };
    if key == "F12" {
        return fail(
            "F12 est réservée aux outils de débogage",
            "F12 is reserved for debugging tools",
        );
    }
    if matches!(key, "ESCAPE" | "ESC") {
        return fail(
            "Échap est réservée à l'annulation",
            "Escape is reserved for cancellation",
        );
    }
    if modifiers.is_empty() {
        return parse_single_key(key, locale);
    }

    let mut mods = 0;
    for modifier in modifiers {
        let bit = match *modifier {
            "CTRL" | "CONTROL" => MOD_CTRL,
            "SHIFT" => MOD_SHIFT,
            "ALT" | "OPTION" => MOD_ALT,
            _ => return fail("raccourci illisible", "invalid shortcut"),
        };
        if mods & bit != 0 {
            return fail("modificateur en double", "duplicate modifier");
        }
        mods |= bit;
    }
    if mods & MOD_CTRL != 0 && mods & MOD_ALT != 0 {
        return fail(
            "Ctrl+Alt sert à AltGr sur certains claviers",
            "Ctrl+Alt is used for AltGr on some keyboards",
        );
    }
    if matches!(key, "CAPSLOCK" | "CAPS" | "CAPS_LOCK") {
        return fail(
            "Verr. Maj s'utilise seule sans modificateur",
            "Caps Lock is used alone without modifiers",
        );
    }
    let Some(trigger) = parse_trigger(key) else {
        return fail("raccourci illisible", "invalid shortcut");
    };
    if mods & MOD_ALT != 0 && trigger == KEY_F4 {
        return fail(
            "Alt+F4 est réservée par le système",
            "Alt+F4 is reserved by the system",
        );
    }
    if mods & MOD_ALT != 0 && trigger == KEY_TAB {
        return fail(
            "Alt+Tab est réservée par le système",
            "Alt+Tab is reserved by the system",
        );
    }
    if mods == MOD_SHIFT && trigger == KEY_SPACE {
        return fail(
            "Maj+Espace interfère avec la frappe",
            "Shift+Space interferes with typing",
        );
    }
    if mods.count_ones() < 2 && (LETTERS.contains(&trigger) || DIGITS.contains(&trigger)) {
        return fail(
            "les lettres et chiffres exigent deux modificateurs",
            "letters and digits require two modifiers",
        );
    }
    Ok(ShortcutSpec::Combo { mods, trigger })
}

/// Validate a dictation shortcut with localized error messages.
pub fn validate_shortcut_for(accelerator: &str, locale: Locale) -> Result<(), String> {
    parse_shortcut_for(accelerator, locale).map(|_| ())
}

fn is_super_token(token: &str) -> bool {
    matches!(
        token,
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

fn parse_single_key(token: &str, locale: Locale) -> Result<ShortcutSpec, String> {
    let key = match token {
        "RIGHTCTRL" | "RCONTROL" | "RCTRL" | "CONTROLRIGHT" | "CONTROL_RIGHT" | "RIGHTCONTROL" => {
            KEY_RIGHTCTRL
        }
        "RIGHTALT" | "RALT" | "RMENU" | "ALTRIGHT" | "ALT_RIGHT" => KEY_RIGHTALT,
        "RIGHTSHIFT" | "RSHIFT" | "SHIFTRIGHT" | "SHIFT_RIGHT" => KEY_RIGHTSHIFT,
        "CAPSLOCK" | "CAPS" | "CAPS_LOCK" => KEY_CAPSLOCK,
        "CTRL" | "CONTROL" | "LEFTCTRL" | "LCTRL" | "LCONTROL" | "CONTROLLEFT" | "CONTROL_LEFT"
        | "LEFTCONTROL" | "SHIFT" | "LEFTSHIFT" | "LSHIFT" | "SHIFTLEFT" | "SHIFT_LEFT" | "ALT"
        | "OPTION" | "LEFTALT" | "LALT" | "LMENU" | "ALTLEFT" | "ALT_LEFT" => {
            return Err(t(
                locale,
                "les modificateurs gauches seuls ne peuvent pas servir de raccourci",
                "left modifiers alone cannot be used as a shortcut",
            )
            .into());
        }
        _ => match parse_trigger(token) {
            Some(key @ KEY_F13..=KEY_F24) => key,
            _ => {
                return Err(t(
                    locale,
                    "un raccourci doit inclure un modificateur ou utiliser une touche dédiée (Ctrl droit, Alt droit, Maj droit, Verr. Maj, F13–F24)",
                    "a shortcut must include a modifier or use a dedicated key (Right Ctrl, Right Alt, Right Shift, Caps Lock, F13–F24)",
                )
                .into());
            }
        },
    };
    Ok(ShortcutSpec::SingleKey { key })
}

/// Main key of a combination, from its uppercase spelling.
fn parse_trigger(token: &str) -> Option<u16> {
    let single = |text: &str| match text.as_bytes() {
        &[byte] => Some(byte),
        _ => None,
    };
    let digit = |text: &str| {
        single(text)
            .filter(u8::is_ascii_digit)
            .map(|byte| usize::from(byte - b'0'))
    };
    if let Some(byte) = single(token.strip_prefix("KEY").unwrap_or(token))
        && byte.is_ascii_uppercase()
    {
        return Some(LETTERS[usize::from(byte - b'A')]);
    }
    if let Some(i) = digit(token.strip_prefix("DIGIT").unwrap_or(token)) {
        return Some(DIGITS[i]);
    }
    if let Some(i) = token.strip_prefix("NUMPAD").and_then(digit) {
        return Some(KEYPAD[i]);
    }
    if let Some(n) = token.strip_prefix('F').and_then(|n| n.parse().ok()) {
        return function_key(n);
    }
    NAMED_KEYS
        .iter()
        .find(|(_, names, _)| names.contains(&token))
        .map(|(code, ..)| *code)
}

// ---------------------------------------------------------------- state machine

/// A set of keys (evdev defines codes below 768).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeySet([u64; 12]);

impl KeySet {
    fn slot(key: u16) -> (usize, u64) {
        (usize::from(key) / 64, 1 << (key % 64))
    }

    fn contains(&self, key: u16) -> bool {
        let (word, bit) = Self::slot(key);
        self.0.get(word).is_some_and(|w| w & bit != 0)
    }

    /// Returns `false` when the key was already present (or is out of range).
    fn insert(&mut self, key: u16) -> bool {
        let (word, bit) = Self::slot(key);
        self.0.get_mut(word).is_some_and(|w| {
            let fresh = *w & bit == 0;
            *w |= bit;
            fresh
        })
    }

    fn remove(&mut self, key: u16) {
        let (word, bit) = Self::slot(key);
        if let Some(w) = self.0.get_mut(word) {
            *w &= !bit;
        }
    }

    fn retain_in(&mut self, other: &Self) {
        for (word, kept) in self.0.iter_mut().zip(other.0) {
            *word &= kept;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookEvent {
    Pressed,
    Released,
    Cancel,
    Aborted,
}

/// At most two events come from one key: a late release, then the key's own.
type HookEvents = [Option<HookEvent>; 2];

#[derive(Clone, Copy)]
struct HookCtx<'a> {
    spec: Option<ShortcutSpec>,
    reset_gen: u32,
    escape_armed: bool,
    capture_paused: bool,
    altgr: bool,
    now_ms: u64,
    /// Reads the keys that are really down, to recover from lost key-ups.
    snapshot: Option<&'a dyn Fn() -> Option<KeySet>>,
}

/// Pure keyboard state machine, fed by the X11 and evdev backends.
#[derive(Default)]
struct LinuxHookMachine {
    held: KeySet,
    /// When each of [`MODIFIER_KEYS`] was pressed.
    modifier_since: [u64; 8],
    /// The shortcut in progress and when it started. Kept separately from the
    /// bound shortcut so that a rebind never loses the matching release.
    active: Option<(ShortcutSpec, u64)>,
    last_reset: u32,
}

impl LinuxHookMachine {
    fn process(&mut self, key: u16, action: KeyAction, ctx: &HookCtx<'_>) -> HookEvents {
        if ctx.reset_gen != self.last_reset {
            // The controller already ended the take (lock, suspend).
            *self = Self {
                last_reset: ctx.reset_gen,
                ..Self::default()
            };
        }
        let fresh = match action {
            KeyAction::Repeat => false,
            KeyAction::Press => self.held.insert(key),
            KeyAction::Release => {
                self.held.remove(key);
                // Even while paused: a Push-to-Talk take started before the
                // capture must still end when its key is let go.
                return [self.end_if_broken(), None];
            }
        };
        if !fresh {
            return [None; 2];
        }
        if let Some(index) = modifier_index(key) {
            self.modifier_since[index] = ctx.now_ms;
        }
        // Settings are capturing a new shortcut: track keys, trigger nothing.
        if ctx.capture_paused {
            return [None; 2];
        }
        let late_release = self.reconcile_if_old(ctx);
        let event = self.press(key, ctx);
        match late_release {
            Some(_) => [late_release, event],
            None => [event, None],
        }
    }

    fn press(&mut self, key: u16, ctx: &HookCtx<'_>) -> Option<HookEvent> {
        if key == KEY_ESC {
            return ctx.escape_armed.then_some(HookEvent::Cancel);
        }
        if let Some((spec, since)) = self.active {
            let abort = modifier_index(key).is_none()
                && is_modifier_only(spec)
                && ctx.now_ms.saturating_sub(since) <= CHORD_ABORT_WINDOW_MS;
            if abort {
                self.active = None;
                return Some(HookEvent::Aborted);
            }
            return None;
        }
        let spec = ctx.spec?;
        let mods = self.modifiers(ctx.altgr, None);
        let starts = match spec {
            ShortcutSpec::SingleKey { key: bound } => key == bound,
            ShortcutSpec::Combo {
                mods: wanted,
                trigger,
            } => key == trigger && mods == wanted,
            // This very key must complete the chord, whichever comes last.
            ShortcutSpec::ModifierChord { mods: wanted } => {
                mods == wanted && self.modifiers(ctx.altgr, Some(key)) != wanted
            }
        };
        if starts {
            self.active = Some((spec, ctx.now_ms));
            return Some(HookEvent::Pressed);
        }
        None
    }

    /// Held modifiers, optionally ignoring one key.
    fn modifiers(&self, altgr: bool, except: Option<u16>) -> u8 {
        MODIFIER_KEYS
            .iter()
            .filter(|&&(key, _)| Some(key) != except && self.held.contains(key))
            .map(|&(key, bit)| {
                if altgr && key == KEY_RIGHTALT {
                    MOD_ALTGR
                } else {
                    bit
                }
            })
            .fold(0, |mods, bit| mods | bit)
    }

    fn end_if_broken(&mut self) -> Option<HookEvent> {
        let (spec, _) = self.active?;
        let holds = |mods: u8| self.modifiers(false, None) & mods == mods;
        let intact = match spec {
            ShortcutSpec::SingleKey { key } => self.held.contains(key),
            ShortcutSpec::Combo { mods, trigger } => self.held.contains(trigger) && holds(mods),
            ShortcutSpec::ModifierChord { mods } => holds(mods),
        };
        if intact {
            return None;
        }
        self.active = None;
        Some(HookEvent::Released)
    }

    /// Forget keys whose release was lost. Recent state is trusted as is: the
    /// snapshot may already be ahead of the events of a very quick tap.
    fn reconcile_if_old(&mut self, ctx: &HookCtx<'_>) -> Option<HookEvent> {
        let old = |since: u64| ctx.now_ms.saturating_sub(since) > RECONCILE_AFTER_MS;
        let suspicious = match self.active {
            Some((_, since)) => old(since),
            None => MODIFIER_KEYS
                .iter()
                .zip(self.modifier_since)
                .any(|(&(key, _), since)| self.held.contains(key) && old(since)),
        };
        if !suspicious {
            return None;
        }
        self.reconcile(&ctx.snapshot?()?)
    }

    fn reconcile(&mut self, down: &KeySet) -> Option<HookEvent> {
        self.held.retain_in(down);
        self.end_if_broken()
    }
}

/// Shortcuts made only of modifiers double as the start of ordinary shortcuts
/// (`Ctrl+Super+Left`, `RightCtrl+C`), which also reach the applications here.
fn is_modifier_only(spec: ShortcutSpec) -> bool {
    match spec {
        ShortcutSpec::ModifierChord { .. } => true,
        ShortcutSpec::SingleKey { key } => modifier_index(key).is_some(),
        ShortcutSpec::Combo { .. } => false,
    }
}

// ---------------------------------------------------------------- shared state

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wakes the backend thread from `poll` (eventfd) or from async code (watch).
struct Wake {
    fd: OwnedFd,
    version: tokio::sync::watch::Sender<u32>,
}

impl Wake {
    fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; a non-negative result is a new descriptor we own.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            // SAFETY: see above.
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            version: tokio::sync::watch::Sender::new(0),
        })
    }

    fn signal(&self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: `one` is a readable 8-byte buffer, as eventfd requires. The
        // write only fails when the counter is saturated, i.e. already readable.
        unsafe { libc::write(self.fd.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        self.version.send_modify(|v| *v = v.wrapping_add(1));
    }

    fn drain(&self) {
        drain_fd(self.fd.as_raw_fd());
    }
}

/// Empty a non-blocking descriptor whose content does not matter.
fn drain_fd(fd: RawFd) {
    let mut buffer = [0u8; 4096];
    // SAFETY: `buffer` is writable for its whole length.
    while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
}

fn pollfd(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Wait until a descriptor is ready (negative ones are ignored).
fn poll(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> io::Result<()> {
    let timeout = timeout.map_or(-1, |t| i32::try_from(t.as_millis()).unwrap_or(i32::MAX));
    loop {
        // SAFETY: `fds` is a valid slice of `pollfd` for the whole call.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

struct SharedState {
    spec: Mutex<Option<ShortcutSpec>>,
    bind_gen: AtomicU32,
    reset_gen: AtomicU32,
    escape_armed: AtomicBool,
    capture_paused: AtomicBool,
    /// A backend is currently able to detect the shortcut.
    active: AtomicBool,
    stopped: AtomicBool,
    origin: Instant,
    wake: Wake,
    /// `None` stops the dispatcher.
    events: mpsc::Sender<Option<HookEvent>>,
    /// Layout for evdev, which only reports physical positions.
    layout: Mutex<Arc<KeyLayout>>,
}

impl SharedState {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn spec(&self) -> Option<ShortcutSpec> {
        *lock(&self.spec)
    }

    fn set_spec(&self, spec: Option<ShortcutSpec>) {
        if std::mem::replace(&mut *lock(&self.spec), spec) != spec {
            self.bind_gen.fetch_add(1, Ordering::AcqRel);
            self.wake.signal();
        }
    }

    fn emit(&self, event: HookEvent) {
        let _ = self.events.send(Some(event));
    }

    /// Run one key through the machine and dispatch what it means.
    fn feed(
        &self,
        machine: &mut LinuxHookMachine,
        key: u16,
        action: KeyAction,
        altgr: bool,
        snapshot: &dyn Fn() -> Option<KeySet>,
    ) {
        let events = machine.process(
            key,
            action,
            &HookCtx {
                spec: self.spec(),
                reset_gen: self.reset_gen.load(Ordering::Acquire),
                escape_armed: self.escape_armed.load(Ordering::Acquire),
                capture_paused: self.capture_paused.load(Ordering::Acquire),
                altgr,
                now_ms: self.origin.elapsed().as_millis() as u64,
                snapshot: Some(snapshot),
            },
        );
        for event in events.into_iter().flatten() {
            self.emit(event);
        }
    }

    /// Resolves once the hook stops or, given a binding, once it changes.
    async fn interrupted(&self, bound: Option<u32>) {
        let mut wakes = self.wake.version.subscribe();
        while !self.stopped() && bound.is_none_or(|g| g == self.bind_gen.load(Ordering::Acquire)) {
            if wakes.changed().await.is_err() {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------- backend choice

fn supervise(shared: &Arc<SharedState>) {
    let mut delay = RETRY_MIN;
    while !shared.stopped() {
        let started = Instant::now();
        // Errors are expected (no permission, no portal, server restart) and
        // surface through `is_active` and `PlatformInfo`.
        let _ = run_backend(shared);
        shared.active.store(false, Ordering::Release);
        if shared.stopped() {
            return;
        }
        if started.elapsed() > RETRY_MAX {
            delay = RETRY_MIN;
        }
        let _ = poll(&mut [pollfd(shared.wake.fd.as_raw_fd())], Some(delay));
        shared.wake.drain();
        delay = (delay * 2).min(RETRY_MAX);
    }
}

/// Run the best backend until it fails or the hook stops.
fn run_backend(shared: &Arc<SharedState>) -> BackendResult {
    match session::display_server() {
        DisplayServer::X11 => run_x11(shared).or_else(|_| run_evdev(shared)),
        DisplayServer::Wayland => run_evdev(shared).or_else(|_| run_portal(shared)),
        _ if session::has_x11_display() => run_evdev(shared).or_else(|_| run_x11(shared)),
        _ => run_evdev(shared).or_else(|_| run_portal(shared)),
    }
}

// ---------------------------------------------------------------- X11 (XInput2)

/// Lets the live test drive the backend with XTEST, normally ignored.
#[cfg(test)]
static ACCEPT_SYNTHETIC_KEYS: AtomicBool = AtomicBool::new(false);

fn accept_synthetic_keys() -> bool {
    #[cfg(test)]
    return ACCEPT_SYNTHETIC_KEYS.load(Ordering::Relaxed);
    #[cfg(not(test))]
    false
}

fn run_x11(shared: &Arc<SharedState>) -> BackendResult {
    use x11rb::{
        connection::{Connection, RequestConnection},
        protocol::{
            Event,
            xinput::{self, ConnectionExt as _, KeyEventFlags, XIEventMask},
            xproto::ConnectionExt as _,
        },
    };

    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    if conn
        .extension_information(xinput::X11_EXTENSION_NAME)?
        .is_none()
    {
        return Err("XInput extension missing".into());
    }
    // Announcing 2.2 also delivers raw events while another client holds a grab.
    let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
    if version.major_version < 2 {
        return Err("XInput 2 unsupported".into());
    }
    // Sambler's own insertion types through XTEST; like injected keys on
    // Windows, those must not disturb the tracked state.
    let synthetic: Vec<xinput::DeviceId> = if accept_synthetic_keys() {
        Vec::new()
    } else {
        conn.xinput_xi_query_device(xinput::Device::ALL)?
            .reply()?
            .infos
            .iter()
            .filter(|info| String::from_utf8_lossy(&info.name).contains("XTEST"))
            .map(|info| info.deviceid)
            .collect()
    };
    conn.xinput_xi_select_events(
        root,
        &[xinput::EventMask {
            deviceid: xinput::Device::ALL_MASTER.into(),
            mask: vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE],
        }],
    )?
    .check()?;

    let mut layout = x11_layout(&conn)?;
    let mut machine = LinuxHookMachine::default();
    let mut bind_gen = shared.bind_gen.load(Ordering::Acquire);
    shared.active.store(true, Ordering::Release);

    loop {
        conn.flush()?;
        // Waiting for a reply can queue events: empty the queue before blocking.
        while let Some(event) = conn.poll_for_event()? {
            let (raw, action) = match event {
                Event::XinputRawKeyPress(raw) => {
                    let repeat = u32::from(raw.flags) & u32::from(KeyEventFlags::KEY_REPEAT) != 0;
                    let action = if repeat {
                        KeyAction::Repeat
                    } else {
                        KeyAction::Press
                    };
                    (raw, action)
                }
                Event::XinputRawKeyRelease(raw) => (raw, KeyAction::Release),
                Event::MappingNotify(_) => {
                    layout = x11_layout(&conn)?;
                    continue;
                }
                _ => continue,
            };
            let Ok(keycode) = u8::try_from(raw.detail) else {
                continue;
            };
            if synthetic.contains(&raw.sourceid) {
                continue;
            }
            let key = layout.key_at_keycode(keycode);
            shared.feed(&mut machine, key, action, layout.altgr, &|| {
                let state = conn.query_keymap().ok()?.reply().ok()?;
                let mut down = KeySet::default();
                for code in 8..=255u8 {
                    if state.keys[usize::from(code / 8)] & (1 << (code % 8)) != 0 {
                        down.insert(layout.key_at_keycode(code));
                    }
                }
                Some(down)
            });
            if undoes_caps_lock(shared, key, action) {
                tap_key(&conn, keycode)?;
            }
        }

        let mut fds = [
            pollfd(shared.wake.fd.as_raw_fd()),
            pollfd(conn.stream().as_raw_fd()),
        ];
        poll(&mut fds, None)?;
        if shared.stopped() {
            return Ok(());
        }
        if fds[0].revents != 0 {
            shared.wake.drain();
            let current = shared.bind_gen.load(Ordering::Acquire);
            if std::mem::replace(&mut bind_gen, current) != current && binds_caps_lock(shared) {
                release_caps_lock(&conn, root, &layout)?;
            }
        }
    }
}

fn binds_caps_lock(shared: &SharedState) -> bool {
    shared.spec() == Some(ShortcutSpec::SingleKey { key: KEY_CAPSLOCK })
}

/// The shortcut is not swallowed: each press of a bound Caps Lock also toggles
/// the lock, to be undone when the key is let go.
fn undoes_caps_lock(shared: &SharedState, key: u16, action: KeyAction) -> bool {
    action == KeyAction::Release
        && key == KEY_CAPSLOCK
        && binds_caps_lock(shared)
        && !shared.capture_paused.load(Ordering::Acquire)
}

/// Capturing Caps Lock in the settings leaves it on: never trap the user in
/// capitals once the key means dictation.
fn release_caps_lock(
    conn: &impl x11rb::connection::Connection,
    root: u32,
    layout: &KeyLayout,
) -> BackendResult {
    use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};
    let mask = conn.query_pointer(root)?.reply()?.mask;
    if u16::from(mask) & u16::from(KeyButMask::LOCK) != 0
        && let Some(keycode) = (8..=255u8).find(|&k| layout.key_at_keycode(k) == KEY_CAPSLOCK)
    {
        tap_key(conn, keycode)?;
    }
    Ok(())
}

/// Best effort: without the XTEST extension the request is simply not sent.
fn tap_key(conn: &impl x11rb::connection::Connection, keycode: u8) -> BackendResult {
    use x11rb::protocol::{
        xproto::{KEY_PRESS_EVENT, KEY_RELEASE_EVENT},
        xtest::ConnectionExt as _,
    };
    for kind in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
        if let Ok(cookie) = conn.xtest_fake_input(kind, keycode, 0, x11rb::NONE, 0, 0, 0) {
            cookie.ignore_error();
        }
    }
    conn.flush()?;
    Ok(())
}

fn x11_layout(conn: &impl x11rb::connection::Connection) -> Result<KeyLayout, Box<dyn Error>> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    let (first, last) = (conn.setup().min_keycode, conn.setup().max_keycode);
    let map = conn
        .get_keyboard_mapping(first, last.saturating_sub(first).saturating_add(1))?
        .reply()?;
    Ok(KeyLayout::from_keysyms(
        first,
        usize::from(map.keysyms_per_keycode),
        &map.keysyms,
    ))
}

/// Keycode that types `keysym` unshifted in an XKB group (0 is the first
/// layout), or else in the first group: `Ctrl+V` works from a Cyrillic layout
/// because toolkits look the key up in the other groups too.
///
/// Only the first two groups are visible through the core protocol.
pub(super) fn keycode_for_keysym(
    first_keycode: u8,
    per_keycode: usize,
    keysyms: &[u32],
    keysym: u32,
    group: u8,
) -> Option<u8> {
    if per_keycode == 0 {
        return None;
    }
    let find = |column: usize| {
        (first_keycode..=255)
            .zip(keysyms.chunks_exact(per_keycode))
            .find(|(_, symbols)| symbols.get(column) == Some(&keysym))
            .map(|(keycode, _)| keycode)
    };
    (group == 1).then(|| find(2)).flatten().or_else(|| find(0))
}

/// Active XKB group and Lock modifier, from the core pointer state.
pub(super) fn x11_group_and_lock(
    conn: &impl x11rb::connection::Connection,
    root: u32,
) -> Option<(u8, bool)> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    let mask = conn.query_pointer(root).ok()?.reply().ok()?.mask;
    Some(group_and_lock(u16::from(mask)))
}

/// XKB reports the group in bits 13 and 14 of the core state.
fn group_and_lock(mask: u16) -> (u8, bool) {
    use x11rb::protocol::xproto::KeyButMask;
    (
        (mask >> 13 & 0b11) as u8,
        mask & u16::from(KeyButMask::LOCK) != 0,
    )
}

/// Longest wait for the layout; a compositor may have to start XWayland first.
const V_KEY_TIMEOUT: Duration = Duration::from_millis(300);

/// Input event code of the key that types "v" in the active layout: the V key
/// on QWERTY and AZERTY, another one on Bépo or Dvorak. Compositors interpret
/// virtual keyboards with the user's layout, so `Ctrl+V` must follow it.
///
/// `None` when the layout is unknown (no XWayland) or has no "v".
pub(crate) fn evdev_keycode_for_char_v() -> Option<u16> {
    /// Last answer, 0 when unknown: covers an X server slower than the wait.
    static LAST: AtomicU16 = AtomicU16::new(0);

    fn query() -> Result<Option<u16>, Box<dyn Error>> {
        use x11rb::{connection::Connection as _, protocol::xproto::ConnectionExt as _};
        let (conn, screen) = x11rb::connect(None)?;
        let setup = conn.setup();
        let root = setup.roots.get(screen).ok_or("no screen")?.root;
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let map = conn
            .get_keyboard_mapping(first, last.saturating_sub(first).saturating_add(1))?
            .reply()?;
        let group = x11_group_and_lock(&conn, root).map_or(0, |(group, _)| group);
        let per_keycode = usize::from(map.keysyms_per_keycode);
        Ok(
            keycode_for_keysym(first, per_keycode, &map.keysyms, u32::from(b'v'), group)
                .and_then(|keycode| u16::from(keycode).checked_sub(8)),
        )
    }

    if !session::has_x11_display() {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("sambler-kbd-layout".into())
        .spawn(move || {
            if let Ok(code) = query() {
                LAST.store(code.unwrap_or(0), Ordering::Release);
            }
            let _ = tx.send(());
        })
        .ok()?;
    let _ = rx.recv_timeout(V_KEY_TIMEOUT);
    Some(LAST.load(Ordering::Acquire)).filter(|&code| code != 0)
}

// ---------------------------------------------------------------- evdev

/// Time compositors need to discover a new virtual keyboard.
const CAPS_KEY_DISCOVERY: Duration = Duration::from_millis(250);

/// Virtual Caps Lock key, which undoes the lock that dictating with Caps Lock
/// toggles. Its name makes [`Keyboard::is_typing_tool`] ignore it.
struct CapsLockKey {
    device: evdev::uinput::VirtualDevice,
    ready: Instant,
}

impl CapsLockKey {
    /// `None` without write access to `/dev/uinput`.
    fn create() -> Option<Self> {
        let keys = evdev::AttributeSet::from_iter([evdev::KeyCode::KEY_CAPSLOCK]);
        let device = evdev::uinput::VirtualDevice::builder()
            .ok()?
            .name("Sambler Caps Lock")
            .with_keys(&keys)
            .ok()?
            .build()
            .ok()?;
        Some(Self {
            device,
            ready: Instant::now() + CAPS_KEY_DISCOVERY,
        })
    }

    /// Returns `false` when the device no longer works.
    fn tap(&mut self) -> bool {
        thread::sleep(self.ready.saturating_duration_since(Instant::now()));
        // Always send the release, or the key would stay down for everyone.
        let sent = [1, 0].map(|value| {
            let event = *evdev::KeyEvent::new(evdev::KeyCode::KEY_CAPSLOCK, value);
            self.device.emit(&[event]).is_ok()
        });
        sent == [true, true]
    }
}

/// Undo one toggle, creating the virtual key on first use.
fn tap_caps_lock(key: &mut Option<CapsLockKey>) {
    if key.is_none() {
        *key = CapsLockKey::create();
    }
    if key.as_mut().is_some_and(|key| !key.tap()) {
        *key = None;
    }
}

fn caps_lock_is_on(keyboards: &[Keyboard]) -> bool {
    keyboards
        .iter()
        .filter_map(|keyboard| keyboard.device.get_led_state().ok())
        .any(|leds| leds.contains(evdev::LedCode::LED_CAPSL))
}

/// Keys that make an input device worth watching: a keyboard, or a pedal or
/// macro pad that only sends dedicated Push-to-Talk keys.
const WATCHED_KEYS: [u16; 10] = [
    KEY_ENTER,
    KEY_SPACE,
    KEY_LEFTCTRL,
    KEY_RIGHTCTRL,
    KEY_RIGHTALT,
    KEY_RIGHTSHIFT,
    KEY_CAPSLOCK,
    KEY_F13,
    KEY_F13 + 1,
    KEY_F24,
];

/// Rescan period when inotify is unavailable.
const RESCAN_PERIOD: Duration = Duration::from_secs(3);

struct Keyboard {
    path: PathBuf,
    device: evdev::Device,
}

impl Keyboard {
    fn open(path: PathBuf) -> io::Result<Self> {
        // Read-only: Sambler never drives LEDs nor grabs the keyboard.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        let device = evdev::Device::try_from(file)?;
        Ok(Self { path, device })
    }

    /// Virtual keyboards that type dictated text. Remappers (keyd, kanata…)
    /// are kept: they are the only source of the user's real keys.
    fn is_typing_tool(&self) -> bool {
        let name = self.device.name().unwrap_or_default().to_ascii_lowercase();
        name.contains("sambler") || name.contains("ydotool")
    }

    fn read(&mut self, keys: &mut Vec<(u16, KeyAction)>) -> io::Result<()> {
        // The crate resynchronizes by itself after a kernel buffer overrun.
        for event in self.device.fetch_events()? {
            if event.event_type() == evdev::EventType::KEY {
                let action = match event.value() {
                    0 => KeyAction::Release,
                    1 => KeyAction::Press,
                    _ => KeyAction::Repeat,
                };
                keys.push((event.code(), action));
            }
        }
        Ok(())
    }
}

fn open_new_keyboards(keyboards: &mut Vec<Keyboard>) {
    for device in session::input_event_devices() {
        if device.has_any_key(&WATCHED_KEYS)
            && !keyboards.iter().any(|k| k.path == device.path)
            && let Ok(keyboard) = Keyboard::open(device.path)
            && !keyboard.is_typing_tool()
        {
            keyboards.push(keyboard);
        }
    }
}

/// Keys currently down on any keyboard, read from the kernel.
fn evdev_snapshot(keyboards: &[Keyboard], layout: &KeyLayout) -> KeySet {
    let mut down = KeySet::default();
    for state in keyboards
        .iter()
        .filter_map(|k| k.device.get_key_state().ok())
    {
        for key in state.iter() {
            down.insert(layout.key_at_evdev(key.code()));
        }
    }
    down
}

/// inotify watch on `/dev/input`, for hotplug and late permission changes.
fn watch_input_dir() -> Option<OwnedFd> {
    let dir = std::ffi::CString::new(std::path::Path::new("/dev/input").as_os_str().as_bytes());
    let dir = dir.ok()?;
    // SAFETY: plain syscall; a non-negative result is a new descriptor we own.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: see above.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mask = libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_MOVED_TO;
    // SAFETY: `dir` is NUL-terminated and outlives the call.
    let watch = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), dir.as_ptr(), mask) };
    (watch >= 0).then_some(fd)
}

fn run_evdev(shared: &Arc<SharedState>) -> BackendResult {
    // Watch before scanning so that no device slips in between.
    let watcher = watch_input_dir();
    let mut keyboards = Vec::new();
    open_new_keyboards(&mut keyboards);
    if keyboards.is_empty() {
        return Err("no readable keyboard".into());
    }
    let mut machine = LinuxHookMachine::default();
    let mut keys = Vec::new();
    let mut bind_gen = shared.bind_gen.load(Ordering::Acquire);
    refresh_evdev_layout(shared);
    // Created before it is needed, for the compositor to have found it by then.
    let mut caps_key = binds_caps_lock(shared).then(CapsLockKey::create).flatten();

    loop {
        shared
            .active
            .store(!keyboards.is_empty(), Ordering::Release);
        let mut fds = vec![
            pollfd(shared.wake.fd.as_raw_fd()),
            pollfd(watcher.as_ref().map_or(-1, AsRawFd::as_raw_fd)),
        ];
        fds.extend(keyboards.iter().map(|k| pollfd(k.device.as_raw_fd())));
        poll(&mut fds, watcher.is_none().then_some(RESCAN_PERIOD))?;
        if shared.stopped() {
            return Ok(());
        }
        if fds[0].revents != 0 {
            shared.wake.drain();
            let current = shared.bind_gen.load(Ordering::Acquire);
            if std::mem::replace(&mut bind_gen, current) != current {
                refresh_evdev_layout(shared);
                // Capturing Caps Lock in the settings left it on (see
                // `release_caps_lock`).
                if !binds_caps_lock(shared) {
                    caps_key = None;
                } else if caps_lock_is_on(&keyboards) {
                    tap_caps_lock(&mut caps_key);
                } else if caps_key.is_none() {
                    caps_key = CapsLockKey::create();
                }
            }
        }

        let watched = keyboards.len();
        let mut ready = fds[2..].iter().map(|fd| fd.revents != 0);
        keyboards.retain_mut(|keyboard| {
            if !ready.next().unwrap_or(false) {
                return true;
            }
            match keyboard.read(&mut keys) {
                Ok(()) => true,
                // Anything else (ENODEV) means the keyboard was unplugged.
                Err(error) => matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ),
            }
        });

        let layout = lock(&shared.layout).clone();
        for (code, action) in keys.drain(..) {
            let key = layout.key_at_evdev(code);
            shared.feed(&mut machine, key, action, layout.altgr, &|| {
                Some(evdev_snapshot(&keyboards, &layout))
            });
            if undoes_caps_lock(shared, key, action) {
                tap_caps_lock(&mut caps_key);
            }
        }
        // Keys held on an unplugged keyboard will never report their release.
        if keyboards.len() < watched
            && let Some(event) = machine.reconcile(&evdev_snapshot(&keyboards, &layout))
        {
            shared.emit(event);
        }

        if watcher.is_none() || fds[1].revents != 0 {
            if let Some(watcher) = &watcher {
                drain_fd(watcher.as_raw_fd());
            }
            open_new_keyboards(&mut keyboards);
        }
    }
}

/// Learn the layout from XWayland, when there is one and the shortcut needs it.
/// Runs aside: compositors may start XWayland on this very connection.
fn refresh_evdev_layout(shared: &Arc<SharedState>) {
    if !session::has_x11_display() || !shared.spec().is_some_and(ShortcutSpec::depends_on_layout) {
        return;
    }
    let shared = shared.clone();
    let _ = thread::Builder::new()
        .name("sambler-kbd-layout".into())
        .spawn(move || {
            if let Ok((conn, _)) = x11rb::connect(None)
                && let Ok(layout) = x11_layout(&conn)
            {
                *lock(&shared.layout) = Arc::new(layout);
            }
        });
}

// ---------------------------------------------------------------- desktop portal

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const PORTAL_REQUEST: &str = "org.freedesktop.portal.Request";
const PORTAL_SESSION: &str = "org.freedesktop.portal.Session";
const PORTAL_REGISTRY: &str = "org.freedesktop.host.portal.Registry";
const SHORTCUT_ID: &str = "dictate";
/// Desktop file names Sambler may be installed under, for portals that refuse
/// callers without an application id.
const APP_IDS: [&str; 3] = ["org.sambler.app", "Sambler", "sambler"];
/// Bound on portal calls that never involve the user.
const PORTAL_CALL_TIMEOUT: Duration = Duration::from_secs(10);

type Options<'a> = HashMap<&'a str, zbus::zvariant::Value<'a>>;
type Results = HashMap<String, zbus::zvariant::OwnedValue>;

fn run_portal(shared: &Arc<SharedState>) -> BackendResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let pressed = Cell::new(false);
    let result = runtime.block_on(async {
        tokio::select! {
            result = portal_loop(shared, &pressed) => result,
            () = shared.interrupted(None) => Ok(()),
        }
    });
    if pressed.get() {
        shared.emit(HookEvent::Released);
    }
    result
}

async fn portal_loop(shared: &SharedState, pressed: &Cell<bool>) -> BackendResult {
    let mut portal = tokio::time::timeout(PORTAL_CALL_TIMEOUT, PortalClient::connect()).await??;
    loop {
        let bound = shared.bind_gen.load(Ordering::Acquire);
        let session = tokio::select! {
            result = serve_binding(&mut portal, shared, pressed) => return result,
            () = shared.interrupted(Some(bound)) => portal.session.take(),
        };
        // A stop also interrupts the binding: looping then would never yield.
        if shared.stopped() {
            return Ok(());
        }
        // Rebound: a session accepts only one binding, so start a new one.
        shared.active.store(false, Ordering::Release);
        if pressed.replace(false) {
            shared.emit(HookEvent::Released);
        }
        if let Some(session) = session {
            let close = portal.call(&session, PORTAL_SESSION, "Close", &());
            let _ = tokio::time::timeout(PORTAL_CALL_TIMEOUT, close).await;
        }
    }
}

/// Bind the current shortcut and forward its signals until an error.
async fn serve_binding(
    portal: &mut PortalClient,
    shared: &SharedState,
    pressed: &Cell<bool>,
) -> BackendResult {
    let Some(spec) = shared.spec() else {
        return std::future::pending().await;
    };
    let session = tokio::time::timeout(PORTAL_CALL_TIMEOUT, portal.create_session()).await??;
    // May show a confirmation dialog: no timeout.
    if !portal.bind(&session, &spec.portal_trigger()).await? {
        // Refused by the user: never ask again until the shortcut changes.
        return std::future::pending().await;
    }
    shared.active.store(true, Ordering::Release);

    let mut reset_gen = shared.reset_gen.load(Ordering::Acquire);
    loop {
        let message = portal.next_signal().await?;
        let header = message.header();
        let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
            continue;
        };
        match (interface.as_str(), member.as_str()) {
            (PORTAL_SESSION, "Closed")
                if header
                    .path()
                    .is_some_and(|p| p.as_str() == session.as_str()) =>
            {
                return Err("portal session closed".into());
            }
            (PORTAL_SHORTCUTS, edge @ ("Activated" | "Deactivated")) => {
                let body = message.body();
                let (from, id, _, _): (zbus::zvariant::ObjectPath<'_>, &str, u64, Results) =
                    body.deserialize()?;
                if from.as_str() != session.as_str() || id != SHORTCUT_ID {
                    continue;
                }
                // After a lock the controller ended the take by itself, and
                // the compositor may never have sent the deactivation.
                let current = shared.reset_gen.load(Ordering::Acquire);
                if std::mem::replace(&mut reset_gen, current) != current {
                    pressed.set(false);
                }
                let down = edge == "Activated";
                if down && shared.capture_paused.load(Ordering::Acquire) {
                    continue;
                }
                if pressed.replace(down) != down {
                    shared.emit(if down {
                        HookEvent::Pressed
                    } else {
                        HookEvent::Released
                    });
                }
            }
            _ => {}
        }
    }
}

struct PortalClient {
    bus: zbus::Connection,
    signals: zbus::MessageStream,
    /// This connection's name, as it appears in portal object paths.
    sender: String,
    tokens: u32,
    /// Session to close before binding again.
    session: Option<String>,
}

impl PortalClient {
    async fn connect() -> zbus::Result<Self> {
        let bus = zbus::Connection::session().await?;
        // Every signal goes through one stream, opened before the first call so
        // that no early `Response` can be missed.
        let signals = zbus::MessageStream::from(&bus);
        let dbus = zbus::fdo::DBusProxy::new(&bus).await?;
        dbus.add_match_rule(
            zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(PORTAL)?
                .path_namespace(PORTAL_PATH)?
                .build(),
        )
        .await?;
        dbus.add_match_rule(
            zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.DBus")?
                .member("NameOwnerChanged")?
                .add_arg(PORTAL)?
                .build(),
        )
        .await?;
        let sender = bus
            .unique_name()
            .map(|name| name.trim_start_matches(':').replace('.', "_"))
            .unwrap_or_default();
        let client = Self {
            bus,
            signals,
            sender,
            tokens: 0,
            session: None,
        };
        // Must precede any other portal call; absent from older portals.
        for app_id in APP_IDS {
            let args = (app_id, Options::new());
            if client
                .call(PORTAL_PATH, PORTAL_REGISTRY, "Register", &args)
                .await
                .is_ok()
            {
                break;
            }
        }
        Ok(client)
    }

    async fn call<B>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &B,
    ) -> zbus::Result<zbus::Message>
    where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.bus
            .call_method(Some(PORTAL), path, Some(interface), method, body)
            .await
    }

    async fn next_signal(&mut self) -> Result<zbus::Message, Box<dyn Error>> {
        use zbus::export::ordered_stream::OrderedStreamExt;
        loop {
            let message = self.signals.next().await.ok_or("session bus closed")??;
            if message.message_type() != zbus::message::Type::Signal {
                continue;
            }
            let lost_portal = message
                .header()
                .member()
                .is_some_and(|m| m == "NameOwnerChanged")
                && message
                    .body()
                    .deserialize::<(&str, &str, &str)>()
                    .is_ok_and(|(name, old_owner, _)| name == PORTAL && !old_owner.is_empty());
            if lost_portal {
                return Err("desktop portal restarted".into());
            }
            return Ok(message);
        }
    }

    fn next_token(&mut self) -> String {
        self.tokens += 1;
        format!("sambler_{}_{}", std::process::id(), self.tokens)
    }

    /// Wait for the outcome of the request created with `token`.
    async fn response(&mut self, token: &str) -> Result<(u32, Results), Box<dyn Error>> {
        let request = format!("{PORTAL_PATH}/request/{}/{token}", self.sender);
        loop {
            let message = self.next_signal().await?;
            let header = message.header();
            if header.interface().is_some_and(|i| i == PORTAL_REQUEST)
                && header.member().is_some_and(|m| m == "Response")
                && header.path().is_some_and(|p| p.as_str() == request)
            {
                return Ok(message.body().deserialize()?);
            }
        }
    }

    async fn create_session(&mut self) -> Result<String, Box<dyn Error>> {
        let token = self.next_token();
        let session_token = self.next_token();
        let options = Options::from([
            ("handle_token", token.as_str().into()),
            ("session_handle_token", session_token.as_str().into()),
        ]);
        self.call(PORTAL_PATH, PORTAL_SHORTCUTS, "CreateSession", &(options,))
            .await?;
        let (code, results) = self.response(&token).await?;
        // Documented as a string, although it is an object path.
        let session = results.get("session_handle").and_then(|v| match &**v {
            zbus::zvariant::Value::Str(path) => Some(path.to_string()),
            zbus::zvariant::Value::ObjectPath(path) => Some(path.to_string()),
            _ => None,
        });
        match session {
            Some(session) if code == 0 => {
                self.session = Some(session.clone());
                Ok(session)
            }
            _ => Err("portal session refused".into()),
        }
    }

    /// Returns `false` when the user or the desktop refuses the shortcut.
    async fn bind(&mut self, session: &str, trigger: &str) -> Result<bool, Box<dyn Error>> {
        let token = self.next_token();
        let description = t(
            crate::i18n::system_locale(),
            "Dicter avec Sambler",
            "Dictate with Sambler",
        );
        let shortcut = Options::from([
            ("description", description.into()),
            ("preferred_trigger", trigger.into()),
        ]);
        let args = (
            zbus::zvariant::ObjectPath::try_from(session)?,
            vec![(SHORTCUT_ID, shortcut)],
            "",
            Options::from([("handle_token", token.as_str().into())]),
        );
        self.call(PORTAL_PATH, PORTAL_SHORTCUTS, "BindShortcuts", &args)
            .await?;
        Ok(self.response(&token).await?.0 == 0)
    }
}

// ---------------------------------------------------------------- public hook

/// Global dictation shortcut and Escape cancellation for the whole session.
pub struct LinuxKeyboardHook {
    shared: Arc<SharedState>,
    backend: Option<JoinHandle<()>>,
    dispatcher: Option<JoinHandle<()>>,
}

impl LinuxKeyboardHook {
    /// Start watching for `accelerator`. Fails only for an invalid shortcut or
    /// when threads cannot start: backends connect (and reconnect) on their
    /// own, see [`Self::is_active`].
    pub fn start(
        accelerator: &str,
        on_shortcut: impl Fn(KeyEdge) + Send + Sync + 'static,
        on_cancel: impl Fn() + Send + Sync + 'static,
        on_abort: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let spec = parse_shortcut_for(accelerator, crate::i18n::system_locale())?;
        Self::start_inner(Some(spec), on_shortcut, on_cancel, on_abort)
    }

    /// Start without a dictation shortcut; Escape cancellation works at once.
    pub fn start_unbound(
        on_shortcut: impl Fn(KeyEdge) + Send + Sync + 'static,
        on_cancel: impl Fn() + Send + Sync + 'static,
        on_abort: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::start_inner(None, on_shortcut, on_cancel, on_abort)
    }

    fn start_inner(
        spec: Option<ShortcutSpec>,
        on_shortcut: impl Fn(KeyEdge) + Send + Sync + 'static,
        on_cancel: impl Fn() + Send + Sync + 'static,
        on_abort: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let (events, received) = mpsc::channel();
        let shared = Arc::new(SharedState {
            spec: Mutex::new(spec),
            bind_gen: AtomicU32::new(0),
            reset_gen: AtomicU32::new(0),
            escape_armed: AtomicBool::new(false),
            capture_paused: AtomicBool::new(false),
            active: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            origin: Instant::now(),
            wake: Wake::new().map_err(|e| e.to_string())?,
            events,
            layout: Mutex::new(Arc::new(KeyLayout::physical())),
        });
        // Built first so that `Drop` cleans up if a thread fails to start.
        let mut hook = Self {
            shared: shared.clone(),
            backend: None,
            dispatcher: None,
        };
        hook.dispatcher = Some(
            thread::Builder::new()
                .name("sambler-kbd-dispatch".into())
                .spawn(move || {
                    while let Ok(Some(event)) = received.recv() {
                        let _ = catch_unwind(AssertUnwindSafe(|| match event {
                            HookEvent::Pressed => on_shortcut(KeyEdge::Pressed),
                            HookEvent::Released => on_shortcut(KeyEdge::Released),
                            HookEvent::Cancel => on_cancel(),
                            HookEvent::Aborted => on_abort(),
                        }));
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        hook.backend = Some(
            thread::Builder::new()
                .name("sambler-kbd-hook".into())
                .spawn(move || supervise(&shared))
                .map_err(|e| e.to_string())?,
        );
        Ok(hook)
    }

    /// `true` while a backend can detect the shortcut. Becomes `true` shortly
    /// after the start, and may change with permissions or the desktop portal.
    #[allow(dead_code)]
    pub fn is_active(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| !b.is_finished())
            && self.shared.active.load(Ordering::Acquire)
    }

    /// Change the dictation shortcut without restarting threads.
    pub fn rebind_for(&self, accelerator: &str, locale: Locale) -> Result<(), String> {
        self.shared
            .set_spec(Some(parse_shortcut_for(accelerator, locale)?));
        Ok(())
    }

    /// Disable the dictation shortcut while keeping Escape active.
    #[allow(dead_code)]
    pub fn unbind(&self) {
        self.shared.set_spec(None);
    }

    /// Arm or disarm Escape cancellation, in O(1).
    pub fn set_escape_active(&self, active: bool) {
        self.shared.escape_armed.store(active, Ordering::Release);
    }

    /// Ignore the shortcut while the user is capturing a new one.
    pub fn set_capture_paused(&self, paused: bool) {
        self.shared.capture_paused.store(paused, Ordering::Release);
    }

    /// Forget held keys (call on `SessionLocked` / `Suspending`).
    pub fn reset_keys(&self) {
        self.shared.reset_gen.fetch_add(1, Ordering::AcqRel);
    }
}

impl Drop for LinuxKeyboardHook {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.wake.signal();
        // The dispatcher outlives the backend so that a last release gets out.
        if let Some(backend) = self.backend.take() {
            join_unless_current(backend);
        }
        let _ = self.shared.events.send(None);
        if let Some(dispatcher) = self.dispatcher.take() {
            join_unless_current(dispatcher);
        }
    }
}

/// A callback may own the last reference to the hook: never join ourselves.
fn join_unless_current(handle: JoinHandle<()>) {
    if handle.thread().id() != thread::current().id() {
        let _ = handle.join();
    }
}

#[cfg(test)]
mod tests {
    use super::KeyAction::{Press, Release, Repeat};
    use super::*;

    const KEY_C: u16 = LETTERS[2];
    const KEY_D: u16 = LETTERS[3];
    const KEY_LEFT: u16 = 105;
    const F2: u16 = KEY_F1 + 1;

    fn spec(text: &str) -> ShortcutSpec {
        parse_shortcut_for(text, Locale::En).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    /// A machine with its settings and a manual clock.
    struct Rig {
        machine: LinuxHookMachine,
        ctx: HookCtx<'static>,
    }

    impl Rig {
        fn new(shortcut: &str) -> Self {
            Self {
                machine: LinuxHookMachine::default(),
                ctx: HookCtx {
                    spec: Some(spec(shortcut)),
                    reset_gen: 0,
                    escape_armed: false,
                    capture_paused: false,
                    altgr: false,
                    now_ms: 10_000,
                    snapshot: None,
                },
            }
        }

        fn send(&mut self, key: u16, action: KeyAction) -> Vec<HookEvent> {
            self.ctx.now_ms += 10;
            let events = self.machine.process(key, action, &self.ctx);
            events.into_iter().flatten().collect()
        }

        fn run(&mut self, keys: &[(u16, KeyAction)]) -> Vec<HookEvent> {
            keys.iter().flat_map(|&(k, a)| self.send(k, a)).collect()
        }

        fn wait(&mut self, ms: u64) {
            self.ctx.now_ms += ms;
        }
    }

    use HookEvent::{Aborted, Cancel, Pressed, Released};

    // ------------------------------------------------------------- parsing

    #[test]
    fn chord_accepts_every_spelling_and_order() {
        let chord = ShortcutSpec::ModifierChord {
            mods: MOD_CTRL | MOD_SUPER,
        };
        for text in [
            "Ctrl+Super",
            "Super+Ctrl",
            "Ctrl+Win",
            "Win+Ctrl",
            "control + meta",
            "Windows+Control",
        ] {
            assert_eq!(spec(text), chord, "{text}");
        }
    }

    #[test]
    fn combos_and_single_keys_are_parsed() {
        let combo = |mods, trigger| ShortcutSpec::Combo { mods, trigger };
        assert_eq!(spec("Alt+Space"), combo(MOD_ALT, KEY_SPACE));
        assert_eq!(spec("Ctrl+Shift+F2"), combo(MOD_CTRL | MOD_SHIFT, F2));
        assert_eq!(spec("Ctrl+Shift+KeyD"), combo(MOD_CTRL | MOD_SHIFT, KEY_D));
        assert_eq!(spec("Alt+Shift+Digit0"), combo(MOD_ALT | MOD_SHIFT, 11));
        assert_eq!(spec("Ctrl+Numpad7"), combo(MOD_CTRL, 71));
        assert_eq!(spec("Shift+F11"), combo(MOD_SHIFT, KEY_F11));
        for (text, key) in [
            ("RightCtrl", KEY_RIGHTCTRL),
            ("RightAlt", KEY_RIGHTALT),
            ("RightShift", KEY_RIGHTSHIFT),
            ("CapsLock", KEY_CAPSLOCK),
            ("F13", KEY_F13),
            ("f24", KEY_F24),
        ] {
            assert_eq!(spec(text), ShortcutSpec::SingleKey { key }, "{text}");
        }
    }

    #[test]
    fn unsafe_shortcuts_are_refused() {
        for text in [
            "",
            "+",
            "Ctrl+",
            "Ctrl++D",
            "A",
            "1",
            "Space",
            "F2",
            "F12",
            "F25",
            "F0",
            "Escape",
            "Ctrl",
            "LeftCtrl",
            "Alt",
            "Shift",
            "Super",
            "Super+H",
            "Win+Space",
            "Ctrl+Super+D",
            "Ctrl+Escape",
            "Ctrl+Alt+D",
            "Ctrl+Alt+F2",
            "Shift+F12",
            "Alt+F4",
            "Alt+Shift+F4",
            "Alt+Tab",
            "Shift+Space",
            "Ctrl+A",
            "Ctrl+C",
            "Shift+1",
            "Alt+F",
            "Ctrl+CapsLock",
            "Ctrl+Ctrl+F2",
            "Ctrl+RightAlt",
            "Ctrl+é",
            "Ctrl+Shift+Nope",
        ] {
            assert!(validate_shortcut_for(text, Locale::En).is_err(), "{text}");
        }
    }

    #[test]
    fn errors_are_localized() {
        let error = |locale| validate_shortcut_for("Ctrl+A", locale).unwrap_err();
        assert!(error(Locale::Fr).contains("lettres"));
        assert!(error(Locale::En).contains("letters"));
    }

    #[test]
    fn portal_triggers_follow_the_xdg_format() {
        for (text, trigger) in [
            ("Ctrl+Super", "CTRL+Super_L"),
            ("Alt+Space", "ALT+space"),
            ("Ctrl+Shift+D", "CTRL+SHIFT+d"),
            ("Ctrl+Shift+4", "CTRL+SHIFT+4"),
            ("Ctrl+PageUp", "CTRL+Page_Up"),
            ("Ctrl+Numpad1", "CTRL+KP_1"),
            ("RightCtrl", "Control_R"),
            ("CapsLock", "Caps_Lock"),
            ("F13", "F13"),
        ] {
            assert_eq!(spec(text).portal_trigger(), trigger, "{text}");
        }
    }

    // ------------------------------------------------------------- layouts

    /// One keysym per keycode, for the given evdev codes.
    fn layout(symbols: &[(u16, u32)]) -> KeyLayout {
        let mut keysyms = vec![0; 248];
        for &(code, keysym) in symbols {
            keysyms[usize::from(code)] = keysym;
        }
        KeyLayout::from_keysyms(8, 1, &keysyms)
    }

    #[test]
    fn letters_follow_an_azerty_layout() {
        // KEY_Q prints "a", KEY_SEMICOLON prints "m", KEY_M prints ",",
        // KEY_1 prints "&", Right Alt is AltGr.
        let azerty = layout(&[(16, 0x61), (39, 0x6d), (50, 0x2c), (2, 0x26), (100, 0xfe03)]);
        assert_eq!(azerty.key_at_evdev(16), LETTERS[0]);
        assert_eq!(azerty.key_at_evdev(39), LETTERS[12]);
        assert_eq!(azerty.key_at_evdev(50), KEY_UNKNOWN);
        assert_eq!(azerty.key_at_evdev(2), DIGITS[1]);
        assert_eq!(azerty.key_at_evdev(KEY_RIGHTALT), KEY_RIGHTALT);
        assert!(azerty.altgr);
    }

    #[test]
    fn the_v_key_follows_the_active_layout() {
        const V: u32 = b'v' as u32;
        // Columns: first layout, shifted, second layout, shifted.
        let mut keysyms = vec![0; 60 * 4];
        let mut set = |evdev: usize, symbols: [u32; 4]| {
            keysyms[evdev * 4..][..4].copy_from_slice(&symbols);
        };
        let key = |c: char| u32::from(c);
        set(47, [V, key('V'), key('k'), key('K')]); // us, Dvorak
        set(52, [key('.'), key('>'), V, key('V')]);
        let find = |keysyms: &[u32], group| keycode_for_keysym(8, 4, keysyms, V, group);
        assert_eq!(find(&keysyms, 0), Some(47 + 8));
        assert_eq!(find(&keysyms, 1), Some(52 + 8));

        // us, Russian: the second layout has no "v".
        let mut russian = vec![0; 60 * 4];
        russian[47 * 4..][..4].copy_from_slice(&[V, key('V'), 0x6cd, 0x6ed]);
        assert_eq!(find(&russian, 1), Some(47 + 8));
        assert_eq!(find(&[], 0), None);
        assert_eq!(keycode_for_keysym(8, 0, &russian, V, 0), None);
    }

    #[test]
    fn core_state_carries_the_group_and_caps_lock() {
        assert_eq!(group_and_lock(0), (0, false));
        assert_eq!(group_and_lock(1 << 1), (0, true));
        assert_eq!(group_and_lock(1 << 13 | 1 << 4), (1, false));
        assert_eq!(group_and_lock(3 << 13 | 1 << 1), (3, true));
    }

    #[test]
    fn unknown_symbols_keep_the_physical_position() {
        // Cyrillic letter on KEY_D, XF86 symbol on F13, codes beyond X11.
        let other = layout(&[(KEY_D, 0x6d7), (KEY_F13, 0x1008_ff81)]);
        assert_eq!(other.key_at_evdev(KEY_D), KEY_D);
        assert_eq!(other.key_at_evdev(KEY_F13), KEY_F13);
        assert_eq!(other.key_at_evdev(KEY_KPENTER), KEY_ENTER);
        assert_eq!(other.key_at_evdev(0x2c0), 0x2c0);
        assert!(!other.altgr);
        assert_eq!(KeyLayout::from_keysyms(8, 0, &[]), KeyLayout::physical());
    }

    #[test]
    fn remapped_modifiers_are_honoured() {
        // ctrl:nocaps and altwin:swap_alt_win.
        let remapped = layout(&[(KEY_CAPSLOCK, 0xffe3), (KEY_LEFTALT, 0xffeb)]);
        assert_eq!(remapped.key_at_evdev(KEY_CAPSLOCK), KEY_LEFTCTRL);
        assert_eq!(remapped.key_at_evdev(KEY_LEFTALT), KEY_LEFTMETA);
    }

    // -------------------------------------------------------------- machine

    #[test]
    fn chord_works_in_both_orders_and_on_both_sides() {
        for (first, second) in [
            (KEY_LEFTCTRL, KEY_LEFTMETA),
            (KEY_LEFTMETA, KEY_LEFTCTRL),
            (KEY_RIGHTCTRL, KEY_RIGHTMETA),
        ] {
            let mut rig = Rig::new("Ctrl+Super");
            assert_eq!(rig.send(first, Press), []);
            assert_eq!(rig.send(second, Press), [Pressed]);
            assert_eq!(rig.send(first, Release), [Released]);
            assert_eq!(rig.send(second, Release), []);
        }
    }

    #[test]
    fn chord_can_be_tapped_again_while_one_key_stays_down() {
        let mut rig = Rig::new("Ctrl+Super");
        rig.send(KEY_LEFTCTRL, Press);
        for _ in 0..3 {
            assert_eq!(rig.send(KEY_LEFTMETA, Press), [Pressed]);
            assert_eq!(rig.send(KEY_LEFTMETA, Release), [Released]);
        }
    }

    #[test]
    fn chord_needs_exactly_its_modifiers() {
        for extra in [KEY_LEFTSHIFT, KEY_LEFTALT, KEY_RIGHTALT] {
            let mut rig = Rig::new("Ctrl+Super");
            let keys = [(extra, Press), (KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)];
            assert_eq!(rig.run(&keys), []);
        }
        // A second Ctrl neither starts nor ends anything.
        let mut rig = Rig::new("Ctrl+Super");
        rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]);
        assert_eq!(rig.send(KEY_RIGHTCTRL, Press), []);
        assert_eq!(rig.send(KEY_LEFTCTRL, Release), []);
        assert_eq!(rig.send(KEY_RIGHTCTRL, Release), [Released]);
    }

    #[test]
    fn desktop_shortcuts_abort_the_nascent_chord() {
        for key in [KEY_LEFT, KEY_D, KEY_F4] {
            let mut rig = Rig::new("Ctrl+Super");
            rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]);
            assert_eq!(rig.send(key, Press), [Aborted]);
            let rest = [
                (key, Release),
                (KEY_LEFTMETA, Release),
                (KEY_LEFTCTRL, Release),
            ];
            assert_eq!(rig.run(&rest), []);
        }
    }

    #[test]
    fn other_keys_no_longer_abort_an_established_take() {
        let mut rig = Rig::new("Ctrl+Super");
        rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]);
        rig.wait(CHORD_ABORT_WINDOW_MS + 1);
        assert_eq!(rig.run(&[(KEY_D, Press), (KEY_D, Release)]), []);
        assert_eq!(rig.send(KEY_LEFTMETA, Release), [Released]);
    }

    #[test]
    fn escape_and_modifiers_do_not_abort() {
        let mut rig = Rig::new("Ctrl+Super");
        rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]);
        assert_eq!(rig.run(&[(KEY_ESC, Press), (KEY_LEFTSHIFT, Press)]), []);
        assert_eq!(rig.send(KEY_LEFTCTRL, Release), [Released]);
    }

    #[test]
    fn repeats_never_press_twice() {
        let mut rig = Rig::new("RightCtrl");
        assert_eq!(rig.send(KEY_RIGHTCTRL, Press), [Pressed]);
        assert_eq!(rig.send(KEY_RIGHTCTRL, Repeat), []);
        // Some servers report repeats as plain presses.
        assert_eq!(rig.send(KEY_RIGHTCTRL, Press), []);
        assert_eq!(rig.send(KEY_RIGHTCTRL, Release), [Released]);
        assert_eq!(rig.send(KEY_RIGHTCTRL, Release), []);
    }

    #[test]
    fn single_keys_press_and_release() {
        for name in [
            "RightCtrl",
            "RightAlt",
            "RightShift",
            "CapsLock",
            "F13",
            "F24",
        ] {
            let ShortcutSpec::SingleKey { key } = spec(name) else {
                panic!("{name}");
            };
            let mut rig = Rig::new(name);
            assert_eq!(rig.send(key, Press), [Pressed], "{name}");
            assert_eq!(rig.send(key, Release), [Released], "{name}");
        }
        let mut rig = Rig::new("RightCtrl");
        assert_eq!(
            rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTCTRL, Release)]),
            []
        );
    }

    #[test]
    fn right_modifiers_still_work_as_modifiers() {
        let mut rig = Rig::new("RightCtrl");
        let copy = [(KEY_RIGHTCTRL, Press), (KEY_C, Press), (KEY_C, Release)];
        assert_eq!(rig.run(&copy), [Pressed, Aborted]);
        assert_eq!(rig.send(KEY_RIGHTCTRL, Release), []);
        // Dedicated keys have no other meaning: typing does not abort.
        let mut rig = Rig::new("F13");
        assert_eq!(rig.run(&[(KEY_F13, Press), (KEY_C, Press)]), [Pressed]);
        assert_eq!(rig.send(KEY_F13, Release), [Released]);
    }

    #[test]
    fn combo_ends_with_its_trigger_or_its_modifiers() {
        let mut rig = Rig::new("Ctrl+Shift+F2");
        rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTSHIFT, Press)]);
        assert_eq!(rig.send(F2, Press), [Pressed]);
        assert_eq!(rig.send(F2, Release), [Released]);
        assert_eq!(rig.send(F2, Press), [Pressed]);
        assert_eq!(rig.send(KEY_LEFTSHIFT, Release), [Released]);
        // The trigger is still down: pressing Shift again is not a new tap.
        assert_eq!(rig.run(&[(KEY_LEFTSHIFT, Press), (F2, Release)]), []);
    }

    #[test]
    fn combo_needs_exactly_its_modifiers() {
        for held in [
            &[][..],
            &[KEY_LEFTALT, KEY_LEFTSHIFT],
            &[KEY_LEFTALT, KEY_LEFTMETA],
        ] {
            let mut rig = Rig::new("Alt+Space");
            for &key in held {
                rig.send(key, Press);
            }
            assert_eq!(rig.send(KEY_SPACE, Press), [], "{held:?}");
        }
    }

    #[test]
    fn altgr_is_not_alt() {
        let mut rig = Rig::new("Alt+Space");
        rig.ctx.altgr = true;
        assert_eq!(rig.run(&[(KEY_RIGHTALT, Press), (KEY_SPACE, Press)]), []);
        // On layouts without AltGr, Right Alt is an ordinary Alt.
        let mut rig = Rig::new("Alt+Space");
        let keys = [(KEY_RIGHTALT, Press), (KEY_SPACE, Press)];
        assert_eq!(rig.run(&keys), [Pressed]);
        // AltGr alone remains usable for Push-to-Talk.
        let mut rig = Rig::new("RightAlt");
        rig.ctx.altgr = true;
        let keys = [(KEY_RIGHTALT, Press), (KEY_RIGHTALT, Release)];
        assert_eq!(rig.run(&keys), [Pressed, Released]);
    }

    #[test]
    fn escape_cancels_once_and_only_when_armed() {
        let mut rig = Rig::new("Ctrl+Super");
        assert_eq!(rig.run(&[(KEY_ESC, Press), (KEY_ESC, Release)]), []);
        rig.ctx.escape_armed = true;
        assert_eq!(rig.run(&[(KEY_ESC, Press), (KEY_ESC, Repeat)]), [Cancel]);
        assert_eq!(rig.send(KEY_ESC, Release), []);
        // Also with no shortcut bound.
        rig.ctx.spec = None;
        assert_eq!(rig.send(KEY_ESC, Press), [Cancel]);
    }

    #[test]
    fn capture_never_triggers_the_current_shortcut() {
        let mut rig = Rig::new("Ctrl+Super");
        rig.ctx.escape_armed = true;
        rig.ctx.capture_paused = true;
        let keys = [
            (KEY_LEFTCTRL, Press),
            (KEY_LEFTMETA, Press),
            (KEY_ESC, Press),
        ];
        assert_eq!(rig.run(&keys), []);
        // Resumed with the keys still down: only a new tap counts.
        rig.ctx.capture_paused = false;
        assert_eq!(
            rig.run(&[(KEY_LEFTMETA, Repeat), (KEY_LEFTMETA, Press)]),
            []
        );
        assert_eq!(rig.send(KEY_LEFTMETA, Release), []);
        assert_eq!(rig.send(KEY_LEFTMETA, Press), [Pressed]);
    }

    #[test]
    fn a_take_held_before_the_capture_still_ends() {
        let mut rig = Rig::new("RightCtrl");
        assert_eq!(rig.send(KEY_RIGHTCTRL, Press), [Pressed]);
        rig.ctx.capture_paused = true;
        assert_eq!(rig.send(KEY_RIGHTCTRL, Release), [Released]);
    }

    #[test]
    fn rebinding_keeps_the_pending_release() {
        let mut rig = Rig::new("Ctrl+Super");
        rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]);
        rig.ctx.spec = Some(spec("F13"));
        assert_eq!(rig.send(KEY_LEFTMETA, Release), [Released]);
        assert_eq!(rig.send(KEY_F13, Press), [Pressed]);
        rig.ctx.spec = None;
        assert_eq!(rig.send(KEY_F13, Release), [Released]);
        assert_eq!(rig.send(KEY_F13, Press), []);
    }

    #[test]
    fn reset_forgets_held_keys() {
        let mut rig = Rig::new("Ctrl+Super");
        rig.send(KEY_LEFTCTRL, Press);
        rig.ctx.reset_gen += 1;
        assert_eq!(rig.send(KEY_LEFTMETA, Press), []);
        assert_eq!(rig.send(KEY_LEFTMETA, Release), []);
        assert_eq!(
            rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]),
            [Pressed]
        );
        rig.ctx.reset_gen += 1;
        assert_eq!(
            rig.run(&[(KEY_LEFTCTRL, Release), (KEY_LEFTMETA, Release)]),
            []
        );
    }

    #[test]
    fn a_lost_key_up_is_recovered() {
        // Shift is stuck: without recovery the chord would never match again.
        let mut rig = Rig::new("Ctrl+Super");
        rig.send(KEY_LEFTSHIFT, Press);
        rig.wait(RECONCILE_AFTER_MS + 1);
        rig.ctx.snapshot = Some(&|| {
            let mut down = KeySet::default();
            down.insert(KEY_LEFTCTRL);
            down.insert(KEY_LEFTMETA);
            Some(down)
        });
        assert_eq!(
            rig.run(&[(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)]),
            [Pressed]
        );

        // The release of an old take was lost: it ends on the next key.
        rig.wait(RECONCILE_AFTER_MS + 1);
        rig.ctx.snapshot = Some(&|| Some(KeySet::default()));
        assert_eq!(rig.send(KEY_D, Press), [Released]);
    }

    #[test]
    fn a_quick_chord_is_never_reconciled_away() {
        // The live state is already empty when the queued events are handled.
        let mut rig = Rig::new("Ctrl+Super");
        rig.ctx.snapshot = Some(&|| Some(KeySet::default()));
        let keys = [(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press), (KEY_D, Press)];
        assert_eq!(rig.run(&keys), [Pressed, Aborted]);
    }

    #[test]
    fn unplugging_a_keyboard_ends_the_take() {
        let mut rig = Rig::new("RightCtrl");
        rig.send(KEY_RIGHTCTRL, Press);
        assert_eq!(rig.machine.reconcile(&KeySet::default()), Some(Released));
        assert_eq!(rig.machine.reconcile(&KeySet::default()), None);
    }

    // ----------------------------------------------------------------- hook

    fn recording_hook(shortcut: &str) -> (LinuxKeyboardHook, mpsc::Receiver<HookEvent>) {
        let (tx, rx) = mpsc::channel();
        let (key, cancel, abort) = (tx.clone(), tx.clone(), tx);
        let hook = LinuxKeyboardHook::start(
            shortcut,
            move |edge| {
                let _ = key.send(match edge {
                    KeyEdge::Pressed => Pressed,
                    KeyEdge::Released => Released,
                });
            },
            move || {
                let _ = cancel.send(Cancel);
            },
            move || {
                let _ = abort.send(Aborted);
            },
        );
        (hook.expect("hook starts"), rx)
    }

    #[test]
    fn hook_starts_and_stops_whatever_the_session() {
        let (hook, _events) = recording_hook("Ctrl+Super");
        assert!(hook.rebind_for("Alt+Space", Locale::En).is_ok());
        assert!(hook.rebind_for("Ctrl+A", Locale::En).is_err());
        assert_eq!(hook.shared.spec(), Some(spec("Alt+Space")));
        hook.unbind();
        assert_eq!(hook.shared.spec(), None);
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        drop(hook);
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(LinuxKeyboardHook::start("Ctrl+A", |_| (), || (), || ()).is_err());
    }

    /// Run alone against a disposable server:
    /// `XDG_SESSION_TYPE=x11 xvfb-run cargo test live_x11 -- --ignored`
    #[test]
    #[ignore = "needs an X server with XTEST"]
    fn live_x11_backend_sees_raw_keys() {
        use x11rb::{connection::Connection, protocol::xtest::ConnectionExt as _};
        // Caps Lock left on by a capture is turned off, and only then.
        {
            use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};
            let (conn, screen) = x11rb::connect(None).unwrap();
            let root = conn.setup().roots[screen].root;
            let layout = x11_layout(&conn).unwrap();
            let locked = || {
                let mask = conn.query_pointer(root).unwrap().reply().unwrap().mask;
                u16::from(mask) & u16::from(KeyButMask::LOCK) != 0
            };
            tap_key(&conn, KEY_CAPSLOCK as u8 + 8).unwrap();
            assert!(locked());
            for _ in 0..2 {
                release_caps_lock(&conn, root, &layout).unwrap();
                assert!(!locked());
            }
        }
        ACCEPT_SYNTHETIC_KEYS.store(true, Ordering::Relaxed);
        let (hook, events) = recording_hook("Ctrl+Super");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !hook.is_active() {
            assert!(Instant::now() < deadline, "backend never became active");
            thread::sleep(Duration::from_millis(20));
        }
        let (conn, _) = x11rb::connect(None).unwrap();
        let send = |keys: &[(u16, KeyAction)]| {
            for &(key, action) in keys {
                let kind = if action == Press { 2 } else { 3 };
                conn.xtest_fake_input(kind, key as u8 + 8, 0, x11rb::NONE, 0, 0, 0)
                    .unwrap();
            }
            conn.flush().unwrap();
        };
        let expect = |wanted: &[HookEvent]| {
            for event in wanted {
                assert_eq!(events.recv_timeout(Duration::from_secs(2)), Ok(*event));
            }
            assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
        };
        let chord = [(KEY_LEFTCTRL, Press), (KEY_LEFTMETA, Press)];
        let release = [(KEY_LEFTMETA, Release), (KEY_LEFTCTRL, Release)];
        send(&chord);
        send(&release);
        expect(&[Pressed, Released]);
        send(&chord);
        send(&[(KEY_LEFT, Press), (KEY_LEFT, Release)]);
        send(&release);
        expect(&[Pressed, Aborted]);
        hook.set_escape_active(true);
        send(&[(KEY_ESC, Press), (KEY_ESC, Release)]);
        expect(&[Cancel]);
        hook.rebind_for("RightCtrl", Locale::En).unwrap();
        send(&[(KEY_RIGHTCTRL, Press), (KEY_RIGHTCTRL, Release)]);
        expect(&[Pressed, Released]);
        hook.set_capture_paused(true);
        send(&[(KEY_RIGHTCTRL, Press), (KEY_RIGHTCTRL, Release)]);
        expect(&[]);
        let started = Instant::now();
        drop(hook);
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}
