//! macOS text inserter: private paste (`Cmd+V`) or synthesized Unicode typing.
//!
//! Without the Accessibility permission macOS drops synthetic keys silently, so
//! the text is copied privately instead and the user pastes it.
//!
//! Privacy rule: dictated text is never logged, printed or put in an error. It
//! only travels through [`MacClipboard`] or the events posted to the target.

use super::{
    MacClipboard, MacTargetProbe,
    clipboard::ClipboardSnapshot,
    insertion_method,
    keyboard::{self, SAMBLER_EVENT_USER_DATA},
    session, target,
};
use crate::{
    ports::{Clipboard as _, InsertOutcome, Inserter, NotWrittenReason, TargetProbe, TargetToken},
    settings::InsertionMethod,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
};
use std::{
    sync::{Arc, Mutex, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_PASTE_BYTES: usize = 256 * 1024;
const MAX_TYPING_CHARS: usize = 2000;
/// `CGEventKeyboardSetUnicodeString` is only reliable up to this length.
const TYPING_CHUNK_UNITS: usize = 20;
const TYPING_PACE: Duration = Duration::from_millis(2);
const MODIFIER_WAIT_MAX: Duration = Duration::from_millis(400);
const MODIFIER_POLL: Duration = Duration::from_millis(15);
/// Time left to the target to read the clipboard before it is given back.
/// Electron and Office applications under load may take about a second, and
/// would otherwise paste the previous content.
const RESTORE_DELAY: Duration = Duration::from_millis(1_200);

/// Chunks typed between two full checks of the target: they ask the application,
/// which takes longer than the cheap one done before each chunk.
const CHUNKS_PER_REVALIDATION: usize = 8;

/// Left Command, as real keyboards report it next to the generic flag: remote
/// desktops and virtual machines look at this bit.
const DEVICE_LEFT_COMMAND: u64 = 0x08;

pub struct MacInserter {
    clipboard: Arc<MacClipboard>,
    target: Arc<MacTargetProbe>,
    /// The clipboard restore of the previous paste. Held for a whole paste, so
    /// that insertions never overlap.
    pending_restore: Mutex<Option<JoinHandle<()>>>,
}

impl MacInserter {
    pub fn new(clipboard: Arc<MacClipboard>, target: Arc<MacTargetProbe>) -> Self {
        Self {
            clipboard,
            target,
            pending_restore: Mutex::new(None),
        }
    }

    fn still_valid(&self, token: &TargetToken) -> bool {
        // The gate last: the application may take its time to answer.
        self.target.revalidate(token).is_ok() && target::is_write_allowed(token)
    }

    fn insert_paste(&self, token: &TargetToken, text: &str) -> InsertOutcome {
        let mut pending = self
            .pending_restore
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The previous text may still be about to be pasted, and saving the
        // clipboard now would save that text instead of the user's content.
        join_restore(&mut pending);

        let v_key = keyboard::keycode_for_char_v();
        let Some(chord) = paste_chord(v_key) else {
            return not_written(NotWrittenReason::Refused);
        };
        let snapshot = self.stable_snapshot();
        let route = route(snapshot.complete, snapshot.concealed, can_be_typed(text));
        if route != Route::Paste {
            drop(snapshot);
            drop(pending);
            // Saving may have taken a while.
            if !self.still_valid(token) {
                return not_written(NotWrittenReason::TargetChanged);
            }
            return if route == Route::Type {
                self.insert_typed(token, text)
            } else {
                // The text stays in Sambler, and the clipboard as it is.
                not_written(NotWrittenReason::Refused)
            };
        }
        let Ok(staged) = self.clipboard.stage_transient(text) else {
            self.clipboard.restore_after_failed_stage(snapshot);
            return not_written(NotWrittenReason::Refused);
        };
        // Last look at the focus and the cancel/lock gate before the paste.
        if !self.still_valid(token) {
            self.clipboard.restore(snapshot, staged);
            return not_written(NotWrittenReason::TargetChanged);
        }
        for event in &chord {
            post(event);
        }
        *pending = schedule_restore(self.clipboard.clone(), snapshot, staged);
        InsertOutcome::Delivered
    }

    fn copy_instead(&self, text: &str) -> InsertOutcome {
        match self.clipboard.copy_private(text) {
            Ok(()) => InsertOutcome::CopiedToClipboard,
            Err(_) => not_written(NotWrittenReason::Refused),
        }
    }

    /// Wait until the clipboard of the last paste is given back (about
    /// [`RESTORE_DELAY`]). Call it before the process exits.
    pub fn flush_pending_restore(&self) {
        let mut pending = self
            .pending_restore
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        join_restore(&mut pending);
    }

    /// Something may be copied while the clipboard is being saved: look again,
    /// once. A clipboard that keeps changing is reported as incomplete, since
    /// putting this back would lose the latest copy.
    fn stable_snapshot(&self) -> ClipboardSnapshot {
        stable_snapshot(
            || self.clipboard.snapshot(),
            |snapshot| self.clipboard.is_current(snapshot),
        )
    }

    fn insert_typed(&self, token: &TargetToken, text: &str) -> InsertOutcome {
        let source = event_source();
        for (index, chunk) in typing_chunks(text).enumerate() {
            if !target::is_write_allowed(token) || !target::is_still_in_front(token) {
                return stopped(index, NotWrittenReason::TargetChanged);
            }
            // The focus may also move to another window of the same application.
            if index > 0
                && index % CHUNKS_PER_REVALIDATION == 0
                && self.target.revalidate(token).is_err()
            {
                return stopped(index, NotWrittenReason::TargetChanged);
            }
            let Some([press, release]) = typed_events(source.as_deref(), chunk) else {
                return stopped(index, NotWrittenReason::Refused);
            };
            if index == 0 {
                target::mark_writing(token);
            }
            post(&press);
            post(&release);
            thread::sleep(TYPING_PACE);
        }
        InsertOutcome::Delivered
    }
}

impl Drop for MacInserter {
    fn drop(&mut self) {
        // Never quit with dictated text left on the clipboard.
        self.flush_pending_restore();
    }
}

impl Inserter for MacInserter {
    fn insert_once(&self, token: &TargetToken, text: &str) -> InsertOutcome {
        let Some(text) = normalize_text(text) else {
            return not_written(NotWrittenReason::Unsupported);
        };
        if !self.still_valid(token) {
            return not_written(NotWrittenReason::TargetChanged);
        }
        if !session::can_control() {
            return self.copy_instead(&text);
        }
        if let Err(reason) = wait_for_modifiers(
            modifiers_held,
            || target::is_write_allowed(token),
            MODIFIER_WAIT_MAX,
        ) {
            return not_written(reason);
        }
        if !self.still_valid(token) {
            return not_written(NotWrittenReason::TargetChanged);
        }
        if insertion_method() == InsertionMethod::Typing && can_be_typed(&text) {
            self.insert_typed(token, &text)
        } else {
            self.insert_paste(token, &text)
        }
    }
}

fn not_written(reason: NotWrittenReason) -> InsertOutcome {
    InsertOutcome::NotWritten { reason }
}

/// Outcome of typing that stopped before the chunk `index`.
fn stopped(index: usize, reason: NotWrittenReason) -> InsertOutcome {
    if index == 0 {
        not_written(reason)
    } else {
        InsertOutcome::Partial
    }
}

/// How a text reaches its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    /// Borrow the clipboard, then give it back.
    Paste,
    /// Do not touch the clipboard at all.
    Type,
    /// Write nothing: only a paste would do, and it would cost the user what
    /// they copied.
    Refuse,
}

/// A clipboard that cannot be given back whole is not borrowed. Neither is one
/// holding a password: its owner only erases it later if the clipboard did not
/// change meanwhile.
fn route(complete: bool, concealed: bool, typeable: bool) -> Route {
    if complete && !concealed {
        Route::Paste
    } else if typeable {
        Route::Type
    } else {
        Route::Refuse
    }
}

fn stable_snapshot(
    mut take: impl FnMut() -> ClipboardSnapshot,
    is_current: impl Fn(&ClipboardSnapshot) -> bool,
) -> ClipboardSnapshot {
    let first = take();
    if is_current(&first) {
        return first;
    }
    drop(first);
    let mut second = take();
    second.complete &= is_current(&second);
    second
}

fn join_restore(pending: &mut Option<JoinHandle<()>>) {
    if let Some(restore) = pending.take() {
        let _ = restore.join();
    }
}

/// Give the clipboard back once the target had time to paste.
fn schedule_restore(
    clipboard: Arc<MacClipboard>,
    snapshot: ClipboardSnapshot,
    staged: isize,
) -> Option<JoinHandle<()>> {
    // Shared so that the snapshot survives if the thread cannot start.
    let snapshot = Arc::new(Mutex::new(Some(snapshot)));
    let restore = {
        let (clipboard, snapshot) = (clipboard.clone(), snapshot.clone());
        move || {
            thread::sleep(RESTORE_DELAY);
            let saved = snapshot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(saved) = saved {
                clipboard.restore(saved, staged);
            }
        }
    };
    let spawned = thread::Builder::new()
        .name("sambler-clip-restore".into())
        .spawn(restore.clone());
    match spawned {
        Ok(handle) => Some(handle),
        Err(_) => {
            restore();
            None
        }
    }
}

// ---------------------------------------------------------------- text

/// Validate and normalize line endings to `\n`.
fn normalize_text(text: &str) -> Option<Zeroizing<String>> {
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

/// Line breaks and tabs would act as Enter and Tab: those texts are pasted.
fn can_be_typed(text: &str) -> bool {
    !text.contains(['\n', '\r', '\t']) && text.chars().count() <= MAX_TYPING_CHARS
}

/// Pieces of at most [`TYPING_CHUNK_UNITS`] UTF-16 units, never inside a
/// character.
fn typing_chunks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let mut units = 0;
        let end = rest
            .char_indices()
            .find(|(_, ch)| {
                units += ch.len_utf16();
                units > TYPING_CHUNK_UNITS
            })
            .map_or(rest.len(), |(index, _)| index);
        let (chunk, tail) = rest.split_at(end);
        rest = tail;
        (!chunk.is_empty()).then_some(chunk)
    })
}

// ---------------------------------------------------------------- keyboard events

/// A private source: keys held by the user never mix with ours.
fn event_source() -> Option<CFRetained<CGEventSource>> {
    let source = CGEventSource::new(CGEventSourceStateID::Private)?;
    // Do not ignore the real keyboard after our events.
    CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
    Some(source)
}

fn key_event(
    source: Option<&CGEventSource>,
    key: u16,
    down: bool,
    flags: CGEventFlags,
) -> Option<CFRetained<CGEvent>> {
    let event = CGEvent::new_keyboard_event(source, key, down)?;
    CGEvent::set_flags(Some(&event), flags);
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::EventSourceUserData,
        SAMBLER_EVENT_USER_DATA,
    );
    Some(event)
}

/// `Cmd+V`, built in full before anything is sent.
fn paste_chord(v_key: u16) -> Option<[CFRetained<CGEvent>; 2]> {
    let source = event_source();
    let flags = CGEventFlags::MaskCommand | CGEventFlags::from_bits_retain(DEVICE_LEFT_COMMAND);
    Some([
        key_event(source.as_deref(), v_key, true, flags)?,
        key_event(source.as_deref(), v_key, false, flags)?,
    ])
}

/// One key press carrying `chunk` as its text.
fn typed_events(source: Option<&CGEventSource>, chunk: &str) -> Option<[CFRetained<CGEvent>; 2]> {
    let events = [
        key_event(source, 0, true, CGEventFlags::empty())?,
        key_event(source, 0, false, CGEventFlags::empty())?,
    ];
    let mut units = Zeroizing::new([0u16; TYPING_CHUNK_UNITS]);
    let mut length = 0;
    for (slot, unit) in units.iter_mut().zip(chunk.encode_utf16()) {
        *slot = unit;
        length += 1;
    }
    for event in &events {
        // SAFETY: `units` holds at least `length` UTF-16 units, copied by the call.
        unsafe { CGEvent::keyboard_set_unicode_string(Some(event), length, units.as_ptr()) };
    }
    Some(events)
}

fn post(event: &CGEvent) {
    CGEvent::post(CGEventTapLocation::AnnotatedSessionEventTap, Some(event));
}

fn modifiers_held() -> bool {
    CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).intersects(
        CGEventFlags::MaskControl
            | CGEventFlags::MaskAlternate
            | CGEventFlags::MaskCommand
            | CGEventFlags::MaskShift,
    )
}

/// Wait until the user lets go of the shortcut: held modifiers would turn the
/// text into commands for some applications.
fn wait_for_modifiers(
    held: impl Fn() -> bool,
    allowed: impl Fn() -> bool,
    limit: Duration,
) -> Result<(), NotWrittenReason> {
    let deadline = Instant::now() + limit;
    loop {
        if !allowed() {
            return Err(NotWrittenReason::TargetChanged);
        }
        if !held() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(NotWrittenReason::ModifiersHeld);
        }
        thread::sleep(MODIFIER_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn line_endings_are_normalized_and_controls_refused() {
        let normalized = |text| normalize_text(text).map(|text| text.to_string());
        assert_eq!(normalized("a\r\nb\rc\nd\te").unwrap(), "a\nb\nc\nd\te");
        assert_eq!(normalized("Été 👋").unwrap(), "Été 👋");
        for refused in ["", "a\u{1b}[A", "a\u{0}", "a\u{2028}b", "a\u{7f}"] {
            assert_eq!(normalized(refused), None);
        }
        assert!(normalize_text(&"a".repeat(MAX_PASTE_BYTES)).is_some());
        assert!(normalize_text(&"a".repeat(MAX_PASTE_BYTES + 1)).is_none());
    }

    #[test]
    fn enter_and_tab_are_never_typed() {
        assert!(can_be_typed("Une phrase, simple."));
        for text in ["a\nb", "a\rb", "a\tb"] {
            assert!(!can_be_typed(text));
        }
        assert!(can_be_typed(&"é".repeat(MAX_TYPING_CHARS)));
        assert!(!can_be_typed(&"é".repeat(MAX_TYPING_CHARS + 1)));
    }

    #[test]
    fn chunks_are_short_complete_and_keep_characters_whole() {
        for text in [
            "a".repeat(20),
            "a".repeat(21),
            "👋".repeat(25),
            format!("{}👋fin", "a".repeat(19)),
            "é".into(),
        ] {
            let chunks: Vec<&str> = typing_chunks(&text).collect();
            assert_eq!(chunks.concat(), text);
            for chunk in chunks {
                assert!((1..=TYPING_CHUNK_UNITS).contains(&chunk.encode_utf16().count()));
            }
        }
        assert_eq!(typing_chunks("").count(), 0);
        assert_eq!(typing_chunks(&"a".repeat(21)).count(), 2);
    }

    #[test]
    fn interrupted_typing_is_partial_only_once_started() {
        let reason = NotWrittenReason::TargetChanged;
        assert_eq!(stopped(0, reason), InsertOutcome::NotWritten { reason });
        assert_eq!(stopped(1, reason), InsertOutcome::Partial);
    }

    #[test]
    fn the_clipboard_is_only_borrowed_when_it_can_be_given_back() {
        for (complete, concealed, typeable, expected) in [
            (true, false, true, Route::Paste),
            (true, false, false, Route::Paste),
            // A password, then a huge image or a denied access.
            (true, true, true, Route::Type),
            (true, true, false, Route::Refuse),
            (false, false, true, Route::Type),
            (false, true, true, Route::Type),
            (false, false, false, Route::Refuse),
            (false, true, false, Route::Refuse),
        ] {
            assert_eq!(route(complete, concealed, typeable), expected);
        }
    }

    #[test]
    fn a_clipboard_that_keeps_changing_is_not_borrowed() {
        for (answers, snapshots, complete) in [
            ([true, true], 1, true),
            ([false, true], 2, true),
            ([false, false], 2, false),
        ] {
            let (taken, checked) = (Cell::new(0), Cell::new(0));
            let snapshot = stable_snapshot(
                || {
                    taken.set(taken.get() + 1);
                    ClipboardSnapshot::complete_for_test()
                },
                |_| {
                    checked.set(checked.get() + 1);
                    answers[checked.get() - 1]
                },
            );
            assert_eq!((taken.get(), snapshot.complete), (snapshots, complete));
        }
    }

    #[test]
    fn a_flush_waits_for_the_pending_restore() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let inserter = MacInserter::new(
            Arc::new(MacClipboard::new()),
            Arc::new(MacTargetProbe::new()),
        );
        inserter.flush_pending_restore();
        let restored = Arc::new(AtomicBool::new(false));
        let done = restored.clone();
        *inserter.pending_restore.lock().unwrap() = Some(thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            done.store(true, Ordering::Release);
        }));
        inserter.flush_pending_restore();
        assert!(restored.load(Ordering::Acquire));
    }

    #[test]
    fn modifiers_are_waited_for_within_a_limit() {
        let polls = Cell::new(0);
        let held = || {
            polls.set(polls.get() + 1);
            polls.get() < 3
        };
        assert_eq!(
            wait_for_modifiers(held, || true, Duration::from_secs(10)),
            Ok(())
        );
        assert_eq!(polls.get(), 3);
        assert_eq!(
            wait_for_modifiers(|| true, || true, Duration::from_millis(20)),
            Err(NotWrittenReason::ModifiersHeld)
        );
        assert_eq!(
            wait_for_modifiers(|| true, || false, Duration::from_secs(10)),
            Err(NotWrittenReason::TargetChanged)
        );
    }

    #[test]
    fn synthetic_events_are_tagged_and_carry_only_our_modifiers() {
        let field = |event: &CGEvent, field| CGEvent::integer_value_field(Some(event), field);
        let chord = paste_chord(0x09).expect("events are created without permission");
        for event in &chord {
            assert_eq!(
                field(event, CGEventField::EventSourceUserData),
                SAMBLER_EVENT_USER_DATA
            );
            assert_eq!(field(event, CGEventField::KeyboardEventKeycode), 0x09);
            let flags = CGEvent::flags(Some(event));
            assert!(flags.contains(CGEventFlags::MaskCommand));
            assert!(!flags.intersects(CGEventFlags::MaskShift | CGEventFlags::MaskAlternate));
        }
        for event in &typed_events(None, "é👋").unwrap() {
            assert_eq!(
                field(event, CGEventField::EventSourceUserData),
                SAMBLER_EVENT_USER_DATA
            );
            assert!(!CGEvent::flags(Some(event)).contains(CGEventFlags::MaskCommand));
        }
    }

    #[test]
    fn a_closed_gate_or_a_foreign_target_writes_nothing() {
        let inserter = MacInserter::new(
            Arc::new(MacClipboard::new()),
            Arc::new(MacTargetProbe::new()),
        );
        let foreign = TargetToken(Arc::new(()));
        assert_eq!(
            inserter.insert_once(&foreign, "texte"),
            not_written(NotWrittenReason::TargetChanged)
        );
        assert_eq!(
            inserter.insert_once(&foreign, ""),
            not_written(NotWrittenReason::Unsupported)
        );
    }
}
