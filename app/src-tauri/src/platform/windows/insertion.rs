use super::{
    clipboard::{PasteClipboard, PasteRead},
    insertion_method,
    target::{self, NativeEdit},
};
use crate::{
    ports::{InsertOutcome, Inserter, NotWrittenReason, TargetToken},
    settings::InsertionMethod,
};
use std::{
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_WINDOW_HANDLE, ERROR_SUCCESS, GetLastError, HWND,
        LPARAM, SetLastError, WPARAM,
    },
    UI::{
        Controls::EM_REPLACESEL,
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL,
            VK_LCONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
        },
        WindowsAndMessaging::{
            SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, WM_NULL,
        },
    },
};
use zeroize::Zeroizing;

const MAX_UNITS_PACED: usize = 4096;
const MAX_UNITS_LITERAL: usize = 65_536;
const PACKET_PAUSE: Duration = Duration::from_millis(5);
const PACE_BUDGET: Duration = Duration::from_secs(32);
const MESSAGE_MS: u32 = 1000;
const RESPONSIVE_MS: u32 = 200;
const RECENT_VALIDATION_WINDOW: Duration = Duration::from_millis(150);
const PACED_UIA_RECHECK_CHARS: usize = 12;
const PACED_UIA_RECHECK_PERIOD: Duration = Duration::from_millis(60);

#[derive(Default)]
pub struct SendInputInserter {
    force_paced: bool,
    fixture_pair: bool,
    fixture_lf: bool,
}
impl SendInputInserter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Exercises the keyboard path against an otherwise supported native edit.
    #[doc(hidden)]
    pub fn paced_for_diagnostics() -> Self {
        Self {
            force_paced: true,
            ..Self::default()
        }
    }

    /// Test-only knobs for an isolated fixture, not used by the application.
    #[doc(hidden)]
    pub fn paced_fixture(pair: bool, literal_lf: bool) -> Self {
        Self {
            force_paced: true,
            fixture_pair: pair,
            fixture_lf: literal_lf,
        }
    }
}

fn is_held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

fn modifiers_held() -> bool {
    is_held(VK_CONTROL) || paste_blocked()
}

/// Modifiers that would turn Ctrl+V into something else. Not Ctrl: a person who
/// already holds Ctrl+Win for the next take only has Ctrl down for Windows.
fn paste_blocked() -> bool {
    [VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(is_held)
}

/// Waits up to `timeout` for physical modifier keys to be released.
/// Returns `Ok(waited)` where `waited` is `true` if we had to sleep at least once.
fn wait_modifiers_released_for(
    token: &TargetToken,
    timeout: Duration,
    held: impl Fn() -> bool,
    mut keep_going: impl FnMut() -> bool,
) -> Result<bool, NotWrittenReason> {
    if !held() {
        return Ok(false);
    }
    let deadline = Instant::now() + timeout;
    while held() {
        if !target::write_permitted(token) || !keep_going() {
            return Err(NotWrittenReason::TargetChanged);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(NotWrittenReason::ModifiersHeld);
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    Ok(true)
}

/// Waits up to 1500 ms for physical modifier keys to be released.
/// Returns `Ok(waited)` where `waited` is `true` if we had to sleep at least once.
fn wait_modifiers_released(
    token: &TargetToken,
    held: impl Fn() -> bool,
    keep_going: impl FnMut() -> bool,
) -> Result<bool, NotWrittenReason> {
    wait_modifiers_released_for(token, Duration::from_millis(1500), held, keep_going)
}

#[derive(Clone, Copy)]
enum LineEnds {
    Single,
    Edit,
    Rich,
    Lf,
}

fn utf16(text: &str, lines: LineEnds, literal: bool) -> Option<Zeroizing<Vec<u16>>> {
    let max_units = if literal {
        MAX_UNITS_LITERAL
    } else {
        MAX_UNITS_PACED
    };
    if text.is_empty() || text.len() > max_units * 3 {
        return None;
    }
    let mut units = Zeroizing::new(Vec::with_capacity(text.len().min(max_units) + 1));
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' => {
                if matches!(lines, LineEnds::Single) {
                    return None;
                }
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                units.push(
                    if matches!(lines, LineEnds::Lf) {
                        b'\n'
                    } else {
                        b'\r'
                    }
                    .into(),
                );
                if matches!(lines, LineEnds::Edit) {
                    units.push(b'\n'.into());
                }
            }
            '\t' if literal => units.push(b'\t'.into()),
            ch if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') => return None,
            ch => units.extend_from_slice(ch.encode_utf16(&mut [0; 2])),
        }
        if units.len() > max_units {
            return None;
        }
    }
    Some(units)
}

fn packet(unit: u16) -> [INPUT; 2] {
    [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    })
}

fn not_written(reason: NotWrittenReason) -> InsertOutcome {
    InsertOutcome::NotWritten { reason }
}

/// Edit controls silently cut a text that exceeds their limit. `advance` is how
/// far the caret moved; RichEdit may count a line end as one or two characters,
/// so a longer advance is not a loss. An unreadable caret proves nothing.
fn truncated(advance: Option<u32>, units: usize) -> bool {
    advance.is_some_and(|advance| (advance as usize) < units)
}

fn insert_native(token: &TargetToken, edit: NativeEdit, units: &mut Vec<u16>) -> InsertOutcome {
    let expected = units.len();
    units.push(0);
    let hwnd = edit.hwnd();
    if target::write_focus(token) != Some(hwnd)
        || !edit.writable_now(hwnd)
        || !edit.caret_unchanged()
        || target::write_focus(token) != Some(hwnd)
    {
        return not_written(NotWrittenReason::TargetChanged);
    }
    if !target::write_permitted(token) {
        return not_written(NotWrittenReason::TargetChanged);
    }
    unsafe {
        SetLastError(ERROR_SUCCESS);
        // EM_REPLACESEL is below WM_USER; USER32 marshals the UTF-16 string
        // into the target. Target this control, not the keyboard input queue.
        let sent = SendMessageTimeoutW(
            hwnd,
            EM_REPLACESEL,
            WPARAM(1),
            LPARAM(units.as_ptr() as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            MESSAGE_MS,
            None,
        );
        if sent.0 != 0 {
            if truncated(edit.caret_advance(), expected) {
                InsertOutcome::Partial
            } else {
                InsertOutcome::Delivered
            }
        } else if matches!(
            GetLastError(),
            ERROR_ACCESS_DENIED | ERROR_INVALID_WINDOW_HANDLE
        ) {
            not_written(NotWrittenReason::Refused)
        } else {
            // A timeout can occur after the target begins handling the message.
            // Do not claim it wrote nothing or fall back to keyboard input.
            InsertOutcome::Partial
        }
    }
}

fn responsive(hwnd: HWND) -> bool {
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            RESPONSIVE_MS,
            None,
        )
    }
    .0 != 0
}

fn insert_paced(
    token: &TargetToken,
    edit: Option<NativeEdit>,
    units: &[u16],
    pair: bool,
) -> InsertOutcome {
    let until = Instant::now() + PACE_BUDGET;
    let chunk_size = if pair && edit.is_none() { 2 } else { 1 };
    let mut last_uia_check = Instant::now();
    for (index, chunk) in units.chunks(chunk_size).enumerate() {
        let unit = chunk[0];
        let stop = |reason| {
            if index == 0 {
                not_written(reason)
            } else {
                InsertOutcome::Partial
            }
        };
        let Some(hwnd) = target::write_focus(token) else {
            return stop(NotWrittenReason::TargetChanged);
        };
        if index > 0 {
            // A sent WM_NULL checks responsiveness; it is not a queue-drain
            // acknowledgement. Give GetMessage/TranslateMessage a turn too.
            if !responsive(hwnd) {
                return InsertOutcome::Partial;
            }
            thread::sleep(PACKET_PAUSE);
        }
        let same_field = match edit {
            Some(edit) => edit.writable_now(hwnd) && (index != 0 || edit.caret_unchanged()),
            // Chromium/Office can move between distinct fields on one HWND.
            // Amortize COM roundtrips (~every 12 chars or 60 ms) while still
            // checking cheap Win32 HWND focus on every packet.
            None => {
                if index == 0
                    || index % PACED_UIA_RECHECK_CHARS == 0
                    || last_uia_check.elapsed() >= PACED_UIA_RECHECK_PERIOD
                {
                    last_uia_check = Instant::now();
                    target::same_uia_focus(token)
                } else {
                    true
                }
            }
        };
        if !same_field || target::write_focus(token) != Some(hwnd) {
            return stop(NotWrittenReason::TargetChanged);
        }
        if modifiers_held() {
            return stop(NotWrittenReason::ModifiersHeld);
        }
        if Instant::now() >= until {
            return stop(NotWrittenReason::Refused);
        }
        // Even adjacent surrogate halves are paced individually: two VK_PACKET
        // values queued before translation can both resolve to the later unit.
        let first = packet(unit);
        let batch = if let [_, second] = chunk {
            let second = packet(*second);
            [first[0], first[1], second[0], second[1]]
        } else {
            [first[0], first[1], INPUT::default(), INPUT::default()]
        };
        let events = &batch[..2 * chunk.len()];
        if !target::write_permitted(token) {
            return stop(NotWrittenReason::TargetChanged);
        }
        match unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) } as usize {
            n if n == events.len() => {}
            0 => return stop(NotWrittenReason::Refused),
            _ => return InsertOutcome::Partial,
        }
        // In diagnostics the fallback can additionally observe the trusted
        // native caret. Await a complete scalar, not a lone high surrogate.
        // This reads only the selection index, never the inserted text.
        if let Some(edit) = edit.filter(|_| !(0xd800..=0xdbff).contains(&unit)) {
            let ack_deadline = until.min(Instant::now() + Duration::from_millis(200));
            loop {
                if target::write_focus(token) != Some(hwnd) || Instant::now() >= ack_deadline {
                    return InsertOutcome::Partial;
                }
                if edit.caret_advanced((index + 1) as u32) {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
    InsertOutcome::Delivered
}

fn scan_code(vk: VIRTUAL_KEY) -> u16 {
    unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) as u16 }
}

fn paste_chord() -> [INPUT; 4] {
    [
        (VK_LCONTROL, false),
        (VK_V, false),
        (VK_V, true),
        (VK_LCONTROL, true),
    ]
    .map(|(key, released)| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan_code(key),
                dwFlags: if released {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    })
}

fn insert_paste(token: &TargetToken, units: &mut Vec<u16>) -> InsertOutcome {
    units.push(0);
    // Wait for physical modifiers to be released BEFORE touching the clipboard so
    // an aborted wait or focus change never mutates the user's clipboard.
    let waited = match wait_modifiers_released(token, paste_blocked, || true) {
        Ok(waited) => waited,
        Err(reason) => return not_written(reason),
    };
    if (waited || target::needs_revalidation(token, RECENT_VALIDATION_WINDOW))
        && target::revalidate_token(token).is_err()
    {
        return not_written(NotWrittenReason::TargetChanged);
    }
    let stage_started = Instant::now();
    let Ok(clipboard) = PasteClipboard::stage(units) else {
        return not_written(NotWrittenReason::Refused);
    };
    // Allow a brief 50 ms grace check if a modifier flickered during staging.
    let grace_waited =
        match wait_modifiers_released_for(token, Duration::from_millis(50), paste_blocked, || true)
        {
            Ok(waited) => waited,
            Err(reason) => return not_written(reason),
        };
    if (grace_waited || stage_started.elapsed() >= Duration::from_millis(25))
        && target::revalidate_token(token).is_err()
    {
        return not_written(NotWrittenReason::TargetChanged);
    }
    let chord = paste_chord();
    if !clipboard.is_current() {
        return not_written(NotWrittenReason::Refused);
    }
    if paste_blocked() {
        return not_written(NotWrittenReason::ModifiersHeld);
    }
    if !target::arm_single_write(token) {
        return not_written(NotWrittenReason::TargetChanged);
    }
    clipboard.mark_paste_sent(target::reader_pids(token));
    // Ctrl already held: leave it be. Releasing it here would end the take that
    // the person is holding it for.
    let ctrl_held = is_held(VK_CONTROL);
    let batch = if ctrl_held { &chord[1..3] } else { &chord[..] };
    let accepted = unsafe { SendInput(batch, std::mem::size_of::<INPUT>() as i32) } as usize;
    // A V down may already have triggered paste even if key ups failed.
    let read =
        (accepted >= if ctrl_held { 1 } else { 2 }).then(|| clipboard.wait_and_defer_restore());
    paste_outcome(accepted, batch.len(), read)
}

fn paste_outcome(accepted: usize, sent: usize, read: Option<PasteRead>) -> InsertOutcome {
    match read {
        _ if accepted == 0 => not_written(NotWrittenReason::Refused),
        // Windows cannot tell whether the target also read a text that a
        // clipboard manager read first; it stayed available long enough.
        Some(PasteRead::Target | PasteRead::Unconfirmed) if accepted == sent => {
            InsertOutcome::Delivered
        }
        _ => InsertOutcome::Partial,
    }
}

impl Inserter for SendInputInserter {
    fn insert_once(&self, token: &TargetToken, text: &str) -> InsertOutcome {
        let edit = target::native_edit(token);
        let direct = edit.filter(|_| !self.force_paced);
        let office = !self.force_paced && target::office_body(token);
        let use_paste = insertion_method() == InsertionMethod::Paste;
        let paste = !self.force_paced && direct.is_none() && !office && use_paste;
        if !use_paste && !self.force_paced && direct.is_none() && target::outlook_paste_only(token)
        {
            return not_written(NotWrittenReason::Unsupported);
        }
        let late = target::is_late(token);
        if late && !paste {
            return not_written(NotWrittenReason::Unsupported);
        }
        let literal = office || direct.is_some() || paste;
        let lines = || match direct {
            _ if office => LineEnds::Rich,
            _ if self.fixture_lf => LineEnds::Lf,
            Some(edit) if edit.multiline && edit.rich => LineEnds::Rich,
            Some(edit) if edit.multiline => LineEnds::Edit,
            _ if paste && target::known_multiline(token) => LineEnds::Edit,
            _ => LineEnds::Single,
        };

        // 1. Office COM and Win32 EM_REPLACESEL never inject keyboard input, so
        //    they never need to wait for physical modifiers to be released!
        if office || direct.is_some() {
            let Some(mut units) = utf16(text, lines(), true) else {
                return not_written(NotWrittenReason::Unsupported);
            };
            if target::needs_revalidation(token, RECENT_VALIDATION_WINDOW)
                && target::revalidate_token(token).is_err()
            {
                return not_written(NotWrittenReason::TargetChanged);
            }
            if !target::arm_single_write(token) {
                return not_written(NotWrittenReason::TargetChanged);
            }
            if office {
                return target::insert_office(token, units);
            }
            let current_edit = target::native_edit(token);
            return current_edit.map_or_else(
                || not_written(NotWrittenReason::TargetChanged),
                |edit| insert_native(token, edit, &mut units),
            );
        }

        // 2. Paste path: qualify late tokens first (if not already qualified),
        //    then stage clipboard and wait for modifiers cleanly right before Ctrl+V.
        if paste {
            if late
                && target::needs_revalidation(token, RECENT_VALIDATION_WINDOW)
                && target::revalidate_token(token).is_err()
            {
                return not_written(NotWrittenReason::TargetChanged);
            }
            let Some(mut units) = utf16(text, lines(), true) else {
                return not_written(NotWrittenReason::Unsupported);
            };
            return insert_paste(token, &mut units);
        }

        // 3. Paced Unicode keyboard typing path.
        let Some(units) = utf16(text, lines(), literal) else {
            return not_written(NotWrittenReason::Unsupported);
        };
        let waited = match wait_modifiers_released(token, modifiers_held, || true) {
            Ok(waited) => waited,
            Err(reason) => return not_written(reason),
        };
        if (waited || target::needs_revalidation(token, RECENT_VALIDATION_WINDOW))
            && target::revalidate_token(token).is_err()
        {
            return not_written(NotWrittenReason::TargetChanged);
        }
        if modifiers_held() {
            return not_written(NotWrittenReason::ModifiersHeld);
        }
        if !target::arm_single_write(token) {
            return not_written(NotWrittenReason::TargetChanged);
        }
        let current_edit = target::native_edit(token);
        insert_paced(token, current_edit, &units, self.fixture_pair)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_batch_contains_only_a_single_ctrl_v_chord() {
        let ctrl_scan = scan_code(VK_LCONTROL);
        let v_scan = scan_code(VK_V);
        let keys = paste_chord().map(|input| {
            assert_eq!(input.r#type, INPUT_KEYBOARD);
            let key = unsafe { input.Anonymous.ki };
            (key.wVk, key.wScan, key.dwFlags)
        });
        assert_eq!(
            keys,
            [
                (VK_LCONTROL, ctrl_scan, Default::default()),
                (VK_V, v_scan, Default::default()),
                (VK_V, v_scan, KEYEVENTF_KEYUP),
                (VK_LCONTROL, ctrl_scan, KEYEVENTF_KEYUP),
            ]
        );
    }

    #[test]
    fn a_paste_nobody_read_is_not_reported_as_delivered() {
        use PasteRead::*;
        assert_eq!(paste_outcome(4, 4, Some(Target)), InsertOutcome::Delivered);
        assert_eq!(
            paste_outcome(4, 4, Some(Unconfirmed)),
            InsertOutcome::Delivered
        );
        assert_eq!(paste_outcome(4, 4, Some(Nobody)), InsertOutcome::Partial);
        assert_eq!(paste_outcome(3, 4, Some(Target)), InsertOutcome::Partial);
        assert_eq!(paste_outcome(1, 4, None), InsertOutcome::Partial);
        assert_eq!(
            paste_outcome(0, 4, None),
            not_written(NotWrittenReason::Refused)
        );
    }

    #[test]
    fn a_text_cut_by_the_field_limit_is_detected() {
        assert!(truncated(Some(0), 5));
        assert!(truncated(Some(4), 5));
        assert!(!truncated(Some(5), 5));
        // RichEdit counting CRLF for each line end.
        assert!(!truncated(Some(6), 5));
        assert!(!truncated(None, 5));
    }

    #[test]
    fn each_unicode_unit_is_a_separate_down_up_packet() {
        let units = utf16("é🦀", LineEnds::Single, false).unwrap();
        assert_eq!(&units[..], &[0x00e9, 0xd83e, 0xdd80]);
        for &expected in units.iter() {
            for (entry, flags) in packet(expected)
                .iter()
                .zip([KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP])
            {
                assert_eq!(entry.r#type, INPUT_KEYBOARD);
                let key = unsafe { entry.Anonymous.ki };
                assert_eq!(key.wVk, VIRTUAL_KEY(0));
                assert_eq!(key.wScan, expected);
                assert_eq!(key.dwFlags, flags);
            }
        }
    }

    #[test]
    fn text_admissibility_and_line_endings_are_path_specific() {
        // Control characters rejected everywhere.
        for rejected in ["", "a\u{1b}", "a\0", "a\u{85}", "a\u{2028}", "a\u{2029}"] {
            for lines in [LineEnds::Single, LineEnds::Edit, LineEnds::Rich] {
                assert!(utf16(rejected, lines, false).is_none());
                assert!(utf16(rejected, lines, true).is_none());
            }
        }
        // Tab is rejected on paced typing, allowed on literal paths.
        for lines in [LineEnds::Single, LineEnds::Edit, LineEnds::Rich] {
            assert!(utf16("a\tb", lines, false).is_none());
            let got = utf16("a\tb", lines, true).unwrap();
            assert_eq!(String::from_utf16(&got).unwrap(), "a\tb");
        }
        assert!(utf16("a\nb", LineEnds::Single, false).is_none());
        assert!(utf16("a\nb", LineEnds::Single, true).is_none());
        for (lines, exact) in [
            (LineEnds::Edit, "a\r\nb\r\nc\r\nd"),
            (LineEnds::Rich, "a\rb\rc\rd"),
        ] {
            let got = utf16("a\nb\r\nc\rd", lines, true).unwrap();
            assert_eq!(String::from_utf16(&got).unwrap(), exact);
        }
        // Paced limit remains 4096 UTF-16 units.
        assert!(utf16(&"é".repeat(MAX_UNITS_PACED), LineEnds::Single, false).is_some());
        assert!(utf16(&"é".repeat(MAX_UNITS_PACED + 1), LineEnds::Single, false).is_none());
        assert!(utf16(&"🦀".repeat(MAX_UNITS_PACED / 2), LineEnds::Single, false).is_some());
        assert!(
            utf16(
                &"🦀".repeat(MAX_UNITS_PACED / 2 + 1),
                LineEnds::Single,
                false
            )
            .is_none()
        );
        assert!(utf16(&"\n".repeat(MAX_UNITS_PACED / 2 + 1), LineEnds::Edit, false).is_none());
        // Literal limit raised to 65_536 UTF-16 units.
        assert!(utf16(&"é".repeat(MAX_UNITS_LITERAL), LineEnds::Single, true).is_some());
        assert!(utf16(&"é".repeat(MAX_UNITS_LITERAL + 1), LineEnds::Single, true).is_none());
    }
}
