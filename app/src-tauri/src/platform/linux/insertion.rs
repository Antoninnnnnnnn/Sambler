//! Linux text inserter (X11 XTest, Wayland uinput/ydotool/wtype, clipboard fallback).
//!
//! Privacy rules:
//! - Dictated text is NEVER logged, printed, or passed as a CLI argument.
//! - External keystroke fallbacks (`ydotool`, `wtype`) only ever emit the static
//!   `Ctrl+V` / `Ctrl+Shift+V` chord while text travels solely via `LinuxClipboard`.

use super::{
    LinuxClipboard, LinuxTargetProbe,
    clipboard::{ClipboardSnapshot, TransientGuard},
    insertion_method,
    target::{self, resolve_display_server},
};
use crate::{
    ipc::DisplayServer,
    ports::{Clipboard as _, InsertOutcome, Inserter, NotWrittenReason, TargetProbe, TargetToken},
    settings::InsertionMethod,
};
use evdev::{AttributeSet, Device, KeyCode, KeyEvent, uinput::VirtualDevice};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection as X11Connection,
    protocol::{
        xproto::{ConnectionExt as XProtoExt, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, Keysym},
        xtest::ConnectionExt as XTestExt,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as X11WrapperExt,
};
use zeroize::Zeroizing;

const MAX_PASTE_BYTES: usize = 256 * 1024;
const MAX_TYPING_CHARS: usize = 4096;
const MODIFIER_WAIT_MAX: Duration = Duration::from_millis(800);
const MODIFIER_POLL: Duration = Duration::from_millis(10);
const WAYLAND_MODIFIER_POLL: Duration = Duration::from_millis(15);
const X11_POST_PASTE_SETTLE: Duration = Duration::from_millis(120);
const X11_SERVED_WAIT_CAP: Duration = Duration::from_millis(1500);
const X11_SERVED_POLL: Duration = Duration::from_millis(25);
const X11_SERVED_GRACE: Duration = Duration::from_millis(250);
const X11_UNSERVED_MIN_WAIT: Duration = Duration::from_millis(600);
const WAYLAND_PRE_PASTE_SETTLE: Duration = Duration::from_millis(25);
const WAYLAND_POST_PASTE_SETTLE: Duration = Duration::from_millis(100);
const WAYLAND_DEFERRED_RESTORE_DELAY: Duration = Duration::from_millis(650);
const UINPUT_DISCOVERY_WAIT: Duration = Duration::from_millis(250);
const HELPER_CMD_TIMEOUT: Duration = Duration::from_millis(1500);
const UINPUT_DEVICE_NAME: &str = "Sambler Virtual Keyboard";

const WAYLAND_BLOCKED_MODIFIERS: &[KeyCode] = &[
    KeyCode::KEY_LEFTSHIFT,
    KeyCode::KEY_RIGHTSHIFT,
    KeyCode::KEY_LEFTALT,
    KeyCode::KEY_RIGHTALT,
    KeyCode::KEY_LEFTMETA,
    KeyCode::KEY_RIGHTMETA,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteEmitError {
    /// Failed before `V` press was emitted; nothing was pasted.
    BeforePaste,
    /// Failed after `V` press was already emitted; never retry via a fallback.
    AfterPaste,
}

// Standard X11 keysyms (from X11/keysymdef.h).
const XK_SHIFT_L: Keysym = 0xffe1;
const XK_SHIFT_R: Keysym = 0xffe2;
const XK_CONTROL_L: Keysym = 0xffe3;
const XK_CONTROL_R: Keysym = 0xffe4;
const XK_ALT_L: Keysym = 0xffe9;
const XK_ALT_R: Keysym = 0xffea;
const XK_SUPER_L: Keysym = 0xffeb;
const XK_SUPER_R: Keysym = 0xffec;
const XK_ISO_LEVEL3_SHIFT: Keysym = 0xfe03;
const XK_V_LOWER: Keysym = 0x0076;
const XK_V_UPPER: Keysym = 0x0056;

pub struct LinuxInserter {
    clipboard: Arc<LinuxClipboard>,
    target: Arc<LinuxTargetProbe>,
    uinput_device: Mutex<Option<VirtualDevice>>,
}

impl LinuxInserter {
    pub fn new(clipboard: Arc<LinuxClipboard>, target: Arc<LinuxTargetProbe>) -> Self {
        Self {
            clipboard,
            target,
            uinput_device: Mutex::new(None),
        }
    }

    fn cleanup_clipboard_now(&self, snapshot: Option<ClipboardSnapshot>, guard: &TransientGuard) {
        match snapshot {
            Some(snap) => self.clipboard.restore_if_still_owner(snap, guard),
            None => self.clipboard.clear_if_still_owner(guard),
        }
    }

    fn insert_x11(&self, token: &TargetToken, text: &str, is_terminal: bool) -> InsertOutcome {
        if !target::is_write_allowed(token) {
            return not_written(NotWrittenReason::TargetChanged);
        }
        let Ok((conn, screen_num)) = x11rb::connect(None) else {
            return not_written(NotWrittenReason::Refused);
        };
        let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
            return not_written(NotWrittenReason::Refused);
        };
        if conn
            .xtest_get_version(2, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_none()
        {
            return not_written(NotWrittenReason::Refused);
        }

        let Some(keymap) = X11Keymap::load(&conn) else {
            return not_written(NotWrittenReason::Refused);
        };

        // Respect the user's Typing preference on X11 when every character maps
        // cleanly to the active X11 keyboard layout; fall back to private paste
        // for characters not directly on the layout (or reject newlines/tabs).
        if insertion_method() == InsertionMethod::Typing {
            if text.contains('\n') || text.contains('\r') || text.contains('\t') {
                return not_written(NotWrittenReason::Unsupported);
            }
            if text.chars().count() > MAX_TYPING_CHARS {
                return not_written(NotWrittenReason::Unsupported);
            }
            if let Some(strokes) = keymap.plan_typing(text) {
                return self.insert_x11_typed(&conn, root, token, &keymap, &strokes);
            }
        }

        let Some(ctrl_kc) = keymap.first_keycode(&[XK_CONTROL_L, XK_CONTROL_R]) else {
            return not_written(NotWrittenReason::Refused);
        };
        let Some(v_kc) = keymap.first_keycode(&[XK_V_LOWER, XK_V_UPPER]) else {
            return not_written(NotWrittenReason::Refused);
        };
        let shift_kc = if is_terminal {
            let Some(kc) = keymap.first_keycode(&[XK_SHIFT_L, XK_SHIFT_R]) else {
                return not_written(NotWrittenReason::Refused);
            };
            Some(kc)
        } else {
            None
        };

        // Wait bounded <= 800 ms for physical Super/Alt/Shift modifiers to be
        // released (Ctrl is allowed on paste since Ctrl+V uses Ctrl).
        if let Err(reason) = wait_x11_modifiers(&conn, &keymap, false, || {
            target::is_write_allowed(token) && self.target.revalidate(token).is_ok()
        }) {
            return not_written(reason);
        }

        // Revalidate target & cancel/lock gate after modifier wait.
        if !target::is_write_allowed(token)
            || self.target.revalidate(token).is_err()
            || target::token_x11_window(token).is_none()
        {
            return not_written(NotWrittenReason::TargetChanged);
        }

        let snapshot = self.clipboard.snapshot();
        let Ok(clip_guard) = self.clipboard.write_transient_guarded(text) else {
            return not_written(NotWrittenReason::Refused);
        };

        // Revalidate focus & cancel/lock gate immediately before emitting the
        // paste chord (after snapshot + clipboard write).
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            self.cleanup_clipboard_now(snapshot, &clip_guard);
            return not_written(NotWrittenReason::TargetChanged);
        }

        let ctrl_already_held = query_x11_keys(&conn)
            .is_some_and(|keys| keymap.any_pressed(&keys, &[XK_CONTROL_L, XK_CONTROL_R]));
        let served_before = self.clipboard.x11_served_count();

        match send_x11_paste_chord(&conn, root, ctrl_kc, shift_kc, v_kc, ctrl_already_held) {
            Ok(()) => {
                thread::sleep(X11_POST_PASTE_SETTLE);
                spawn_x11_deferred_cleanup(
                    self.clipboard.clone(),
                    snapshot,
                    clip_guard,
                    served_before,
                );
                InsertOutcome::Delivered
            }
            Err(PasteEmitError::BeforePaste) => {
                self.cleanup_clipboard_now(snapshot, &clip_guard);
                not_written(NotWrittenReason::Refused)
            }
            Err(PasteEmitError::AfterPaste) => {
                thread::sleep(X11_POST_PASTE_SETTLE);
                spawn_x11_deferred_cleanup(
                    self.clipboard.clone(),
                    snapshot,
                    clip_guard,
                    served_before,
                );
                InsertOutcome::Partial
            }
        }
    }

    fn insert_x11_typed(
        &self,
        conn: &RustConnection,
        root: u32,
        token: &TargetToken,
        keymap: &X11Keymap,
        strokes: &[(u8, bool)],
    ) -> InsertOutcome {
        if let Err(reason) = wait_x11_modifiers(conn, keymap, true, || {
            target::is_write_allowed(token) && self.target.revalidate(token).is_ok()
        }) {
            return not_written(reason);
        }
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            return not_written(NotWrittenReason::TargetChanged);
        }

        let shift_kc = keymap.first_keycode(&[XK_SHIFT_L, XK_SHIFT_R]);
        for (idx, &(kc, needs_shift)) in strokes.iter().enumerate() {
            if !target::is_write_allowed(token) {
                return if idx == 0 {
                    not_written(NotWrittenReason::TargetChanged)
                } else {
                    InsertOutcome::Partial
                };
            }
            if idx > 0 && idx % 16 == 0 && self.target.revalidate(token).is_err() {
                return InsertOutcome::Partial;
            }
            if needs_shift {
                let Some(skc) = shift_kc else {
                    return if idx == 0 {
                        not_written(NotWrittenReason::Refused)
                    } else {
                        InsertOutcome::Partial
                    };
                };
                if xtest_key(conn, root, KEY_PRESS_EVENT, skc).is_err() {
                    return if idx == 0 {
                        not_written(NotWrittenReason::Refused)
                    } else {
                        InsertOutcome::Partial
                    };
                }
            }
            let pressed = xtest_key(conn, root, KEY_PRESS_EVENT, kc).is_ok()
                && xtest_key(conn, root, KEY_RELEASE_EVENT, kc).is_ok();
            if needs_shift && let Some(skc) = shift_kc {
                let _ = xtest_key(conn, root, KEY_RELEASE_EVENT, skc);
            }
            if !pressed || conn.flush().is_err() {
                let _ = conn.flush();
                return if idx == 0 {
                    not_written(NotWrittenReason::Refused)
                } else {
                    InsertOutcome::Partial
                };
            }
            thread::sleep(Duration::from_millis(2));
        }
        let _ = conn.sync();
        InsertOutcome::Delivered
    }

    fn insert_wayland(&self, token: &TargetToken, text: &str, is_terminal: bool) -> InsertOutcome {
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            return not_written(NotWrittenReason::TargetChanged);
        }

        // Strategy 2A — Primary: pure-Rust `/dev/uinput` virtual keyboard.
        if let Some(outcome) = self.try_wayland_uinput_paste(token, text, is_terminal) {
            return outcome;
        }

        // Strategy 2B — Secondary fallback: `ydotool` (when daemon socket is running)
        // or `wtype` (on wlroots compositors). Text travels exclusively via private
        // clipboard; CLI args contain only the static Ctrl+V / Ctrl+Shift+V chord.
        if let Some(outcome) = self.try_wayland_helper_paste(token, text, is_terminal) {
            return outcome;
        }

        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            return not_written(NotWrittenReason::TargetChanged);
        }

        // Strategy 3 — ClipboardFallback: copy privately and let the user press Ctrl+V.
        match self.clipboard.copy_private(text) {
            Ok(()) => InsertOutcome::CopiedToClipboard,
            Err(_) => not_written(NotWrittenReason::Refused),
        }
    }

    fn try_wayland_uinput_paste(
        &self,
        token: &TargetToken,
        text: &str,
        is_terminal: bool,
    ) -> Option<InsertOutcome> {
        let mut guard = self.uinput_device.lock().ok()?;
        if guard.is_none() {
            let dev = create_uinput_keyboard().ok()?;
            // Wait once for the Wayland compositor (udev/libinput) to register
            // the new virtual keyboard device on the active seat.
            thread::sleep(UINPUT_DISCOVERY_WAIT);
            *guard = Some(dev);
        }

        if let Err(reason) = wait_wayland_modifiers(token) {
            return Some(not_written(reason));
        }
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            return Some(not_written(NotWrittenReason::TargetChanged));
        }

        let snapshot = self.clipboard.snapshot();
        let Ok(clip_guard) = self.clipboard.write_transient_guarded(text) else {
            return Some(not_written(NotWrittenReason::Refused));
        };
        thread::sleep(WAYLAND_PRE_PASTE_SETTLE);

        // Revalidate focus & cancel/lock gate immediately before firing paste.
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            self.cleanup_clipboard_now(snapshot, &clip_guard);
            return Some(not_written(NotWrittenReason::TargetChanged));
        }

        let emit_result = guard
            .as_mut()
            .expect("uinput device initialized above")
            .emit_paste_chord(is_terminal);

        match emit_result {
            Ok(()) => {
                drop(guard);
                thread::sleep(WAYLAND_POST_PASTE_SETTLE);
                spawn_wayland_deferred_cleanup(self.clipboard.clone(), snapshot, clip_guard);
                Some(InsertOutcome::Delivered)
            }
            Err(PasteEmitError::BeforePaste) => {
                // Reset broken uinput handle so a future call can recreate or fall back.
                *guard = None;
                drop(guard);
                self.cleanup_clipboard_now(snapshot, &clip_guard);
                None
            }
            Err(PasteEmitError::AfterPaste) => {
                // `KEY_V` press was already emitted: NEVER fall through to
                // `ydotool`/`wtype` and risk double-pasting!
                *guard = None;
                drop(guard);
                thread::sleep(WAYLAND_POST_PASTE_SETTLE);
                spawn_wayland_deferred_cleanup(self.clipboard.clone(), snapshot, clip_guard);
                Some(InsertOutcome::Partial)
            }
        }
    }

    fn try_wayland_helper_paste(
        &self,
        token: &TargetToken,
        text: &str,
        is_terminal: bool,
    ) -> Option<InsertOutcome> {
        let helper = detect_wayland_keystroke_helper()?;
        if let Err(reason) = wait_wayland_modifiers(token) {
            return Some(not_written(reason));
        }
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            return Some(not_written(NotWrittenReason::TargetChanged));
        }

        let snapshot = self.clipboard.snapshot();
        let Ok(clip_guard) = self.clipboard.write_transient_guarded(text) else {
            return Some(not_written(NotWrittenReason::Refused));
        };
        thread::sleep(WAYLAND_PRE_PASTE_SETTLE);

        // Revalidate focus & cancel/lock gate immediately before firing paste.
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            self.cleanup_clipboard_now(snapshot, &clip_guard);
            return Some(not_written(NotWrittenReason::TargetChanged));
        }

        if run_wayland_paste_helper(helper, is_terminal) {
            thread::sleep(WAYLAND_POST_PASTE_SETTLE);
            spawn_wayland_deferred_cleanup(self.clipboard.clone(), snapshot, clip_guard);
            Some(InsertOutcome::Delivered)
        } else {
            // Helper exited non-zero (e.g. wtype on a compositor without
            // zwp_virtual_keyboard_v1). Restore/clear clipboard and fall through
            // to Strategy 3 (`CopiedToClipboard`).
            self.cleanup_clipboard_now(snapshot, &clip_guard);
            None
        }
    }
}

impl Inserter for LinuxInserter {
    fn insert_once(&self, token: &TargetToken, text: &str) -> InsertOutcome {
        let Some(normalized) = normalize_text_for_linux(text) else {
            return not_written(NotWrittenReason::Unsupported);
        };
        if !target::is_write_allowed(token) || self.target.revalidate(token).is_err() {
            return not_written(NotWrittenReason::TargetChanged);
        }

        let is_terminal = target::token_is_terminal(token);
        let server = match target::token_display_server(token) {
            DisplayServer::Unknown => resolve_display_server(),
            other => other,
        };

        match server {
            DisplayServer::X11 => self.insert_x11(token, normalized.as_str(), is_terminal),
            DisplayServer::Wayland => self.insert_wayland(token, normalized.as_str(), is_terminal),
            DisplayServer::Unknown | DisplayServer::Windows => {
                // Unknown headless/fallback session: try private clipboard copy.
                match self.clipboard.copy_private(normalized.as_str()) {
                    Ok(()) => InsertOutcome::CopiedToClipboard,
                    Err(_) => not_written(NotWrittenReason::Refused),
                }
            }
        }
    }
}

fn not_written(reason: NotWrittenReason) -> InsertOutcome {
    InsertOutcome::NotWritten { reason }
}

fn spawn_x11_deferred_cleanup(
    clipboard: Arc<LinuxClipboard>,
    snapshot: Option<ClipboardSnapshot>,
    guard: TransientGuard,
    served_before: u64,
) {
    let _ = thread::Builder::new()
        .name("sambler-clip-restore".into())
        .spawn(move || {
            let start = Instant::now();
            let deadline = start + X11_SERVED_WAIT_CAP;
            let mut served = false;
            while Instant::now() < deadline {
                if !clipboard.is_still_owner(&guard) {
                    return;
                }
                if clipboard.x11_served_count() > served_before {
                    served = true;
                    break;
                }
                thread::sleep(X11_SERVED_POLL);
            }
            if served {
                thread::sleep(X11_SERVED_GRACE);
            } else {
                let remaining = X11_UNSERVED_MIN_WAIT.saturating_sub(start.elapsed());
                if !remaining.is_zero() {
                    thread::sleep(remaining);
                }
            }
            match snapshot {
                Some(snap) => clipboard.restore_if_still_owner(snap, &guard),
                None => clipboard.clear_if_still_owner(&guard),
            }
        });
}

fn spawn_wayland_deferred_cleanup(
    clipboard: Arc<LinuxClipboard>,
    snapshot: Option<ClipboardSnapshot>,
    guard: TransientGuard,
) {
    let _ = thread::Builder::new()
        .name("sambler-clip-restore".into())
        .spawn(move || {
            thread::sleep(WAYLAND_DEFERRED_RESTORE_DELAY);
            match snapshot {
                Some(snap) => clipboard.restore_if_still_owner(snap, &guard),
                None => clipboard.clear_if_still_owner(&guard),
            }
        });
}

/// Validate and normalize line endings to `\n` for Linux paste/typing.
fn normalize_text_for_linux(text: &str) -> Option<Zeroizing<String>> {
    if text.is_empty() || text.len() > MAX_PASTE_BYTES {
        return None;
    }
    let mut out = Zeroizing::new(String::with_capacity(text.len()));
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            ch if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') => return None,
            ch => out.push(ch),
        }
    }
    Some(out)
}

// ---------------------------------------------------------------- X11 XTest helpers

struct X11Keymap {
    min_keycode: u8,
    keysyms_per_keycode: usize,
    keysyms: Vec<Keysym>,
}

impl X11Keymap {
    fn load(conn: &RustConnection) -> Option<Self> {
        let setup = conn.setup();
        let min_kc = setup.min_keycode;
        let max_kc = setup.max_keycode;
        if max_kc < min_kc {
            return None;
        }
        let count = max_kc - min_kc + 1;
        let reply = conn
            .get_keyboard_mapping(min_kc, count)
            .ok()?
            .reply()
            .ok()?;
        let per = usize::from(reply.keysyms_per_keycode);
        if per == 0 {
            return None;
        }
        Some(Self {
            min_keycode: min_kc,
            keysyms_per_keycode: per,
            keysyms: reply.keysyms,
        })
    }

    fn keycodes_for_keysym(&self, target: Keysym) -> Vec<u8> {
        let mut out = Vec::new();
        for (idx, chunk) in self
            .keysyms
            .chunks_exact(self.keysyms_per_keycode)
            .enumerate()
        {
            if chunk.iter().take(4).any(|&ks| ks == target)
                && let Ok(offset) = u8::try_from(idx)
                && let Some(kc) = self.min_keycode.checked_add(offset)
            {
                out.push(kc);
            }
        }
        out
    }

    fn first_keycode(&self, candidates: &[Keysym]) -> Option<u8> {
        for &sym in candidates {
            if let Some(kc) = self.keycodes_for_keysym(sym).into_iter().next() {
                return Some(kc);
            }
        }
        None
    }

    fn any_pressed(&self, keymap: &[u8; 32], candidates: &[Keysym]) -> bool {
        candidates.iter().any(|&sym| {
            self.keycodes_for_keysym(sym)
                .into_iter()
                .any(|kc| keycode_is_pressed(keymap, kc))
        })
    }

    /// Map printable characters to `(keycode, needs_shift)` if all exist on
    /// level 0 (unshifted) or level 1 (shifted) of the active X11 keymap.
    fn plan_typing(&self, text: &str) -> Option<Vec<(u8, bool)>> {
        let mut strokes = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let sym = char_to_x11_keysym(ch)?;
            let mut found = None;
            for (idx, chunk) in self
                .keysyms
                .chunks_exact(self.keysyms_per_keycode)
                .enumerate()
            {
                let Ok(offset) = u8::try_from(idx) else {
                    break;
                };
                let Some(kc) = self.min_keycode.checked_add(offset) else {
                    break;
                };
                if chunk.first().copied() == Some(sym) {
                    found = Some((kc, false));
                    break;
                }
                if chunk.get(1).copied() == Some(sym) {
                    found = Some((kc, true));
                    break;
                }
            }
            strokes.push(found?);
        }
        Some(strokes)
    }
}

fn char_to_x11_keysym(ch: char) -> Option<Keysym> {
    let cp = ch as u32;
    if (0x0020..=0x007e).contains(&cp) || (0x00a0..=0x00ff).contains(&cp) {
        Some(cp)
    } else if cp > 0x00ff && cp <= 0x10ffff {
        Some(0x0100_0000 | cp)
    } else {
        None
    }
}

fn keycode_is_pressed(keys: &[u8; 32], keycode: u8) -> bool {
    let byte = usize::from(keycode / 8);
    let bit = keycode % 8;
    (keys[byte] & (1u8 << bit)) != 0
}

fn query_x11_keys(conn: &RustConnection) -> Option<[u8; 32]> {
    conn.query_keymap().ok()?.reply().ok().map(|r| r.keys)
}

fn wait_x11_modifiers(
    conn: &RustConnection,
    keymap: &X11Keymap,
    include_ctrl: bool,
    mut keep_going: impl FnMut() -> bool,
) -> Result<(), NotWrittenReason> {
    let blocked: &[Keysym] = if include_ctrl {
        &[
            XK_CONTROL_L,
            XK_CONTROL_R,
            XK_SHIFT_L,
            XK_SHIFT_R,
            XK_ALT_L,
            XK_ALT_R,
            XK_SUPER_L,
            XK_SUPER_R,
            XK_ISO_LEVEL3_SHIFT,
        ]
    } else {
        &[
            XK_SHIFT_L,
            XK_SHIFT_R,
            XK_ALT_L,
            XK_ALT_R,
            XK_SUPER_L,
            XK_SUPER_R,
            XK_ISO_LEVEL3_SHIFT,
        ]
    };

    let deadline = Instant::now() + MODIFIER_WAIT_MAX;
    loop {
        let Some(keys) = query_x11_keys(conn) else {
            return Ok(());
        };
        if !keymap.any_pressed(&keys, blocked) {
            return Ok(());
        }
        if !keep_going() {
            return Err(NotWrittenReason::TargetChanged);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(NotWrittenReason::ModifiersHeld);
        }
        thread::sleep(remaining.min(MODIFIER_POLL));
    }
}

fn xtest_key(conn: &RustConnection, root: u32, event_type: u8, keycode: u8) -> Result<(), ()> {
    conn.xtest_fake_input(event_type, keycode, x11rb::CURRENT_TIME, root, 0, 0, 0)
        .map_err(|_| ())?;
    Ok(())
}

fn send_x11_paste_chord(
    conn: &RustConnection,
    root: u32,
    ctrl_kc: u8,
    shift_kc: Option<u8>,
    v_kc: u8,
    ctrl_already_held: bool,
) -> Result<(), PasteEmitError> {
    let mut ctrl_pressed = false;
    let mut shift_pressed = false;

    if !ctrl_already_held {
        if xtest_key(conn, root, KEY_PRESS_EVENT, ctrl_kc).is_err() {
            return Err(PasteEmitError::BeforePaste);
        }
        ctrl_pressed = true;
    }
    if let Some(skc) = shift_kc {
        if xtest_key(conn, root, KEY_PRESS_EVENT, skc).is_err() {
            if ctrl_pressed {
                let _ = xtest_key(conn, root, KEY_RELEASE_EVENT, ctrl_kc);
                let _ = conn.flush();
            }
            return Err(PasteEmitError::BeforePaste);
        }
        shift_pressed = true;
    }
    if xtest_key(conn, root, KEY_PRESS_EVENT, v_kc).is_err() {
        if let Some(skc) = shift_kc
            && shift_pressed
        {
            let _ = xtest_key(conn, root, KEY_RELEASE_EVENT, skc);
        }
        if ctrl_pressed {
            let _ = xtest_key(conn, root, KEY_RELEASE_EVENT, ctrl_kc);
        }
        let _ = conn.flush();
        return Err(PasteEmitError::BeforePaste);
    }

    let mut failed = conn.flush().is_err();
    thread::sleep(Duration::from_millis(10));

    if xtest_key(conn, root, KEY_RELEASE_EVENT, v_kc).is_err() {
        failed = true;
    }
    if let Some(skc) = shift_kc
        && shift_pressed
        && xtest_key(conn, root, KEY_RELEASE_EVENT, skc).is_err()
    {
        failed = true;
    }
    if ctrl_pressed && xtest_key(conn, root, KEY_RELEASE_EVENT, ctrl_kc).is_err() {
        failed = true;
    }
    if conn.flush().is_err() || conn.sync().is_err() {
        failed = true;
    }

    if failed {
        Err(PasteEmitError::AfterPaste)
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- Wayland uinput & helpers

fn open_evdev_keyboards() -> Vec<Device> {
    evdev::enumerate()
        .filter_map(|(_path, dev)| {
            if dev.name() == Some(UINPUT_DEVICE_NAME) {
                return None;
            }
            let keys = dev.supported_keys()?;
            if WAYLAND_BLOCKED_MODIFIERS.iter().any(|&k| keys.contains(k)) {
                Some(dev)
            } else {
                None
            }
        })
        .collect()
}

fn any_wayland_modifier_held(devices: &[Device]) -> bool {
    devices.iter().any(|dev| {
        dev.get_key_state()
            .is_ok_and(|state| WAYLAND_BLOCKED_MODIFIERS.iter().any(|&k| state.contains(k)))
    })
}

fn wait_wayland_modifiers(token: &TargetToken) -> Result<(), NotWrittenReason> {
    if !target::is_write_allowed(token) {
        return Err(NotWrittenReason::TargetChanged);
    }
    let devices = open_evdev_keyboards();
    if devices.is_empty() {
        return Ok(());
    }
    let deadline = Instant::now() + MODIFIER_WAIT_MAX;
    loop {
        if !target::is_write_allowed(token) {
            return Err(NotWrittenReason::TargetChanged);
        }
        if !any_wayland_modifier_held(&devices) {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(NotWrittenReason::ModifiersHeld);
        }
        thread::sleep(remaining.min(WAYLAND_MODIFIER_POLL));
    }
}

fn create_uinput_keyboard() -> std::io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    keys.insert(KeyCode::KEY_LEFTCTRL);
    keys.insert(KeyCode::KEY_LEFTSHIFT);
    keys.insert(KeyCode::KEY_V);
    VirtualDevice::builder()?
        .name(UINPUT_DEVICE_NAME)
        .with_keys(&keys)?
        .build()
}

trait VirtualDevicePasteExt {
    fn emit_paste_chord(&mut self, is_terminal: bool) -> Result<(), PasteEmitError>;
}

impl VirtualDevicePasteExt for VirtualDevice {
    fn emit_paste_chord(&mut self, is_terminal: bool) -> Result<(), PasteEmitError> {
        let press = |code: KeyCode| *KeyEvent::new(code, 1);
        let release = |code: KeyCode| *KeyEvent::new(code, 0);

        if self.emit(&[press(KeyCode::KEY_LEFTCTRL)]).is_err() {
            return Err(PasteEmitError::BeforePaste);
        }
        if is_terminal && self.emit(&[press(KeyCode::KEY_LEFTSHIFT)]).is_err() {
            let _ = self.emit(&[release(KeyCode::KEY_LEFTCTRL)]);
            return Err(PasteEmitError::BeforePaste);
        }
        thread::sleep(Duration::from_millis(8));
        if self.emit(&[press(KeyCode::KEY_V)]).is_err() {
            if is_terminal {
                let _ = self.emit(&[release(KeyCode::KEY_LEFTSHIFT)]);
            }
            let _ = self.emit(&[release(KeyCode::KEY_LEFTCTRL)]);
            return Err(PasteEmitError::BeforePaste);
        }
        thread::sleep(Duration::from_millis(12));

        let mut failed = false;
        if self.emit(&[release(KeyCode::KEY_V)]).is_err() {
            failed = true;
        }
        if is_terminal && self.emit(&[release(KeyCode::KEY_LEFTSHIFT)]).is_err() {
            failed = true;
        }
        if self.emit(&[release(KeyCode::KEY_LEFTCTRL)]).is_err() {
            failed = true;
        }
        if failed {
            Err(PasteEmitError::AfterPaste)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaylandHelper {
    Ydotool,
    Wtype,
}

fn detect_wayland_keystroke_helper() -> Option<WaylandHelper> {
    if has_ydotool_daemon() && find_in_path("ydotool").is_some() {
        return Some(WaylandHelper::Ydotool);
    }
    if find_in_path("wtype").is_some() {
        return Some(WaylandHelper::Wtype);
    }
    None
}

fn has_ydotool_daemon() -> bool {
    if let Some(sock) = std::env::var_os("YDOTOOL_SOCKET")
        && !sock.is_empty()
        && PathBuf::from(sock).exists()
    {
        return true;
    }
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        && PathBuf::from(runtime).join(".ydotool_socket").exists()
    {
        return true;
    }
    PathBuf::from("/tmp/.ydotool_socket").exists()
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn wayland_helper_args(
    helper: WaylandHelper,
    is_terminal: bool,
) -> (&'static str, &'static [&'static str]) {
    match (helper, is_terminal) {
        // Linux evdev keycodes: 29 = KEY_LEFTCTRL, 42 = KEY_LEFTSHIFT, 47 = KEY_V.
        (WaylandHelper::Ydotool, false) => ("ydotool", &["key", "29:1", "47:1", "47:0", "29:0"]),
        (WaylandHelper::Ydotool, true) => (
            "ydotool",
            &["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"],
        ),
        (WaylandHelper::Wtype, false) => ("wtype", &["-M", "ctrl", "-k", "v", "-m", "ctrl"]),
        (WaylandHelper::Wtype, true) => (
            "wtype",
            &[
                "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl",
            ],
        ),
    }
}

fn run_wayland_paste_helper(helper: WaylandHelper, is_terminal: bool) -> bool {
    let (bin, args) = wayland_helper_args(helper, is_terminal);
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };

    let deadline = Instant::now() + HELPER_CMD_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_line_endings_and_rejects_control_characters() {
        assert_eq!(
            normalize_text_for_linux("hello\r\nworld\rline\t2")
                .as_ref()
                .map(|s| s.as_str()),
            Some("hello\nworld\nline\t2")
        );
        for rejected in ["", "a\0b", "a\u{1b}b", "a\u{2028}b", "a\u{2029}b"] {
            assert!(
                normalize_text_for_linux(rejected).is_none(),
                "expected rejection for control text"
            );
        }
    }

    #[test]
    fn helper_commands_emit_only_static_paste_chords() {
        let (bin, args) = wayland_helper_args(WaylandHelper::Ydotool, false);
        assert_eq!(bin, "ydotool");
        assert_eq!(args, &["key", "29:1", "47:1", "47:0", "29:0"]);

        let (bin, args) = wayland_helper_args(WaylandHelper::Ydotool, true);
        assert_eq!(bin, "ydotool");
        assert_eq!(
            args,
            &["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"]
        );

        let (bin, args) = wayland_helper_args(WaylandHelper::Wtype, false);
        assert_eq!(bin, "wtype");
        assert_eq!(args, &["-M", "ctrl", "-k", "v", "-m", "ctrl"]);

        let (bin, args) = wayland_helper_args(WaylandHelper::Wtype, true);
        assert_eq!(bin, "wtype");
        assert_eq!(
            args,
            &[
                "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl"
            ]
        );
    }

    #[test]
    fn keycode_bitset_lookup_and_keysym_conversion_work() {
        let mut keys = [0u8; 32];
        keys[3] = 1 << 5; // keycode 3*8 + 5 = 29
        assert!(keycode_is_pressed(&keys, 29));
        assert!(!keycode_is_pressed(&keys, 30));

        assert_eq!(char_to_x11_keysym('v'), Some(0x0076));
        assert_eq!(char_to_x11_keysym('é'), Some(0x00e9));
        assert_eq!(char_to_x11_keysym('€'), Some(0x0100_20ac));
        assert_eq!(char_to_x11_keysym('\0'), None);
    }
}
