//! macOS global dictation shortcut and Escape cancellation.
//!
//! Architecture:
//! - One thread (`sambler-kbd-hook`) owns a `CGEventTap` and its run loop. While
//!   the Accessibility permission is missing it sleeps and tries again.
//! - The tap only listens as long as nothing has to be swallowed, see
//!   [`TapPower`]: a listening tap cannot block the keyboard, whatever happens
//!   to the permission.
//! - One dispatcher thread (`sambler-kbd-dispatch`) runs the caller's callbacks
//!   in order: macOS disables a tap whose callback is slow.
//! - [`MacHookMachine`] turns key events into shortcut events. It is pure: no
//!   clock, no I/O.
//!
//! Shortcuts with a real key (`Option+Space`, `F13`) and an armed Escape are
//! swallowed. Modifiers never are: `Ctrl+Cmd+F` or `Right Option+E` still reach
//! the applications, and only abort the nascent take.
//!
//! Privacy rule: key events are matched against the bound shortcut in memory
//! and immediately forgotten. Nothing here logs or records keystrokes.

use super::{session::can_control, target::accessibility_trusted};
use crate::i18n::{Locale, t};
use crate::model::KeyEdge;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{
    CFData, CFMachPort, CFRetained, CFRunLoop, CFRunLoopRunResult, CFRunLoopSource,
    CFRunLoopSourceContext, CFString, CFType, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventMask, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use std::{
    cell::{Cell, RefCell},
    ffi::{c_ulong, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{self, NonNull},
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Marks the events posted by Sambler (`"SAMBLR"`), which the tap ignores.
pub(crate) const SAMBLER_EVENT_USER_DATA: i64 = 0x5341_4D42_4C52;

/// Window after activation during which another key means the user wanted an
/// ordinary shortcut (`Ctrl+Cmd+F`), so the nascent take is aborted.
const CHORD_ABORT_WINDOW_MS: u64 = 1000;
/// Age after which the modifiers of a take are checked against the real
/// keyboard state, in case a key-up was lost.
const RECONCILE_AFTER_MS: u64 = 1500;

/// Pause between two attempts to attach the tap.
const RETRY_PERIOD: Duration = Duration::from_secs(2);
/// Seconds between two checks of a running tap, idle or during a take.
const IDLE_SLICE_S: f64 = 0.5;
const TAKE_SLICE_S: f64 = 0.25;
/// Time between two permission probes. An active tap is probed at every idle
/// slice; a listening one is harmless, so only [`MacKeyboardHook::is_active`]
/// depends on it.
const ACTIVE_PROBE_PERIOD: Duration = Duration::from_millis(400);
const LISTEN_PROBE_PERIOD: Duration = Duration::from_secs(2);
/// Longest wait for the main thread to read the keyboard layout.
const LAYOUT_TIMEOUT: Duration = Duration::from_millis(150);

// ---------------------------------------------------------------- key identity

// Keys are identified by their macOS virtual keycode (`HIToolbox/Events.h`),
// named after the US keyboard.
const KEY_RETURN: u16 = 0x24;
const KEY_TAB: u16 = 0x30;
const KEY_SPACE: u16 = 0x31;
const KEY_ESC: u16 = 0x35;
const KEY_RIGHTCMD: u16 = 0x36;
const KEY_LEFTCMD: u16 = 0x37;
const KEY_LEFTSHIFT: u16 = 0x38;
const KEY_CAPSLOCK: u16 = 0x39;
const KEY_LEFTALT: u16 = 0x3A;
const KEY_LEFTCTRL: u16 = 0x3B;
const KEY_RIGHTSHIFT: u16 = 0x3C;
const KEY_RIGHTALT: u16 = 0x3D;
const KEY_RIGHTCTRL: u16 = 0x3E;
const KEY_F4: u16 = 0x76;
const KEY_ANSI_V: u16 = 0x09;
/// Stand-in for a key that must not be mistaken for the letter at its position.
const KEY_UNKNOWN: u16 = 0xFF;
/// Keycodes below this one may type characters.
const CHARACTER_KEYS: u16 = 0x33;

/// `kVK_ANSI_A` to `kVK_ANSI_Z`.
const LETTERS: [u16; 26] = [
    0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23,
    0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
];
/// `kVK_ANSI_0` to `kVK_ANSI_9`.
const DIGITS: [u16; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
/// `kVK_ANSI_Keypad0` to `kVK_ANSI_Keypad9`.
const KEYPAD: [u16; 10] = [0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C];
/// `kVK_F1` to `kVK_F20`.
const FUNCTION_KEYS: [u16; 20] = [
    0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A,
    0x40, 0x4F, 0x50, 0x5A,
];

/// Other keys usable in a combination: code, accepted spellings.
const NAMED_KEYS: &[(u16, &[&str])] = &[
    (KEY_SPACE, &["SPACE"]),
    (KEY_TAB, &["TAB"]),
    (KEY_RETURN, &["ENTER", "RETURN"]),
    (0x33, &["BACKSPACE"]),
    (0x72, &["INSERT", "INS", "HELP"]),
    (0x75, &["DELETE", "DEL"]),
    (0x73, &["HOME"]),
    (0x77, &["END"]),
    (0x74, &["PAGEUP", "PGUP"]),
    (0x79, &["PAGEDOWN", "PGDN", "PGDOWN"]),
    (0x7E, &["UP", "ARROWUP"]),
    (0x7D, &["DOWN", "ARROWDOWN"]),
    (0x7B, &["LEFT", "ARROWLEFT"]),
    (0x7C, &["RIGHT", "ARROWRIGHT"]),
    (0x45, &["NUMPADADD"]),
    (0x4E, &["NUMPADSUBTRACT"]),
    (0x43, &["NUMPADMULTIPLY"]),
    (0x4B, &["NUMPADDIVIDE"]),
    (0x41, &["NUMPADDECIMAL"]),
    (0x1B, &["MINUS", "-"]),
    (0x18, &["EQUAL", "="]),
    (0x21, &["BRACKETLEFT", "["]),
    (0x1E, &["BRACKETRIGHT", "]"]),
    (0x2A, &["BACKSLASH", "\\"]),
    (0x29, &["SEMICOLON", ";"]),
    (0x27, &["QUOTE", "'"]),
    (0x32, &["BACKQUOTE", "`"]),
    (0x2B, &["COMMA", ","]),
    (0x2F, &["PERIOD", "."]),
    (0x2C, &["SLASH", "/"]),
    (0x0A, &["INTLBACKSLASH", "OEM102"]),
];

fn function_key(n: usize) -> Option<u16> {
    FUNCTION_KEYS.get(n.checked_sub(1)?).copied()
}

const MOD_CTRL: u8 = 1 << 0;
const MOD_SHIFT: u8 = 1 << 1;
const MOD_ALT: u8 = 1 << 2;
const MOD_CMD: u8 = 1 << 3;

/// One modifier on both sides of the keyboard.
struct ModifierPair {
    family: u8,
    /// Set while either key is down (`kCGEventFlagMask*`).
    flag: u64,
    /// Left then right: keycode and device-dependent flag (`NX_DEVICE*`).
    sides: [(u16, u64); 2],
}

const MODIFIERS: [ModifierPair; 4] = [
    ModifierPair {
        family: MOD_CTRL,
        flag: CGEventFlags::MaskControl.0,
        sides: [(KEY_LEFTCTRL, 0x0001), (KEY_RIGHTCTRL, 0x2000)],
    },
    ModifierPair {
        family: MOD_SHIFT,
        flag: CGEventFlags::MaskShift.0,
        sides: [(KEY_LEFTSHIFT, 0x0002), (KEY_RIGHTSHIFT, 0x0004)],
    },
    ModifierPair {
        family: MOD_ALT,
        flag: CGEventFlags::MaskAlternate.0,
        sides: [(KEY_LEFTALT, 0x0020), (KEY_RIGHTALT, 0x0040)],
    },
    ModifierPair {
        family: MOD_CMD,
        flag: CGEventFlags::MaskCommand.0,
        sides: [(KEY_LEFTCMD, 0x0008), (KEY_RIGHTCMD, 0x0010)],
    },
];

/// Held modifiers, two bits (left, right) for each of [`MODIFIERS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sides(u8);

impl Sides {
    /// Bit of one modifier key, 0 for any other key.
    fn bit(key: u16) -> u8 {
        MODIFIERS
            .iter()
            .flat_map(|pair| pair.sides)
            .position(|(code, _)| code == key)
            .map_or(0, |index| 1 << index)
    }

    /// Modifiers held according to the flags of an event. `changed` is the key
    /// of a `FlagsChanged` event.
    ///
    /// Virtual keyboards and remote desktops may only set the generic flag:
    /// the side then comes from the key that changed, or from `self`.
    fn update(self, flags: u64, changed: Option<u16>) -> Self {
        let changed = changed.map_or(0, Self::bit);
        let mut held = 0;
        for (index, pair) in MODIFIERS.iter().enumerate() {
            if flags & pair.flag == 0 {
                continue;
            }
            let (left, right) = (1 << (index * 2), 2 << (index * 2));
            let mut sides = 0;
            for ((_, device_flag), bit) in pair.sides.iter().zip([left, right]) {
                if flags & device_flag != 0 {
                    sides |= bit;
                }
            }
            if sides == 0 {
                let before = self.0 & (left | right);
                let changed = changed & (left | right);
                sides = match before & !changed {
                    // The other key is still down: this one was let go.
                    other if other != 0 && before & changed != 0 => other,
                    _ if before | changed != 0 => before | changed,
                    _ => left,
                };
            }
            held |= sides;
        }
        Self(held)
    }

    fn families(self) -> u8 {
        MODIFIERS
            .iter()
            .enumerate()
            .filter(|(index, _)| self.0 & (3 << (index * 2)) != 0)
            .fold(0, |mods, (_, pair)| mods | pair.family)
    }

    fn holds(self, mods: u8) -> bool {
        self.families() & mods == mods
    }
}

/// Modifier families set in the flags of an event.
fn flag_families(flags: u64) -> u8 {
    MODIFIERS
        .iter()
        .filter(|pair| flags & pair.flag != 0)
        .fold(0, |mods, pair| mods | pair.family)
}

fn caps_lock_on(flags: u64) -> bool {
    flags & CGEventFlags::MaskAlphaShift.0 != 0
}

// ------------------------------------------------------------- shortcut parsing

/// Parsed dictation shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutSpec {
    /// Modifiers and one key (`Option+Space`, `Ctrl+Shift+F2`).
    Combo { mods: u8, trigger: u16 },
    /// One dedicated Push-to-Talk key (`RightOption`, `RightCmd`, `RightCtrl`,
    /// `RightShift`, `CapsLock`, `F13` to `F20`).
    SingleKey { key: u16 },
    /// Two modifiers in either order (`Ctrl+Cmd`).
    ModifierChord { mods: u8 },
}

impl ShortcutSpec {
    /// Letters follow the character printed on the key.
    fn depends_on_layout(self) -> bool {
        matches!(self, Self::Combo { trigger, .. } if LETTERS.contains(&trigger))
    }

    /// Shortcuts made only of modifiers double as the start of ordinary
    /// shortcuts (`Ctrl+Cmd+F`, `Right Option+E`).
    fn is_modifier_only(self) -> bool {
        match self {
            Self::ModifierChord { .. } => true,
            Self::SingleKey { key } => Sides::bit(key) != 0,
            Self::Combo { .. } => false,
        }
    }

    /// Whether its key is hidden from the applications. Modifiers and Caps Lock
    /// never are.
    fn is_swallowed(self) -> bool {
        match self {
            Self::Combo { .. } => true,
            Self::SingleKey { key } => key != KEY_CAPSLOCK && Sides::bit(key) == 0,
            Self::ModifierChord { .. } => false,
        }
    }

    /// Modifier families held while the shortcut is.
    fn families(self) -> u8 {
        match self {
            Self::Combo { mods, .. } | Self::ModifierChord { mods } => mods,
            Self::SingleKey { key } => Sides(Sides::bit(key)).families(),
        }
    }
}

/// Parse and validate a dictation shortcut, with the same policy as Windows and
/// Linux where the keyboards are alike.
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
        if (is_ctrl(a) && is_cmd_token(b)) || (is_cmd_token(a) && is_ctrl(b)) {
            return Ok(ShortcutSpec::ModifierChord {
                mods: MOD_CTRL | MOD_CMD,
            });
        }
    }

    let Some((&key, modifiers)) = parts.split_last() else {
        return fail("raccourci illisible", "invalid shortcut");
    };
    if parts.iter().any(|part| is_cmd_token(part))
        || (!modifiers.is_empty() && parts.iter().any(|part| is_right_cmd_token(part)))
    {
        return fail(
            "les combinaisons avec la touche Commande sont réservées, sauf Ctrl+Cmd",
            "combinations with the Command key are reserved, except Ctrl+Cmd",
        );
    }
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
    if (mods | modifier_family(key)) & (MOD_CTRL | MOD_ALT) == MOD_CTRL | MOD_ALT {
        return fail(
            "Ctrl+Option est réservé à VoiceOver et à certains claviers",
            "Ctrl+Option is reserved for VoiceOver and some keyboards",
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
            "Option+F4 est réservée par le système",
            "Option+F4 is reserved by the system",
        );
    }
    if mods & MOD_ALT != 0 && trigger == KEY_TAB {
        return fail(
            "Option+Tab est réservée par le système",
            "Option+Tab is reserved by the system",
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

/// `Cmd` under any of its names, including those of other platforms.
fn is_cmd_token(token: &str) -> bool {
    matches!(
        token,
        "CMD"
            | "COMMAND"
            | "SUPER"
            | "WIN"
            | "WINDOWS"
            | "META"
            | "CMDORCTRL"
            | "CMDORCONTROL"
            | "COMMANDORCTRL"
            | "COMMANDORCONTROL"
            | "LCMD"
            | "LEFTCMD"
            | "LEFTCOMMAND"
            | "LEFTSUPER"
            | "LWIN"
            | "LEFTWIN"
            | "METALEFT"
    )
}

fn is_right_cmd_token(token: &str) -> bool {
    matches!(
        token,
        "RIGHTCMD"
            | "RCMD"
            | "RCOMMAND"
            | "RIGHTCOMMAND"
            | "CMDRIGHT"
            | "CMD_RIGHT"
            | "COMMANDRIGHT"
            | "COMMAND_RIGHT"
            | "RIGHTSUPER"
            | "RSUPER"
            | "SUPERRIGHT"
            | "RIGHTWIN"
            | "RWIN"
            | "RIGHTMETA"
            | "METARIGHT"
            | "META_RIGHT"
            | "RMETA"
    )
}

/// `Ctrl+Option` alone deserves the same explanation as `Ctrl+Option+D`.
fn modifier_family(token: &str) -> u8 {
    match token {
        "CTRL" | "CONTROL" => MOD_CTRL,
        "ALT" | "OPTION" => MOD_ALT,
        _ => 0,
    }
}

fn parse_single_key(token: &str, locale: Locale) -> Result<ShortcutSpec, String> {
    let key = match token {
        "RIGHTALT" | "RALT" | "RMENU" | "ALTRIGHT" | "ALT_RIGHT" | "RIGHTOPTION" | "ROPTION"
        | "ROPT" | "OPTIONRIGHT" | "OPTION_RIGHT" => KEY_RIGHTALT,
        token if is_right_cmd_token(token) => KEY_RIGHTCMD,
        "RIGHTCTRL" | "RCONTROL" | "RCTRL" | "CONTROLRIGHT" | "CONTROL_RIGHT" | "RIGHTCONTROL" => {
            KEY_RIGHTCTRL
        }
        "RIGHTSHIFT" | "RSHIFT" | "SHIFTRIGHT" | "SHIFT_RIGHT" => KEY_RIGHTSHIFT,
        "CAPSLOCK" | "CAPS" | "CAPS_LOCK" => KEY_CAPSLOCK,
        "CTRL" | "CONTROL" | "LEFTCTRL" | "LCTRL" | "LCONTROL" | "CONTROLLEFT" | "CONTROL_LEFT"
        | "LEFTCONTROL" | "SHIFT" | "LEFTSHIFT" | "LSHIFT" | "SHIFTLEFT" | "SHIFT_LEFT" | "ALT"
        | "OPTION" | "LEFTALT" | "LALT" | "LMENU" | "ALTLEFT" | "ALT_LEFT" | "LEFTOPTION"
        | "LOPTION" => {
            return Err(t(
                locale,
                "les modificateurs gauches seuls ne peuvent pas servir de raccourci",
                "left modifiers alone cannot be used as a shortcut",
            )
            .into());
        }
        _ => match parse_trigger(token) {
            Some(key) if FUNCTION_KEYS[12..].contains(&key) => key,
            _ => {
                return Err(t(
                    locale,
                    "un raccourci doit inclure un modificateur ou utiliser une touche dédiée (Option droite, Cmd droite, Ctrl droit, Maj droite, Verr. Maj, F13–F20)",
                    "a shortcut must include a modifier or use a dedicated key (Right Option, Right Cmd, Right Ctrl, Right Shift, Caps Lock, F13–F20)",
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
        .find(|(_, names)| names.contains(&token))
        .map(|(code, _)| *code)
}

// ---------------------------------------------------------------- keyboard layout

/// The active keyboard layout.
///
/// Shortcut letters follow the character printed on the key, as on Windows and
/// Linux: `Ctrl+Shift+A` is the "A" key on AZERTY too. Digits follow the
/// position.
#[derive(Clone, Debug, PartialEq, Eq)]
struct KeyLayout {
    /// Key identity for each keycode that may type a character.
    keys: [u16; CHARACTER_KEYS as usize],
    /// Keycode that means "V" while Command is down.
    paste_key: u16,
}

impl KeyLayout {
    /// US positions, used until (or unless) the real layout is known.
    fn physical() -> Self {
        Self::from_characters(|_, _| None)
    }

    /// `character(keycode, command)` is what a key types alone or with Command.
    fn from_characters(character: impl Fn(u16, bool) -> Option<char>) -> Self {
        let types_v = |command: bool| {
            (0..CHARACTER_KEYS).find(|&code| matches!(character(code, command), Some('v' | 'V')))
        };
        Self {
            keys: std::array::from_fn(|code| {
                let code = code as u16;
                match character(code, false) {
                    Some(c) if c.is_ascii_alphabetic() => {
                        LETTERS[usize::from(c.to_ascii_lowercase() as u8 - b'a')]
                    }
                    // Punctuation or an accent where US keyboards have a letter
                    // (AZERTY "," on the M position). Other scripts keep the
                    // physical position.
                    Some('!'..='\u{24F}') if LETTERS.contains(&code) => KEY_UNKNOWN,
                    _ => code,
                }
            }),
            // Some layouts change with Command ("Dvorak - QWERTY ⌘"), and
            // Cyrillic or Greek ones only have Latin letters then.
            paste_key: types_v(true)
                .or_else(|| types_v(false))
                .unwrap_or(KEY_ANSI_V),
        }
    }

    fn key(&self, code: u16) -> u16 {
        self.keys.get(usize::from(code)).copied().unwrap_or(code)
    }
}

static LAYOUT: LazyLock<Mutex<Arc<KeyLayout>>> =
    LazyLock::new(|| Mutex::new(Arc::new(KeyLayout::physical())));
/// A refresh is already on its way to the main thread.
static LAYOUT_REQUESTED: AtomicBool = AtomicBool::new(false);

fn current_layout() -> Arc<KeyLayout> {
    lock(&LAYOUT).clone()
}

/// Read the layout again. Main thread only: the text input sources API aborts
/// the process when called from another one.
fn refresh_layout() {
    if let Some(layout) = read_layout() {
        *lock(&LAYOUT) = Arc::new(layout);
    }
}

/// Refresh the layout soon, without waiting.
fn request_layout_refresh() {
    if !LAYOUT_REQUESTED.swap(true, Ordering::AcqRel) {
        run_on_main(|| {
            LAYOUT_REQUESTED.store(false, Ordering::Release);
            refresh_layout();
        });
    }
}

/// Virtual keycode of the key that types "v" in the active layout, for `Cmd+V`.
pub(crate) fn keycode_for_char_v() -> u16 {
    // SAFETY: no precondition.
    if unsafe { libc::pthread_main_np() } != 0 {
        refresh_layout();
    } else {
        let (done, refreshed) = mpsc::sync_channel(1);
        run_on_main(move || {
            refresh_layout();
            let _ = done.try_send(());
        });
        // A busy main thread leaves the last known layout.
        let _ = refreshed.recv_timeout(LAYOUT_TIMEOUT);
    }
    current_layout().paste_key
}

#[repr(C)]
struct DispatchQueue {
    _opaque: [u8; 0],
}

// libdispatch is part of libSystem, which every program links.
unsafe extern "C" {
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(
        queue: *const DispatchQueue,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
}

type MainJob = Box<dyn FnOnce() + Send>;

/// Run `job` on the main thread once its run loop is free.
fn run_on_main(job: impl FnOnce() + Send + 'static) {
    unsafe extern "C" fn work(context: *mut c_void) {
        // SAFETY: `context` is the box leaked below, given back exactly once.
        let job = unsafe { Box::from_raw(context.cast::<MainJob>()) };
        let _ = catch_unwind(AssertUnwindSafe(*job));
    }
    let job: Box<MainJob> = Box::new(Box::new(job));
    // SAFETY: the main queue always exists, and `work` takes the box back.
    unsafe {
        dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(job).cast(), work);
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: *const CFString;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> Option<NonNull<CFType>>;
    fn TISGetInputSourceProperty(source: &CFType, key: *const CFString) -> *const CFType;
    fn LMGetKbdType() -> u8;
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn UCKeyTranslate(
        layout: *const c_void,
        keycode: u16,
        action: u16,
        modifiers: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: c_ulong,
        length: *mut c_ulong,
        text: *mut u16,
    ) -> i32;
}

/// `kUCKeyActionDisplay`: the character printed on the key.
const UC_KEY_ACTION_DISPLAY: u16 = 3;
/// `kUCKeyTranslateNoDeadKeysMask`.
const UC_NO_DEAD_KEYS: u32 = 1;
/// `cmdKey >> 8`, the format `UCKeyTranslate` wants.
const UC_COMMAND: u32 = 1;

/// Main thread only, see [`refresh_layout`].
fn read_layout() -> Option<KeyLayout> {
    // SAFETY: called on the main thread, as these functions require; both
    // return an owned reference or null.
    let sources = unsafe {
        [
            TISCopyCurrentKeyboardLayoutInputSource(),
            // Some input methods have no layout data of their own.
            TISCopyCurrentASCIICapableKeyboardLayoutInputSource(),
        ]
        .map(|source| source.map(|source| CFRetained::from_raw(source)))
    };
    let data = sources.iter().flatten().find_map(|source| {
        // SAFETY: valid source and constant key. The property belongs to the
        // source: it is retained to outlive it.
        let property = unsafe {
            let value = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
            CFRetained::retain(NonNull::new(value.cast_mut())?)
        };
        property.downcast::<CFData>().ok()
    })?;
    if data.is_empty() {
        return None;
    }
    let layout = data.byte_ptr();
    // SAFETY: no precondition.
    let keyboard_type = u32::from(unsafe { LMGetKbdType() });
    Some(KeyLayout::from_characters(|keycode, command| {
        let mut dead_keys = 0;
        let mut length: c_ulong = 0;
        let mut text = [0u16; 4];
        // SAFETY: `layout` points into `data`, alive for this whole call, and
        // the output buffer has the announced length.
        let status = unsafe {
            UCKeyTranslate(
                layout.cast(),
                keycode,
                UC_KEY_ACTION_DISPLAY,
                if command { UC_COMMAND } else { 0 },
                keyboard_type,
                UC_NO_DEAD_KEYS,
                &mut dead_keys,
                text.len() as c_ulong,
                &mut length,
                text.as_mut_ptr(),
            )
        };
        (status == 0 && length == 1)
            .then(|| char::from_u32(u32::from(text[0])))
            .flatten()
    }))
}

// ---------------------------------------------------------------- state machine

/// A set of keys (macOS keycodes are below 256).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeySet([u64; 4]);

impl KeySet {
    fn slot(key: u16) -> (usize, u64) {
        (usize::from(key) / 64, 1 << (key % 64))
    }

    fn contains(&self, key: u16) -> bool {
        let (word, bit) = Self::slot(key);
        self.0.get(word).is_some_and(|w| w & bit != 0)
    }

    fn insert(&mut self, key: u16) {
        let (word, bit) = Self::slot(key);
        if let Some(w) = self.0.get_mut(word) {
            *w |= bit;
        }
    }

    fn is_empty(&self) -> bool {
        self.0 == [0; 4]
    }

    fn retain(&mut self, keep: impl Fn(u16) -> bool) {
        for key in (0..256)
            .filter(|&key| self.contains(key))
            .collect::<Vec<_>>()
        {
            if !keep(key) {
                self.remove(key);
            }
        }
    }

    /// Returns `true` when the key was present.
    fn remove(&mut self, key: u16) -> bool {
        let present = self.contains(key);
        let (word, bit) = Self::slot(key);
        if let Some(w) = self.0.get_mut(word) {
            *w &= !bit;
        }
        present
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    Press,
    Repeat,
    Release,
    /// A modifier went down or up: the flags tell which.
    Flags,
}

/// One keyboard event as seen by the tap.
#[derive(Clone, Copy, Debug)]
struct RawKey {
    code: u16,
    action: KeyAction,
    flags: u64,
    /// Sent by a keyboard rather than posted by another application, whose
    /// flags say nothing about the keys really held.
    hardware: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookEvent {
    Pressed,
    Released,
    Cancel,
    Aborted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Verdict {
    /// At most two events come from one key: a late release, then its own.
    events: [Option<HookEvent>; 2],
    /// Hide the key from the applications.
    swallow: bool,
}

#[derive(Clone, Copy)]
struct HookCtx<'a> {
    spec: Option<ShortcutSpec>,
    layout: &'a KeyLayout,
    reset_gen: u32,
    escape_armed: bool,
    capture_paused: bool,
    now_ms: u64,
}

/// The shortcut in progress. Kept separately from the bound shortcut so that a
/// rebind never loses the matching release.
#[derive(Clone, Copy, Debug)]
struct ActiveShortcut {
    spec: ShortcutSpec,
    /// Physical key that started it, whatever the layout becomes.
    code: u16,
    since: u64,
}

/// Pure keyboard state machine, fed by the event tap.
#[derive(Default)]
struct MacHookMachine {
    sides: Sides,
    caps_lock: bool,
    /// Ordinary keys that are down.
    held: KeySet,
    /// Keys hidden from the applications until they are released.
    swallowed: KeySet,
    active: Option<ActiveShortcut>,
    last_reset: u32,
}

impl MacHookMachine {
    /// The controller already ended the take (lock, suspend). An application
    /// must still not see the end of a key it never saw.
    fn catch_up_reset(&mut self, reset_gen: u32) {
        if reset_gen != self.last_reset {
            *self = Self {
                last_reset: reset_gen,
                swallowed: self.swallowed,
                ..Self::default()
            };
        }
    }

    fn process(&mut self, key: RawKey, ctx: &HookCtx<'_>) -> Verdict {
        self.catch_up_reset(ctx.reset_gen);
        match key.action {
            KeyAction::Flags => self.flags_changed(key, ctx),
            KeyAction::Press | KeyAction::Repeat => self.key_down(key, ctx),
            KeyAction::Release => {
                self.trust_flags(key);
                self.held.remove(key.code);
                // Even while paused: a Push-to-Talk take started before the
                // capture must still end when its key is let go.
                Verdict {
                    events: [self.end_if_broken(), None],
                    swallow: self.swallowed.remove(key.code),
                }
            }
        }
    }

    fn flags_changed(&mut self, key: RawKey, ctx: &HookCtx<'_>) -> Verdict {
        let before = self.sides;
        let caps_before = self.caps_lock;
        self.sides = before.update(key.flags, Some(key.code));
        self.caps_lock = caps_lock_on(key.flags);
        let released = self.end_if_broken();

        // Only the key that just went down may start something: after a reset,
        // other modifiers may turn out to be held already.
        let bit = Sides::bit(key.code);
        let pressed = if key.code == KEY_CAPSLOCK {
            self.caps_lock && !caps_before
        } else {
            self.sides.0 & bit != 0 && before.0 & bit == 0
        };
        let starts = pressed
            && !ctx.capture_paused
            && self.active.is_none()
            && match ctx.spec {
                Some(ShortcutSpec::SingleKey { key: bound }) => key.code == bound,
                // This very key must complete the chord, whichever comes last.
                Some(ShortcutSpec::ModifierChord { mods }) => {
                    self.sides.families() == mods && Sides(self.sides.0 & !bit).families() != mods
                }
                _ => false,
            };
        let started = ctx
            .spec
            .filter(|_| starts)
            .map(|spec| self.start(spec, key.code, ctx.now_ms));
        Verdict {
            events: in_order(released, started),
            swallow: false,
        }
    }

    fn key_down(&mut self, key: RawKey, ctx: &HookCtx<'_>) -> Verdict {
        self.trust_flags(key);
        let mut released = self.end_if_broken();
        // A keyboard marks its repeats, so a second press means that the
        // release was lost. Other sources may repeat plain presses.
        let repeats =
            key.action == KeyAction::Repeat || (!key.hardware && self.held.contains(key.code));
        if repeats {
            return Verdict {
                events: [released, None],
                swallow: self.swallowed.contains(key.code),
            };
        }
        if self.held.remove(key.code) {
            released = released.or(self.end_if_broken());
        }
        self.held.insert(key.code);
        self.swallowed.remove(key.code);

        // Settings are capturing a new shortcut: track keys, trigger nothing.
        let (event, swallow) = if ctx.capture_paused {
            (None, false)
        } else {
            self.press(key, ctx)
        };
        if swallow {
            self.swallowed.insert(key.code);
        }
        Verdict {
            events: in_order(released, event),
            swallow,
        }
    }

    /// Meaning of a fresh key press, and whether it is hidden.
    fn press(&mut self, key: RawKey, ctx: &HookCtx<'_>) -> (Option<HookEvent>, bool) {
        let code = key.code;
        // With any modifier of its own, Escape is somebody else's shortcut:
        // Cmd+Option+Escape (Force Quit) must always go through. Those of the
        // shortcut being held to talk do not count.
        if code == KEY_ESC {
            let held = self.active.map_or(0, |active| active.spec.families());
            if flag_families(key.flags) & !held == 0 {
                let cancels = ctx.escape_armed;
                return (cancels.then_some(HookEvent::Cancel), cancels);
            }
        }
        if self.active.is_some() {
            return (self.abort_if_nascent(ctx.now_ms), false);
        }
        let key = ctx.layout.key(code);
        match ctx.spec {
            Some(spec @ ShortcutSpec::SingleKey { key: bound }) if key == bound => {
                (Some(self.start(spec, code, ctx.now_ms)), true)
            }
            Some(spec @ ShortcutSpec::Combo { mods, trigger })
                if key == trigger && self.sides.families() == mods =>
            {
                (Some(self.start(spec, code, ctx.now_ms)), true)
            }
            _ => (None, false),
        }
    }

    /// Something else happened right after modifiers started a take: they were
    /// the beginning of an ordinary shortcut.
    fn abort_if_nascent(&mut self, now_ms: u64) -> Option<HookEvent> {
        self.active
            .take_if(|active| {
                active.spec.is_modifier_only()
                    && now_ms.saturating_sub(active.since) <= CHORD_ABORT_WINDOW_MS
            })
            .map(|_| HookEvent::Aborted)
    }

    /// `Ctrl+Cmd+drag` and `Right Cmd+click` are not dictations either.
    fn mouse_down(&mut self, reset_gen: u32, now_ms: u64) -> Option<HookEvent> {
        self.catch_up_reset(reset_gen);
        self.abort_if_nascent(now_ms)
    }

    fn start(&mut self, spec: ShortcutSpec, code: u16, now_ms: u64) -> HookEvent {
        self.active = Some(ActiveShortcut {
            spec,
            code,
            since: now_ms,
        });
        HookEvent::Pressed
    }

    /// Ordinary keys also carry the state of the modifiers, which recovers
    /// changes missed while the tap was not receiving events.
    fn trust_flags(&mut self, key: RawKey) {
        if key.hardware {
            self.sides = self.sides.update(key.flags, None);
            self.caps_lock = caps_lock_on(key.flags);
        }
    }

    fn end_if_broken(&mut self) -> Option<HookEvent> {
        let ActiveShortcut { spec, code, .. } = self.active?;
        let intact = match spec {
            ShortcutSpec::SingleKey { key: KEY_CAPSLOCK } => self.caps_lock,
            ShortcutSpec::SingleKey { key } => match Sides::bit(key) {
                0 => self.held.contains(code),
                bit => self.sides.0 & bit != 0,
            },
            ShortcutSpec::Combo { mods, .. } => self.held.contains(code) && self.sides.holds(mods),
            ShortcutSpec::ModifierChord { mods } => self.sides.holds(mods),
        };
        if intact {
            return None;
        }
        self.active = None;
        Some(HookEvent::Released)
    }

    /// Whether the take in progress is old enough for its modifiers to be
    /// checked. Recent state is trusted as is: the real one may already be
    /// ahead of the events of a very quick tap.
    fn wants_reconcile(&self, now_ms: u64) -> bool {
        self.active
            .is_some_and(|active| now_ms.saturating_sub(active.since) > RECONCILE_AFTER_MS)
    }

    /// Forget modifiers whose release was lost, given the real flags.
    fn reconcile_flags(&mut self, flags: u64) -> Option<HookEvent> {
        for (index, pair) in MODIFIERS.iter().enumerate() {
            if flags & pair.flag == 0 {
                self.sides.0 &= !(3 << (index * 2));
            }
        }
        self.caps_lock &= caps_lock_on(flags);
        self.end_if_broken()
    }

    /// Same for the ordinary key of the shortcut in progress.
    fn reconcile_key(&mut self, is_down: impl Fn(u16) -> bool) -> Option<HookEvent> {
        let code = self.active?.code;
        if self.held.contains(code) && !is_down(code) {
            self.held.remove(code);
        }
        self.end_if_broken()
    }

    /// The tap is gone: nothing will report the end of the shortcut.
    fn abandon(&mut self) -> Option<HookEvent> {
        self.active.take().map(|_| HookEvent::Released)
    }
}

fn in_order(first: Option<HookEvent>, second: Option<HookEvent>) -> [Option<HookEvent>; 2] {
    match first {
        Some(_) => [first, second],
        None => [second, None],
    }
}

// ---------------------------------------------------------------- shared state

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The run loop of the tap thread, and a source that makes it look at the shared
/// state again. Signalled while the loop is not running, the source still ends
/// the next run: no change is ever missed.
struct TapRunLoop {
    run_loop: CFRetained<CFRunLoop>,
    nudge: CFRetained<CFRunLoopSource>,
}

// SAFETY: only `CFRunLoopSourceSignal` and `CFRunLoopWakeUp` are called from
// other threads, which is allowed.
unsafe impl Send for TapRunLoop {}

struct SharedState {
    spec: Mutex<Option<ShortcutSpec>>,
    reset_gen: AtomicU32,
    escape_armed: AtomicBool,
    capture_paused: AtomicBool,
    /// The tap is attached and able to detect the shortcut.
    active: AtomicBool,
    stopped: AtomicBool,
    origin: Instant,
    /// Set to retry attaching the tap (or stop) at once.
    wake: Mutex<bool>,
    wake_signal: Condvar,
    run_loop: Mutex<Option<TapRunLoop>>,
    /// `None` stops the dispatcher.
    events: mpsc::Sender<Option<HookEvent>>,
}

impl SharedState {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn spec(&self) -> Option<ShortcutSpec> {
        *lock(&self.spec)
    }

    fn set_spec(&self, spec: Option<ShortcutSpec>) {
        *lock(&self.spec) = spec;
        self.nudge();
        if spec.is_some_and(ShortcutSpec::depends_on_layout) {
            request_layout_refresh();
        }
    }

    fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    fn emit(&self, events: impl IntoIterator<Item = HookEvent>) {
        for event in events {
            let _ = self.events.send(Some(event));
        }
    }

    fn signal(&self) {
        *lock(&self.wake) = true;
        self.wake_signal.notify_all();
    }

    /// Have the tap thread, if a tap runs, look at this state again.
    fn nudge(&self) {
        if let Some(tap) = &*lock(&self.run_loop) {
            tap.nudge.signal();
            tap.run_loop.wake_up();
        }
    }

    /// Sleep until the next attempt, or less when signalled.
    fn wait(&self, limit: Duration) {
        let guard = lock(&self.wake);
        let (mut signalled, _) = self
            .wake_signal
            .wait_timeout_while(guard, limit, |signalled| !*signalled)
            .unwrap_or_else(PoisonError::into_inner);
        *signalled = false;
    }
}

// ---------------------------------------------------------------- event tap

/// What a tap may do to the events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapPower {
    /// See copies. Cannot delay, hide or block anything.
    Listen,
    /// Hide events, each of which waits for our answer: left behind by a
    /// withdrawn permission, such a tap would block the whole keyboard.
    Swallow,
}

impl TapPower {
    /// The least power that does the job.
    fn needed(spec: Option<ShortcutSpec>, escape_armed: bool, swallowing: bool) -> Self {
        if escape_armed || swallowing || spec.is_some_and(ShortcutSpec::is_swallowed) {
            Self::Swallow
        } else {
            Self::Listen
        }
    }
}

const KEYBOARD_EVENTS: [CGEventType; 3] = [
    CGEventType::KeyDown,
    CGEventType::KeyUp,
    CGEventType::FlagsChanged,
];
const MOUSE_DOWN_EVENTS: [CGEventType; 3] = [
    CGEventType::LeftMouseDown,
    CGEventType::RightMouseDown,
    CGEventType::OtherMouseDown,
];

fn event_mask(kinds: &[CGEventType]) -> CGEventMask {
    kinds.iter().fold(0, |mask, kind| mask | 1 << kind.0)
}

/// Whether macOS still lets Sambler hold an active tap, asked by creating one
/// and closing it at once. `AXIsProcessTrusted` cannot tell: it keeps answering
/// `true` to a process whose entry was removed from the Accessibility list.
pub(crate) fn can_create_active_tap() -> bool {
    unsafe extern "C-unwind" fn pass(
        _proxy: CGEventTapProxy,
        _kind: CGEventType,
        event: NonNull<CGEvent>,
        _info: *mut c_void,
    ) -> *mut CGEvent {
        event.as_ptr()
    }
    // SAFETY: the callback uses no context, and never runs since the tap is not
    // added to a run loop.
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            event_mask(&[CGEventType::KeyDown]),
            Some(pass),
            ptr::null_mut(),
        )
    };
    // Dropping the port releases it.
    tap.is_some_and(|tap| {
        tap.invalidate();
        true
    })
}

fn supervise(shared: &SharedState) {
    while !shared.stopped() {
        // Fails while the permission is missing; `is_active` tells.
        if autoreleasepool(|_| can_control()) {
            let _ = run_tap(shared);
        }
        shared.active.store(false, Ordering::Release);
        if !shared.stopped() {
            shared.wait(RETRY_PERIOD);
        }
    }
}

/// What the tap callback needs. Only used by the tap thread.
struct TapContext<'a> {
    shared: &'a SharedState,
    /// Outlives the taps, which are replaced as [`TapPower`] changes.
    machine: RefCell<MacHookMachine>,
    keyboard: RefCell<Option<CFRetained<CFMachPort>>>,
    /// Always listens only, so that the mouse can never be blocked.
    mouse: RefCell<Option<CFRetained<CFMachPort>>>,
    /// The permission was withdrawn: the taps are disabled, about to go.
    revoked: Cell<bool>,
    /// Whether the keyboard tap can hide events, and thus block the keyboard.
    can_block: Cell<bool>,
}

/// Detaches the taps however [`run_tap`] ends.
struct AttachedTap<'a, 'b> {
    context: &'a TapContext<'b>,
    nudge: CFRetained<CFRunLoopSource>,
}

impl Drop for AttachedTap<'_, '_> {
    fn drop(&mut self) {
        let shared = self.context.shared;
        shared.active.store(false, Ordering::Release);
        *lock(&shared.run_loop) = None;
        self.nudge.invalidate();
        for port in [&self.context.keyboard, &self.context.mouse] {
            close_tap(port.take());
        }
        shared.emit(self.context.machine.borrow_mut().abandon());
    }
}

fn close_tap(port: Option<CFRetained<CFMachPort>>) {
    if let Some(port) = port {
        CGEvent::tap_enable(&port, false);
        // Also removes its source from the run loop.
        port.invalidate();
    }
}

/// A source whose only effect is to end the current [`CFRunLoop::run_in_mode`].
fn nudge_source() -> Option<CFRetained<CFRunLoopSource>> {
    unsafe extern "C-unwind" fn stop_current_run_loop(_info: *mut c_void) {
        if let Some(run_loop) = CFRunLoop::current() {
            run_loop.stop();
        }
    }
    let mut context = CFRunLoopSourceContext {
        version: 0,
        info: ptr::null_mut(),
        retain: None,
        release: None,
        copyDescription: None,
        equal: None,
        hash: None,
        schedule: None,
        cancel: None,
        perform: Some(stop_current_run_loop),
    };
    // SAFETY: Core Foundation copies the context, valid for this call.
    unsafe { CFRunLoopSource::new(None, 0, &raw mut context) }
}

/// Watch the keyboard until the hook stops or the permission is withdrawn.
/// `None` when a tap cannot be created.
fn run_tap(shared: &SharedState) -> Option<()> {
    let run_loop = CFRunLoop::current()?;
    let nudge = nudge_source()?;
    // SAFETY: a constant of CoreFoundation.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&nudge), mode);
    // Declared before `attached`, which closes every tap using it.
    let context = TapContext {
        shared,
        machine: RefCell::default(),
        keyboard: RefCell::new(None),
        mouse: RefCell::new(None),
        revoked: Cell::new(false),
        can_block: Cell::new(false),
    };
    let attached = AttachedTap {
        context: &context,
        nudge: nudge.clone(),
    };
    *lock(&shared.run_loop) = Some(TapRunLoop { run_loop, nudge });

    let mut power = context.needed_power();
    context.attach_keyboard(power)?;
    // Optional: without it, clicks merely do not abort a nascent take.
    *context.mouse.borrow_mut() = context.create_tap(TapPower::Listen, &MOUSE_DOWN_EVENTS);
    shared.active.store(true, Ordering::Release);

    let mut probed = Instant::now();
    // One turn of the loop, `Some(false)` to end it. This thread lives as long as
    // Sambler: what each turn autoreleases must not pile up.
    let mut turn = || -> Option<bool> {
        let needed = context.needed_power();
        if needed != power {
            power = needed;
            context.replace_keyboard(needed)?;
        }
        let period = if context.can_block.get() {
            ACTIVE_PROBE_PERIOD
        } else {
            LISTEN_PROBE_PERIOD
        };
        if probed.elapsed() >= period {
            probed = Instant::now();
            if !can_create_active_tap() {
                return Some(false);
            }
        }
        if !accessibility_trusted() || !context.is_attached() {
            return Some(false);
        }
        let slice = if context.machine.borrow().active.is_some() {
            TAKE_SLICE_S
        } else {
            IDLE_SLICE_S
        };
        CFRunLoop::run_in_mode(mode, slice, false);
        context.reconcile_old_take();
        Some(true)
    };
    while !shared.stopped() && autoreleasepool(|_| turn())? {}
    drop(attached);
    Some(())
}

unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `info` is the `TapContext` given to `tap_create`, still alive.
    let context = unsafe { &*info.cast::<TapContext<'_>>() };
    let swallow = catch_unwind(AssertUnwindSafe(|| match kind {
        // macOS disables taps that were slow once, or on some user actions.
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            context.resume();
            false
        }
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            context.mouse_down();
            false
        }
        // SAFETY: a keyboard event, valid during the callback.
        _ => context.handle(kind, unsafe { event.as_ref() }),
    }))
    .unwrap_or(false);
    if swallow {
        ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

impl TapContext<'_> {
    fn needed_power(&self) -> TapPower {
        let shared = self.shared;
        let (spec, escape_armed) = (shared.spec(), shared.escape_armed.load(Ordering::Acquire));
        let mut machine = self.machine.borrow_mut();
        if TapPower::needed(spec, escape_armed, false) == TapPower::Listen {
            // Only a hidden key still asks for more, until its release. A lost
            // one must not ask forever.
            machine.swallowed.retain(is_really_down);
        }
        TapPower::needed(spec, escape_armed, !machine.swallowed.is_empty())
    }

    /// Create a tap for `kinds` and add it to the run loop of this thread.
    fn create_tap(&self, power: TapPower, kinds: &[CGEventType]) -> Option<CFRetained<CFMachPort>> {
        // SAFETY: `self` outlives the tap, which `AttachedTap` invalidates before
        // `run_tap` returns; the callback runs on this thread only.
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                match power {
                    TapPower::Listen => CGEventTapOptions::ListenOnly,
                    TapPower::Swallow => CGEventTapOptions::Default,
                },
                event_mask(kinds),
                Some(tap_callback),
                ptr::from_ref(self).cast_mut().cast(),
            )
        }?;
        let (Some(source), Some(run_loop)) = (
            CFMachPort::new_run_loop_source(None, Some(&port), 0),
            CFRunLoop::current(),
        ) else {
            close_tap(Some(port));
            return None;
        };
        // SAFETY: a constant of CoreFoundation.
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        CGEvent::tap_enable(&port, true);
        Some(port)
    }

    fn attach_keyboard(&self, power: TapPower) -> Option<()> {
        let (port, can_block) = match self.create_tap(power, &KEYBOARD_EVENTS) {
            Some(port) => (port, power == TapPower::Swallow),
            // Listening is a separate permission (Input Monitoring), which the
            // Accessibility one normally includes. If this Mac disagrees, the
            // shortcut still works, under the watch of the regular probe.
            None if power == TapPower::Listen => {
                (self.create_tap(TapPower::Swallow, &KEYBOARD_EVENTS)?, true)
            }
            None => return None,
        };
        self.can_block.set(can_block);
        *self.keyboard.borrow_mut() = Some(port);
        Some(())
    }

    /// Change the power of the keyboard tap, which takes a new tap. The state
    /// machine goes on, so a take in progress is not disturbed.
    fn replace_keyboard(&self, power: TapPower) -> Option<()> {
        let old = self.keyboard.take();
        if let Some(old) = &old {
            CGEvent::tap_enable(old, false);
            // Handle what it already received. Bounded: nothing new arrives.
            // SAFETY: a constant of CoreFoundation.
            let mode = unsafe { kCFRunLoopDefaultMode };
            let mut nudged = false;
            for _ in 0..64 {
                match CFRunLoop::run_in_mode(mode, 0.0, true) {
                    CFRunLoopRunResult::HandledSource => {}
                    CFRunLoopRunResult::Stopped => nudged = true,
                    _ => break,
                }
            }
            if nudged {
                // It was meant for `run_tap`.
                self.shared.nudge();
            }
        }
        close_tap(old);
        self.attach_keyboard(power)?;
        self.catch_up();
        Some(())
    }

    fn is_attached(&self) -> bool {
        !self.revoked.get()
            && match &*self.keyboard.borrow() {
                Some(port) if !port.is_valid() => false,
                Some(port) if CGEvent::tap_is_enabled(port) => true,
                Some(_) => self.resume(),
                None => false,
            }
    }

    fn mouse_down(&self) {
        let shared = self.shared;
        let aborted = self
            .machine
            .borrow_mut()
            .mouse_down(shared.reset_gen.load(Ordering::Acquire), shared.now_ms());
        shared.emit(aborted);
    }

    /// Returns `true` to hide the event from the applications.
    fn handle(&self, kind: CGEventType, event: &CGEvent) -> bool {
        let field = |field| CGEvent::integer_value_field(Some(event), field);
        if field(CGEventField::EventSourceUserData) == SAMBLER_EVENT_USER_DATA {
            return false;
        }
        let action = match kind {
            CGEventType::KeyDown if field(CGEventField::KeyboardEventAutorepeat) != 0 => {
                KeyAction::Repeat
            }
            CGEventType::KeyDown => KeyAction::Press,
            CGEventType::KeyUp => KeyAction::Release,
            CGEventType::FlagsChanged => KeyAction::Flags,
            _ => return false,
        };
        let Ok(code) = u16::try_from(field(CGEventField::KeyboardEventKeycode)) else {
            return false;
        };
        let shared = self.shared;
        let spec = shared.spec();
        if action == KeyAction::Flags && spec.is_some_and(ShortcutSpec::depends_on_layout) {
            // The layout may have changed since the last shortcut: read it
            // again before the letter that follows this modifier.
            request_layout_refresh();
        }
        let key = RawKey {
            code,
            action,
            flags: CGEvent::flags(Some(event)).0,
            hardware: field(CGEventField::EventSourceUnixProcessID) == 0,
        };
        let mut machine = self.machine.borrow_mut();
        let verdict = machine.process(
            key,
            &HookCtx {
                spec,
                layout: &current_layout(),
                reset_gen: shared.reset_gen.load(Ordering::Acquire),
                escape_armed: shared.escape_armed.load(Ordering::Acquire),
                capture_paused: shared.capture_paused.load(Ordering::Acquire),
                now_ms: shared.now_ms(),
            },
        );
        shared.emit(verdict.events.into_iter().flatten());
        if !self.can_block.get() {
            // Escape was armed an instant ago and the application still saw this
            // key: it must also see its release.
            machine.swallowed.remove(code);
            return false;
        }
        verdict.swallow
    }

    /// Enable the taps again after macOS disabled them, unless it did so because
    /// the permission is gone: an active tap would then block the keyboard.
    fn resume(&self) -> bool {
        let allowed = can_control();
        if !allowed {
            self.revoked.set(true);
            self.shared.active.store(false, Ordering::Release);
        }
        for port in [&self.keyboard, &self.mouse] {
            if let Some(port) = &*port.borrow() {
                CGEvent::tap_enable(port, allowed);
            }
        }
        if allowed {
            self.catch_up();
        } else {
            // `run_tap` closes them, now rather than at the end of its slice.
            self.shared.nudge();
        }
        allowed
    }

    /// Notice the releases missed while no tap was enabled.
    fn catch_up(&self) {
        let mut machine = self.machine.borrow_mut();
        let released = machine
            .reconcile_flags(real_flags())
            .or_else(|| machine.reconcile_key(is_really_down));
        self.shared.emit(released);
    }

    fn reconcile_old_take(&self) {
        let mut machine = self.machine.borrow_mut();
        if machine.wants_reconcile(self.shared.now_ms()) {
            let released = machine.reconcile_flags(real_flags());
            self.shared.emit(released);
        }
    }
}

/// The keyboard itself, and the session, which also counts remote keyboards.
const KEY_STATES: [CGEventSourceStateID; 2] = [
    CGEventSourceStateID::HIDSystemState,
    CGEventSourceStateID::CombinedSessionState,
];

fn real_flags() -> u64 {
    KEY_STATES.iter().fold(0, |flags, &state| {
        flags | CGEventSource::flags_state(state).0
    })
}

fn is_really_down(code: u16) -> bool {
    KEY_STATES
        .iter()
        .any(|&state| CGEventSource::key_state(state, code))
}

// ---------------------------------------------------------------- public hook

/// Global dictation shortcut and Escape cancellation for the whole session.
pub struct MacKeyboardHook {
    shared: Arc<SharedState>,
    backend: Option<JoinHandle<()>>,
    dispatcher: Option<JoinHandle<()>>,
}

impl MacKeyboardHook {
    /// Start watching for `accelerator`. Fails only for an invalid shortcut or
    /// when threads cannot start: the tap attaches on its own once the
    /// Accessibility permission is granted, see [`Self::is_active`].
    pub fn start<F, C, A>(
        accelerator: &str,
        on_shortcut: F,
        on_cancel: C,
        on_abort: A,
    ) -> Result<Self, String>
    where
        F: Fn(KeyEdge) + Send + Sync + 'static,
        C: Fn() + Send + Sync + 'static,
        A: Fn() + Send + Sync + 'static,
    {
        let spec = parse_shortcut_for(accelerator, crate::i18n::system_locale())?;
        Self::start_inner(Some(spec), on_shortcut, on_cancel, on_abort)
    }

    /// Start without a dictation shortcut; only Escape cancellation works.
    pub fn start_unbound<F, C, A>(on_shortcut: F, on_cancel: C, on_abort: A) -> Result<Self, String>
    where
        F: Fn(KeyEdge) + Send + Sync + 'static,
        C: Fn() + Send + Sync + 'static,
        A: Fn() + Send + Sync + 'static,
    {
        Self::start_inner(None, on_shortcut, on_cancel, on_abort)
    }

    fn start_inner(
        spec: Option<ShortcutSpec>,
        on_shortcut: impl Fn(KeyEdge) + Send + 'static,
        on_cancel: impl Fn() + Send + 'static,
        on_abort: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let (events, received) = mpsc::channel();
        let shared = Arc::new(SharedState {
            spec: Mutex::new(None),
            reset_gen: AtomicU32::new(0),
            escape_armed: AtomicBool::new(false),
            capture_paused: AtomicBool::new(false),
            active: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            origin: Instant::now(),
            wake: Mutex::new(false),
            wake_signal: Condvar::new(),
            run_loop: Mutex::new(None),
            events,
        });
        shared.set_spec(spec);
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

    /// `true` while the shortcut can be detected. Becomes `true` shortly after
    /// the start, and changes with the Accessibility permission.
    #[allow(dead_code)]
    pub fn is_active(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| !b.is_finished())
            && self.shared.active.load(Ordering::Acquire)
    }

    /// Attach the tap now rather than at the next attempt. Call it when the
    /// Accessibility permission may have just been granted.
    #[allow(dead_code)]
    pub fn ensure_started(&self) {
        if !self.shared.active.load(Ordering::Acquire) {
            self.shared.signal();
        }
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
        if self.shared.escape_armed.swap(active, Ordering::AcqRel) != active {
            self.shared.nudge();
        }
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

impl Drop for MacKeyboardHook {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.signal();
        if let Some(backend) = self.backend.take() {
            // Repeated because the tap may be about to start.
            while !backend.is_finished() {
                self.shared.nudge();
                thread::sleep(Duration::from_millis(2));
            }
            let _ = backend.join();
        }
        // The dispatcher outlives the tap so that a last release gets out.
        let _ = self.shared.events.send(None);
        if let Some(dispatcher) = self.dispatcher.take()
            // A callback may own the last reference to the hook.
            && dispatcher.thread().id() != thread::current().id()
        {
            let _ = dispatcher.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::HookEvent::{Aborted, Cancel, Pressed, Released};
    use super::*;

    const KEY_C: u16 = LETTERS[2];
    const KEY_D: u16 = LETTERS[3];
    const KEY_F: u16 = LETTERS[5];
    const KEY_Q: u16 = LETTERS[16];
    const F2: u16 = FUNCTION_KEYS[1];
    const F13: u16 = FUNCTION_KEYS[12];

    fn spec(text: &str) -> ShortcutSpec {
        parse_shortcut_for(text, Locale::En).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    // ------------------------------------------------------------- parsing

    #[test]
    fn chord_accepts_every_spelling_and_order() {
        let chord = ShortcutSpec::ModifierChord {
            mods: MOD_CTRL | MOD_CMD,
        };
        for text in [
            "Ctrl+Cmd",
            "Cmd+Ctrl",
            "Ctrl+Super",
            "Super+Ctrl",
            "Ctrl+Win",
            "Win+Ctrl",
            "Control+Command",
            "control + meta",
        ] {
            assert_eq!(spec(text), chord, "{text}");
        }
        assert_eq!(spec(crate::settings::DEFAULT_SHORTCUT), chord);
    }

    #[test]
    fn combos_and_single_keys_are_parsed() {
        let combo = |mods, trigger| ShortcutSpec::Combo { mods, trigger };
        assert_eq!(spec("Alt+Space"), combo(MOD_ALT, KEY_SPACE));
        assert_eq!(spec("Option+Space"), combo(MOD_ALT, KEY_SPACE));
        assert_eq!(spec("Ctrl+Shift+F2"), combo(MOD_CTRL | MOD_SHIFT, F2));
        assert_eq!(spec("Ctrl+Shift+KeyD"), combo(MOD_CTRL | MOD_SHIFT, KEY_D));
        assert_eq!(
            spec("Option+Shift+Digit0"),
            combo(MOD_ALT | MOD_SHIFT, 0x1D)
        );
        assert_eq!(spec("Ctrl+Numpad7"), combo(MOD_CTRL, 0x59));
        assert_eq!(spec("Shift+F11"), combo(MOD_SHIFT, 0x67));
        for (text, key) in [
            ("RightOption", KEY_RIGHTALT),
            ("RightAlt", KEY_RIGHTALT),
            ("RightCmd", KEY_RIGHTCMD),
            ("RightSuper", KEY_RIGHTCMD),
            ("RightWin", KEY_RIGHTCMD),
            ("RightCtrl", KEY_RIGHTCTRL),
            ("RightShift", KEY_RIGHTSHIFT),
            ("CapsLock", KEY_CAPSLOCK),
            ("F13", F13),
            ("f20", 0x5A),
            // Every spelling the settings page displays.
            ("OPTION_RIGHT", KEY_RIGHTALT),
            ("ROPT", KEY_RIGHTALT),
            ("CMDRIGHT", KEY_RIGHTCMD),
            ("CMD_RIGHT", KEY_RIGHTCMD),
            ("COMMANDRIGHT", KEY_RIGHTCMD),
            ("COMMAND_RIGHT", KEY_RIGHTCMD),
            ("RCOMMAND", KEY_RIGHTCMD),
            ("META_RIGHT", KEY_RIGHTCMD),
            ("RMETA", KEY_RIGHTCMD),
            ("SUPERRIGHT", KEY_RIGHTCMD),
            ("RSUPER", KEY_RIGHTCMD),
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
            "F0",
            "F21",
            "F24",
            "Escape",
            "Ctrl",
            "LeftCtrl",
            "Alt",
            "Option",
            "LeftOption",
            "Shift",
            "Cmd",
            "LeftCmd",
            "Cmd+Space",
            "Cmd+Tab",
            "Cmd+Q",
            "Cmd+W",
            "Cmd+C",
            "Cmd+V",
            "Cmd+Shift+4",
            "Cmd+Option",
            "Ctrl+Cmd+Q",
            "RightCmd+D",
            "Ctrl+RightCmd",
            "Ctrl+Escape",
            "Ctrl+Alt",
            "Ctrl+Option+D",
            "Ctrl+Alt+F2",
            "Shift+F12",
            "Alt+F4",
            "Alt+Tab",
            "Shift+Space",
            "Ctrl+A",
            "Shift+1",
            "Option+F",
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
    fn errors_are_localized_and_explain_the_problem() {
        let error = |text, locale| validate_shortcut_for(text, locale).unwrap_err();
        assert!(error("Ctrl+A", Locale::Fr).contains("lettres"));
        assert!(error("Ctrl+A", Locale::En).contains("letters"));
        assert!(error("Cmd+Space", Locale::Fr).contains("Commande"));
        assert!(error("Cmd+Space", Locale::En).contains("Command key"));
        for text in ["Ctrl+Option", "Option+Ctrl", "Ctrl+Option+D"] {
            assert!(error(text, Locale::En).contains("VoiceOver"), "{text}");
        }
    }

    // ------------------------------------------------------------- layouts

    /// Characters typed by some keys; the others are unknown.
    fn layout(keys: &[(u16, char)], with_command: &[(u16, char)]) -> KeyLayout {
        KeyLayout::from_characters(|code, command| {
            let keys = if command { with_command } else { keys };
            keys.iter().find(|(key, _)| *key == code).map(|(_, c)| *c)
        })
    }

    #[test]
    fn letters_follow_an_azerty_layout() {
        // The Q key prints "a", ";" prints "m", M prints ",", 1 prints "&".
        let azerty = layout(
            &[(KEY_Q, 'a'), (0x29, 'm'), (LETTERS[12], ','), (0x12, '&')],
            &[],
        );
        assert_eq!(azerty.key(KEY_Q), LETTERS[0]);
        assert_eq!(azerty.key(0x29), LETTERS[12]);
        assert_eq!(azerty.key(LETTERS[12]), KEY_UNKNOWN);
        assert_eq!(azerty.key(0x12), DIGITS[1]);
        assert_eq!(azerty.key(F13), F13);
        assert_eq!(azerty.paste_key, KEY_ANSI_V);
    }

    #[test]
    fn other_scripts_keep_the_physical_position() {
        let russian = layout(&[(KEY_D, 'в')], &[(KEY_ANSI_V, 'v')]);
        assert_eq!(russian.key(KEY_D), KEY_D);
        assert_eq!(russian.paste_key, KEY_ANSI_V);
        assert_eq!(KeyLayout::physical().key(KEY_D), KEY_D);
        assert_eq!(KeyLayout::physical().paste_key, KEY_ANSI_V);
    }

    #[test]
    fn the_paste_key_follows_the_layout_used_with_command() {
        const PERIOD: u16 = 0x2F;
        let dvorak = layout(&[(PERIOD, 'v')], &[(PERIOD, 'v')]);
        assert_eq!(dvorak.paste_key, PERIOD);
        // "Dvorak - QWERTY ⌘" goes back to QWERTY while Command is down.
        let mixed = layout(&[(PERIOD, 'v')], &[(KEY_ANSI_V, 'v')]);
        assert_eq!(mixed.paste_key, KEY_ANSI_V);
        // Without an answer for Command, what the key types is enough.
        assert_eq!(layout(&[(PERIOD, 'V')], &[]).paste_key, PERIOD);
    }

    // ------------------------------------------------------------- modifiers

    #[test]
    fn device_flags_tell_the_sides_apart() {
        let ctrl = CGEventFlags::MaskControl.0;
        let left = Sides(Sides::bit(KEY_LEFTCTRL));
        let right = Sides(Sides::bit(KEY_RIGHTCTRL));
        let none = Sides::default();
        assert_eq!(none.update(ctrl | 0x0001, None), left);
        assert_eq!(none.update(ctrl | 0x2000, None), right);
        // The flags win over the keycode, whatever the order of events.
        assert_eq!(none.update(ctrl | 0x2000, Some(KEY_LEFTCTRL)), right);
        assert_eq!(right.update(0, Some(KEY_RIGHTCTRL)), none);
        // A device flag alone is not a held key.
        assert_eq!(none.update(0x2000, Some(KEY_RIGHTCTRL)), none);
    }

    #[test]
    fn keycodes_tell_the_sides_apart_without_device_flags() {
        let alt = CGEventFlags::MaskAlternate.0;
        let left = Sides(Sides::bit(KEY_LEFTALT));
        let right = Sides(Sides::bit(KEY_RIGHTALT));
        let both = Sides(left.0 | right.0);
        let none = Sides::default();
        assert_eq!(none.update(alt, Some(KEY_RIGHTALT)), right);
        assert_eq!(right.update(alt, Some(KEY_LEFTALT)), both);
        assert_eq!(both.update(alt, Some(KEY_RIGHTALT)), left);
        assert_eq!(both.update(alt, None), both);
        assert_eq!(left.update(0, Some(KEY_LEFTALT)), none);
        assert_eq!(none.update(alt, None), left);
    }

    // -------------------------------------------------------------- machine

    /// A keyboard, the machine, its settings and a manual clock.
    struct Rig {
        machine: MacHookMachine,
        spec: Option<ShortcutSpec>,
        layout: KeyLayout,
        reset_gen: u32,
        escape_armed: bool,
        capture_paused: bool,
        hardware: bool,
        now_ms: u64,
        /// Flags of the modifiers really held.
        flags: u64,
    }

    impl Rig {
        fn new(shortcut: &str) -> Self {
            Self {
                machine: MacHookMachine::default(),
                spec: Some(spec(shortcut)),
                layout: KeyLayout::physical(),
                reset_gen: 0,
                escape_armed: false,
                capture_paused: false,
                hardware: true,
                now_ms: 10_000,
                flags: 0,
            }
        }

        fn send(&mut self, code: u16, action: KeyAction) -> Verdict {
            self.now_ms += 10;
            let key = RawKey {
                code,
                action,
                flags: self.flags,
                hardware: self.hardware,
            };
            let ctx = HookCtx {
                spec: self.spec,
                layout: &self.layout,
                reset_gen: self.reset_gen,
                escape_armed: self.escape_armed,
                capture_paused: self.capture_paused,
                now_ms: self.now_ms,
            };
            self.machine.process(key, &ctx)
        }

        /// Move a modifier as a keyboard does, without telling the machine.
        fn move_modifier(&mut self, code: u16, down: bool) {
            if code == KEY_CAPSLOCK {
                self.flags &= !CGEventFlags::MaskAlphaShift.0;
                if down {
                    self.flags |= CGEventFlags::MaskAlphaShift.0;
                }
                return;
            }
            let pair = MODIFIERS
                .iter()
                .find(|pair| pair.sides.iter().any(|(key, _)| *key == code))
                .expect("a modifier");
            for (key, device_flag) in pair.sides {
                if key == code {
                    self.flags &= !device_flag;
                    if down {
                        self.flags |= device_flag;
                    }
                }
            }
            self.flags &= !pair.flag;
            if pair.sides.iter().any(|(_, flag)| self.flags & flag != 0) {
                self.flags |= pair.flag;
            }
        }

        fn is_modifier(code: u16) -> bool {
            code == KEY_CAPSLOCK || Sides::bit(code) != 0
        }

        fn down(&mut self, code: u16) -> Vec<HookEvent> {
            if Self::is_modifier(code) {
                self.move_modifier(code, true);
                let verdict = self.send(code, KeyAction::Flags);
                assert!(!verdict.swallow, "modifiers always go through");
                verdict.events.into_iter().flatten().collect()
            } else {
                let verdict = self.send(code, KeyAction::Press);
                verdict.events.into_iter().flatten().collect()
            }
        }

        fn up(&mut self, code: u16) -> Vec<HookEvent> {
            let verdict = if Self::is_modifier(code) {
                self.move_modifier(code, false);
                self.send(code, KeyAction::Flags)
            } else {
                self.send(code, KeyAction::Release)
            };
            verdict.events.into_iter().flatten().collect()
        }
    }

    #[test]
    fn chord_works_in_both_orders_and_on_both_sides() {
        for (first, second) in [
            (KEY_LEFTCTRL, KEY_LEFTCMD),
            (KEY_LEFTCMD, KEY_LEFTCTRL),
            (KEY_RIGHTCTRL, KEY_RIGHTCMD),
        ] {
            let mut rig = Rig::new("Ctrl+Cmd");
            assert_eq!(rig.down(first), []);
            assert_eq!(rig.down(second), [Pressed]);
            assert_eq!(rig.up(first), [Released]);
            assert_eq!(rig.up(second), []);
        }
    }

    #[test]
    fn chord_can_be_tapped_again_while_one_key_stays_down() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        for _ in 0..3 {
            assert_eq!(rig.down(KEY_LEFTCMD), [Pressed]);
            assert_eq!(rig.up(KEY_LEFTCMD), [Released]);
        }
    }

    #[test]
    fn chord_needs_exactly_its_modifiers() {
        for extra in [KEY_LEFTSHIFT, KEY_LEFTALT, KEY_RIGHTALT] {
            let mut rig = Rig::new("Ctrl+Cmd");
            for key in [extra, KEY_LEFTCTRL, KEY_LEFTCMD] {
                assert_eq!(rig.down(key), []);
            }
            // Letting the extra one go is not a tap of the chord.
            assert_eq!(rig.up(extra), []);
        }
        // A second Ctrl neither starts nor ends anything.
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        assert_eq!(rig.down(KEY_RIGHTCTRL), []);
        assert_eq!(rig.up(KEY_LEFTCTRL), []);
        assert_eq!(rig.up(KEY_RIGHTCTRL), [Released]);
    }

    #[test]
    fn system_shortcuts_abort_the_nascent_chord_and_go_through() {
        for key in [KEY_F, KEY_Q, KEY_SPACE] {
            let mut rig = Rig::new("Ctrl+Cmd");
            rig.down(KEY_LEFTCTRL);
            rig.down(KEY_LEFTCMD);
            let verdict = rig.send(key, KeyAction::Press);
            assert_eq!(verdict.events, [Some(Aborted), None]);
            assert!(!verdict.swallow);
            assert!(!rig.send(key, KeyAction::Release).swallow);
            assert_eq!(rig.up(KEY_LEFTCMD), []);
            assert_eq!(rig.up(KEY_LEFTCTRL), []);
        }
    }

    #[test]
    fn other_keys_no_longer_abort_an_established_take() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        rig.now_ms += CHORD_ABORT_WINDOW_MS + 1;
        assert_eq!(rig.down(KEY_D), []);
        assert_eq!(rig.up(KEY_D), []);
        assert_eq!(rig.up(KEY_LEFTCMD), [Released]);
    }

    #[test]
    fn right_modifiers_press_and_release() {
        for (name, key, left) in [
            ("RightOption", KEY_RIGHTALT, KEY_LEFTALT),
            ("RightCmd", KEY_RIGHTCMD, KEY_LEFTCMD),
            ("RightCtrl", KEY_RIGHTCTRL, KEY_LEFTCTRL),
            ("RightShift", KEY_RIGHTSHIFT, KEY_LEFTSHIFT),
        ] {
            let mut rig = Rig::new(name);
            assert_eq!(rig.down(left), [], "{name}");
            assert_eq!(rig.down(key), [Pressed], "{name}");
            assert_eq!(rig.up(left), [], "{name}");
            assert_eq!(rig.up(key), [Released], "{name}");
        }
    }

    #[test]
    fn right_modifiers_still_work_as_modifiers() {
        let mut rig = Rig::new("RightOption");
        assert_eq!(rig.down(KEY_RIGHTALT), [Pressed]);
        assert_eq!(rig.down(KEY_C), [Aborted]);
        assert_eq!(rig.up(KEY_C), []);
        assert_eq!(rig.up(KEY_RIGHTALT), []);
    }

    #[test]
    fn caps_lock_follows_its_light() {
        let mut rig = Rig::new("CapsLock");
        assert_eq!(rig.down(KEY_CAPSLOCK), [Pressed]);
        // Typing meanwhile neither aborts nor ends the take.
        assert_eq!(rig.down(KEY_C), []);
        assert_eq!(rig.up(KEY_CAPSLOCK), [Released]);
        // Already on when Sambler starts: turning it off is not a press.
        let mut rig = Rig::new("CapsLock");
        rig.flags = CGEventFlags::MaskAlphaShift.0;
        rig.down(KEY_C);
        assert_eq!(rig.up(KEY_CAPSLOCK), []);
        assert_eq!(rig.down(KEY_CAPSLOCK), [Pressed]);
    }

    #[test]
    fn dedicated_keys_are_swallowed_with_their_repeats() {
        let mut rig = Rig::new("F13");
        let press = rig.send(F13, KeyAction::Press);
        assert_eq!(press.events, [Some(Pressed), None]);
        assert!(press.swallow);
        let repeat = rig.send(F13, KeyAction::Repeat);
        assert_eq!(repeat.events, [None; 2]);
        assert!(repeat.swallow);
        // Dedicated keys have no other meaning: typing does not abort.
        let other = rig.send(KEY_C, KeyAction::Press);
        assert_eq!(other, Verdict::default());
        let release = rig.send(F13, KeyAction::Release);
        assert_eq!(release.events, [Some(Released), None]);
        assert!(release.swallow);
    }

    #[test]
    fn combo_is_swallowed_and_ends_with_its_trigger_or_its_modifiers() {
        let mut rig = Rig::new("Option+Space");
        rig.down(KEY_LEFTALT);
        let press = rig.send(KEY_SPACE, KeyAction::Press);
        assert_eq!(press.events, [Some(Pressed), None]);
        assert!(press.swallow);
        // Option goes first: the space is still hidden until it is released.
        assert_eq!(rig.up(KEY_LEFTALT), [Released]);
        assert!(rig.send(KEY_SPACE, KeyAction::Repeat).swallow);
        let release = rig.send(KEY_SPACE, KeyAction::Release);
        assert_eq!(release.events, [None; 2]);
        assert!(release.swallow);
        // An ordinary space afterwards is untouched.
        assert_eq!(rig.send(KEY_SPACE, KeyAction::Press), Verdict::default());
        assert_eq!(rig.send(KEY_SPACE, KeyAction::Release), Verdict::default());
    }

    #[test]
    fn combo_needs_exactly_its_modifiers() {
        for held in [
            &[][..],
            &[KEY_LEFTALT, KEY_LEFTSHIFT],
            &[KEY_LEFTALT, KEY_LEFTCMD],
        ] {
            let mut rig = Rig::new("Option+Space");
            for &key in held {
                rig.down(key);
            }
            let verdict = rig.send(KEY_SPACE, KeyAction::Press);
            assert_eq!(verdict, Verdict::default(), "{held:?}");
        }
    }

    #[test]
    fn combo_letters_follow_the_layout() {
        let mut rig = Rig::new("Ctrl+Shift+A");
        rig.layout = layout(&[(KEY_Q, 'a'), (LETTERS[0], 'q')], &[]);
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTSHIFT);
        assert_eq!(rig.down(LETTERS[0]), []);
        assert_eq!(rig.down(KEY_Q), [Pressed]);
        // Switching layouts meanwhile does not lose the release.
        rig.layout = KeyLayout::physical();
        assert_eq!(rig.up(KEY_Q), [Released]);
    }

    #[test]
    fn escape_cancels_once_and_only_when_armed() {
        let mut rig = Rig::new("Ctrl+Cmd");
        assert_eq!(rig.send(KEY_ESC, KeyAction::Press), Verdict::default());
        assert_eq!(rig.send(KEY_ESC, KeyAction::Release), Verdict::default());
        rig.escape_armed = true;
        let press = rig.send(KEY_ESC, KeyAction::Press);
        assert_eq!(press.events, [Some(Cancel), None]);
        assert!(press.swallow);
        // The take is over, but the key is hidden until its end.
        rig.escape_armed = false;
        for action in [KeyAction::Repeat, KeyAction::Release] {
            let verdict = rig.send(KEY_ESC, action);
            assert_eq!(verdict.events, [None; 2]);
            assert!(verdict.swallow);
        }
        // Also with no shortcut bound.
        rig.escape_armed = true;
        rig.spec = None;
        assert_eq!(rig.down(KEY_ESC), [Cancel]);
    }

    #[test]
    fn force_quit_always_goes_through_and_escape_still_cancels_a_held_take() {
        for shortcut in ["Ctrl+Cmd", "RightCmd", "RightOption", "Option+Space", "F13"] {
            let mut rig = Rig::new(shortcut);
            rig.escape_armed = true;
            rig.down(KEY_RIGHTCMD);
            rig.down(KEY_RIGHTALT);
            let press = rig.send(KEY_ESC, KeyAction::Press);
            assert!(!press.events.contains(&Some(Cancel)), "{shortcut}");
            assert!(!press.swallow, "{shortcut}");
            assert!(!rig.send(KEY_ESC, KeyAction::Release).swallow, "{shortcut}");
        }
        for modifier in [KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_LEFTALT, KEY_LEFTCMD] {
            let mut rig = Rig::new("F13");
            rig.escape_armed = true;
            rig.down(modifier);
            assert_eq!(rig.send(KEY_ESC, KeyAction::Press), Verdict::default());
        }
        // Hold to talk: the held shortcut itself does not get in the way.
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        rig.escape_armed = true;
        let press = rig.send(KEY_ESC, KeyAction::Press);
        assert_eq!(press.events, [Some(Cancel), None]);
        assert!(press.swallow);
    }

    #[test]
    fn a_click_aborts_a_nascent_chord_only() {
        for (shortcut, keys) in [
            ("Ctrl+Cmd", &[KEY_LEFTCTRL, KEY_LEFTCMD][..]),
            ("RightCmd", &[KEY_RIGHTCMD]),
        ] {
            let press = |rig: &mut Rig| {
                for &key in keys {
                    rig.down(key);
                }
                assert!(rig.machine.active.is_some());
            };
            let mut rig = Rig::new(shortcut);
            press(&mut rig);
            assert_eq!(rig.machine.mouse_down(0, rig.now_ms), Some(Aborted));
            assert_eq!(rig.machine.mouse_down(0, rig.now_ms), None);
            assert_eq!(rig.up(keys[0]), []);

            let mut rig = Rig::new(shortcut);
            press(&mut rig);
            let later = rig.now_ms + CHORD_ABORT_WINDOW_MS + 1;
            assert_eq!(rig.machine.mouse_down(0, later), None);
            assert_eq!(rig.up(keys[0]), [Released]);

            // The controller already ended this one.
            let mut rig = Rig::new(shortcut);
            press(&mut rig);
            assert_eq!(rig.machine.mouse_down(1, rig.now_ms), None);
        }
        let mut rig = Rig::new("F13");
        rig.down(F13);
        assert_eq!(rig.machine.mouse_down(0, rig.now_ms), None);
    }

    #[test]
    fn the_tap_is_only_able_to_block_when_it_has_something_to_hide() {
        use TapPower::{Listen, Swallow};
        for (shortcut, power) in [
            ("Ctrl+Cmd", Listen),
            ("RightOption", Listen),
            ("RightCmd", Listen),
            ("RightCtrl", Listen),
            ("RightShift", Listen),
            ("CapsLock", Listen),
            ("F13", Swallow),
            ("Alt+Space", Swallow),
            ("Ctrl+Shift+F2", Swallow),
        ] {
            let spec = Some(spec(shortcut));
            assert_eq!(TapPower::needed(spec, false, false), power, "{shortcut}");
            assert_eq!(TapPower::needed(spec, true, false), Swallow, "{shortcut}");
            // The release of a hidden Escape, after it was disarmed.
            assert_eq!(TapPower::needed(spec, false, true), Swallow, "{shortcut}");
        }
        assert_eq!(TapPower::needed(None, false, false), Listen);

        let mut keys = KeySet::default();
        assert!(keys.is_empty());
        keys.insert(KEY_ESC);
        keys.insert(F13);
        keys.retain(|key| key == F13);
        assert!(!keys.contains(KEY_ESC) && keys.contains(F13));
        keys.remove(F13);
        assert!(keys.is_empty());
    }

    #[test]
    fn escape_and_modifiers_do_not_abort() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        assert_eq!(rig.down(KEY_ESC), []);
        assert_eq!(rig.down(KEY_LEFTSHIFT), []);
        assert_eq!(rig.up(KEY_LEFTCTRL), [Released]);
    }

    #[test]
    fn capture_never_triggers_nor_hides_anything() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.escape_armed = true;
        rig.capture_paused = true;
        assert_eq!(rig.down(KEY_LEFTCTRL), []);
        assert_eq!(rig.down(KEY_LEFTCMD), []);
        assert_eq!(rig.send(KEY_ESC, KeyAction::Press), Verdict::default());
        // Resumed with the keys still down: only a new tap counts.
        rig.capture_paused = false;
        assert_eq!(rig.up(KEY_LEFTCMD), []);
        assert_eq!(rig.down(KEY_LEFTCMD), [Pressed]);

        let mut rig = Rig::new("F13");
        rig.capture_paused = true;
        assert_eq!(rig.send(F13, KeyAction::Press), Verdict::default());
    }

    #[test]
    fn a_take_held_before_the_capture_still_ends() {
        let mut rig = Rig::new("RightOption");
        assert_eq!(rig.down(KEY_RIGHTALT), [Pressed]);
        rig.capture_paused = true;
        assert_eq!(rig.up(KEY_RIGHTALT), [Released]);
    }

    #[test]
    fn rebinding_keeps_the_pending_release() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        rig.spec = Some(spec("F13"));
        assert_eq!(rig.up(KEY_LEFTCMD), [Released]);
        assert_eq!(rig.down(F13), [Pressed]);
        rig.spec = None;
        assert_eq!(rig.up(F13), [Released]);
        assert_eq!(rig.down(F13), []);
    }

    #[test]
    fn reset_ends_the_take_silently() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        assert_eq!(rig.down(KEY_LEFTCMD), [Pressed]);
        rig.reset_gen += 1;
        // Keys still down when the session locks (Ctrl+Cmd+Q) start nothing.
        assert_eq!(rig.up(KEY_Q), []);
        assert_eq!(rig.up(KEY_LEFTCMD), []);
        assert_eq!(rig.up(KEY_LEFTCTRL), []);
        assert_eq!(rig.down(KEY_LEFTCTRL), []);
        assert_eq!(rig.down(KEY_LEFTCMD), [Pressed]);

        // A hidden key stays hidden until its end.
        let mut rig = Rig::new("F13");
        rig.down(F13);
        rig.reset_gen += 1;
        let release = rig.send(F13, KeyAction::Release);
        assert_eq!(release.events, [None; 2]);
        assert!(release.swallow);
    }

    #[test]
    fn lost_events_are_recovered_by_the_next_key() {
        // The release of the chord was lost.
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        rig.move_modifier(KEY_LEFTCMD, false);
        assert_eq!(rig.down(KEY_D), [Released]);

        // The press of Option was lost.
        let mut rig = Rig::new("Option+Space");
        rig.move_modifier(KEY_LEFTALT, true);
        assert_eq!(rig.down(KEY_SPACE), [Pressed]);

        // The release of F13 was lost: this is a new tap.
        let mut rig = Rig::new("F13");
        assert_eq!(rig.down(F13), [Pressed]);
        assert_eq!(rig.down(F13), [Released, Pressed]);
    }

    #[test]
    fn keys_posted_by_other_applications_do_not_end_a_take() {
        let mut rig = Rig::new("RightOption");
        rig.down(KEY_RIGHTALT);
        rig.now_ms += CHORD_ABORT_WINDOW_MS + 1;
        let held = rig.flags;
        rig.flags = CGEventFlags::MaskCommand.0;
        rig.hardware = false;
        assert_eq!(rig.down(KEY_C), []);
        assert_eq!(rig.down(KEY_C), []);
        assert_eq!(rig.up(KEY_C), []);
        rig.flags = held;
        rig.hardware = true;
        assert_eq!(rig.up(KEY_RIGHTALT), [Released]);
    }

    #[test]
    fn a_take_ends_when_its_keys_are_really_up() {
        let mut rig = Rig::new("Ctrl+Cmd");
        rig.down(KEY_LEFTCTRL);
        rig.down(KEY_LEFTCMD);
        assert!(!rig.machine.wants_reconcile(rig.now_ms));
        assert!(
            rig.machine
                .wants_reconcile(rig.now_ms + RECONCILE_AFTER_MS + 1)
        );
        assert_eq!(rig.machine.reconcile_flags(rig.flags), None);
        assert_eq!(rig.machine.reconcile_flags(0), Some(Released));
        assert_eq!(rig.machine.reconcile_flags(0), None);

        let mut rig = Rig::new("F13");
        rig.down(F13);
        assert_eq!(rig.machine.reconcile_flags(0), None);
        assert_eq!(rig.machine.reconcile_key(|_| true), None);
        assert_eq!(rig.machine.reconcile_key(|_| false), Some(Released));

        let mut rig = Rig::new("F13");
        rig.down(F13);
        assert_eq!(rig.machine.abandon(), Some(Released));
        assert_eq!(rig.machine.abandon(), None);
    }

    #[test]
    fn unusual_keycodes_are_harmless() {
        let mut rig = Rig::new("Ctrl+Cmd");
        for code in [0xB3, 0xFF, 0x100, u16::MAX] {
            assert_eq!(rig.send(code, KeyAction::Press), Verdict::default());
            assert_eq!(rig.send(code, KeyAction::Release), Verdict::default());
        }
    }

    // ----------------------------------------------------------------- hook

    #[test]
    fn hook_starts_and_stops_with_or_without_permission() {
        let hook = MacKeyboardHook::start("Ctrl+Cmd", |_| (), || (), || ()).expect("hook starts");
        assert!(hook.rebind_for("Alt+Space", Locale::En).is_ok());
        assert!(hook.rebind_for("Ctrl+A", Locale::En).is_err());
        assert_eq!(hook.shared.spec(), Some(spec("Alt+Space")));
        hook.unbind();
        assert_eq!(hook.shared.spec(), None);
        hook.ensure_started();
        thread::sleep(Duration::from_millis(300));
        if !accessibility_trusted() {
            assert!(!hook.is_active());
        }
        let started = Instant::now();
        drop(hook);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(MacKeyboardHook::start("Ctrl+A", |_| (), || (), || ()).is_err());
        drop(MacKeyboardHook::start_unbound(|_| (), || (), || ()).expect("hook starts"));
    }

    #[test]
    fn callbacks_run_in_order_and_survive_a_panic() {
        let (tx, rx) = mpsc::channel();
        let (key, cancel, abort) = (tx.clone(), tx.clone(), tx);
        let hook = MacKeyboardHook::start_unbound(
            move |edge| {
                key.send(edge == KeyEdge::Pressed).unwrap();
                assert!(edge == KeyEdge::Pressed, "expected by this test");
            },
            move || cancel.send(true).unwrap(),
            move || abort.send(false).unwrap(),
        )
        .expect("hook starts");
        hook.shared.emit([Pressed, Released, Cancel, Aborted]);
        drop(hook);
        assert_eq!(rx.iter().collect::<Vec<_>>(), [true, false, true, false]);
    }
}
