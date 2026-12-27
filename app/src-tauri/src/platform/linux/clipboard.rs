//! Linux private clipboard (Wayland `ext/wlr-data-control` + pure-Rust X11 `CLIPBOARD`).
//!
//! Privacy rules:
//! - Dictated text is never logged or exposed in `Debug` output.
//! - Every private or transient write advertises `x-kde-passwordManagerHint`
//!   with value `"secret"` so KDE Klipper and compatible clipboard managers
//!   exclude it from history. Restored user content never gains that hint.
//! - Sensitive byte buffers are wrapped in `Zeroizing` so RAM is wiped on drop.

use crate::ports::{Clipboard, ClipboardError};
use std::{
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wl_clipboard_rs::{
    copy::{
        ClipboardType as WlCopyClipboardType, Error as WlCopyError, MimeSource,
        MimeType as WlCopyMimeType, Options as WlCopyOptions, Seat as WlCopySeat, Source,
    },
    paste::{
        ClipboardType as WlPasteClipboardType, Error as WlPasteError, MimeType as WlPasteMimeType,
        Seat as WlPasteSeat,
    },
};
use x11rb::{
    connection::Connection as X11Connection,
    protocol::{
        Event as X11Event,
        xproto::{
            Atom, AtomEnum, ConnectionExt as XProtoExt, CreateWindowAux, EventMask, PropMode,
            Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window,
            WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as X11WrapperExt,
};
use zeroize::Zeroizing;

const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";
const PASSWORD_MANAGER_HINT_VALUE: &[u8] = b"secret";
const TEXT_MIME: &str = "text/plain;charset=utf-8";
/// Total size of a snapshot. X servers accept one property of this size.
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
/// Bound on a whole snapshot; formats read by then are kept.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(350);
/// Formats saved from content in none of the usual ones.
const MAX_PRIVATE_FORMATS: usize = 4;
const X11_CMD_TIMEOUT: Duration = Duration::from_millis(400);

/// Saved user clipboard content before a transient paste insertion.
pub(crate) struct ClipboardSnapshot {
    content: Content,
}

impl std::fmt::Debug for ClipboardSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClipboardSnapshot(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteBackend {
    Wayland,
    X11,
}

/// Ownership token returned by [`LinuxClipboard::write_transient_guarded`].
///
/// Deferred restore/clear checks BOTH Sambler's monotonic write generation and
/// compositor / X11 selection ownership so a subsequent user `Ctrl+C` is never
/// overwritten or cleared.
#[derive(Clone)]
pub(crate) struct TransientGuard {
    generation: u64,
    backend: WriteBackend,
    wayland_ownership_lost: Option<Arc<AtomicBool>>,
    /// Same, for the PRIMARY selection when it was written too.
    wayland_primary_lost: Option<Arc<AtomicBool>>,
}

/// Clipboard content in every format worth restoring; empty for an empty
/// clipboard. Plain text, always UTF-8 under [`TEXT_MIME`], comes first.
#[derive(Clone, Default)]
struct Content {
    formats: Vec<(String, Zeroizing<Vec<u8>>)>,
    /// Advertise the password manager hint.
    private: bool,
}

impl Content {
    fn dictated(text: &str) -> Self {
        Self {
            formats: vec![(
                TEXT_MIME.to_owned(),
                Zeroizing::new(text.as_bytes().to_vec()),
            )],
            private: true,
        }
    }

    fn size(&self) -> usize {
        self.formats.iter().map(|(_, bytes)| bytes.len()).sum()
    }

    /// Record one format read from the clipboard under its offered name.
    fn add(&mut self, offered: &str, bytes: Zeroizing<Vec<u8>>) {
        if offered == PASSWORD_MANAGER_HINT_MIME {
            self.private = bytes.as_slice() == PASSWORD_MANAGER_HINT_VALUE;
        } else if is_plain_text(offered) {
            self.formats.insert(0, (TEXT_MIME.to_owned(), bytes));
        } else {
            self.formats.push((offered.to_owned(), bytes));
        }
    }
}

/// Names of UTF-8 plain text, most explicit first.
const UTF8_TEXT_NAMES: [&str; 3] = [TEXT_MIME, "UTF8_STRING", "text/plain"];

fn is_plain_text(name: &str) -> bool {
    UTF8_TEXT_NAMES.contains(&name) || name == "STRING"
}

/// X11 targets that describe a selection instead of carrying its data.
const X11_META_TARGETS: [&str; 7] = [
    "TARGETS",
    "TIMESTAMP",
    "MULTIPLE",
    "SAVE_TARGETS",
    "DELETE",
    "INSERT_SELECTION",
    "INSERT_PROPERTY",
];

/// Whether anything offered could be lost.
fn offers_data(offered: &[String]) -> bool {
    offered
        .iter()
        .map(String::as_str)
        .any(|name| name != PASSWORD_MANAGER_HINT_MIME && !X11_META_TARGETS.contains(&name))
}

/// Which offered formats to save, in reading order. Applications convert the
/// others on demand: reading them all would be slow, and pointless since the
/// receiver gets the same information from these.
fn formats_to_save(offered: &[String]) -> Vec<String> {
    let has = |name: &str| offered.iter().any(|o| o == name);
    let first_of = |names: &[&'static str]| names.iter().copied().find(|name| has(name));
    let raster = first_of(&["image/png"]).or_else(|| {
        offered
            .iter()
            .map(String::as_str)
            .find(|name| name.starts_with("image/") && *name != "image/svg+xml")
    });
    let hint = first_of(&[PASSWORD_MANAGER_HINT_MIME]);
    let mut formats: Vec<String> = [
        first_of(&UTF8_TEXT_NAMES).or_else(|| first_of(&["STRING"])),
        // Copied files: the list, then "copy or cut" for GNOME and KDE.
        first_of(&["text/uri-list"]),
        first_of(&["x-special/gnome-copied-files"]),
        first_of(&["application/x-kde-cutselection"]),
        first_of(&["text/html"]),
        first_of(&["text/rtf", "application/rtf"]),
        raster,
        first_of(&["image/svg+xml"]),
    ]
    .into_iter()
    .flatten()
    .map(str::to_owned)
    .collect();
    if formats.is_empty() {
        // Private formats of an application: better than losing them.
        formats = offered
            .iter()
            .filter(|name| name.contains('/'))
            .take(MAX_PRIVATE_FORMATS)
            .cloned()
            .collect();
    }
    if let Some(hint) = hint {
        formats.insert(0, hint.to_owned());
    }
    formats
}

/// ICCCM `STRING` is ISO 8859-1. Typographic characters it lacks get their
/// usual ASCII form, anything else `?`, as Xlib does.
fn to_latin1(utf8: &[u8]) -> Zeroizing<Vec<u8>> {
    // Reserved up front so that no unwiped copy is left behind by growth.
    let mut out = Zeroizing::new(Vec::with_capacity(utf8.len()));
    for ch in String::from_utf8_lossy(utf8).chars() {
        match ch {
            '\u{0}'..='\u{ff}' => out.push(ch as u8),
            '‘' | '’' | 'ʼ' => out.push(b'\''),
            '“' | '”' => out.push(b'"'),
            '–' | '—' | '‑' => out.push(b'-'),
            '\u{2009}' | '\u{202f}' => out.push(0xa0),
            '…' => out.extend_from_slice(b"..."),
            'œ' => out.extend_from_slice(b"oe"),
            'Œ' => out.extend_from_slice(b"OE"),
            _ => out.push(b'?'),
        }
    }
    out
}

fn from_latin1(latin1: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(latin1.len() * 2));
    for &byte in latin1 {
        out.extend_from_slice(char::from(byte).encode_utf8(&mut [0; 2]).as_bytes());
    }
    out
}

pub struct LinuxClipboard {
    /// Monotonic counter bumped on every write (`copy_private` / `write_transient_guarded`).
    /// Deferred paste restoration checks this counter so it never clobbers a
    /// subsequent explicit user copy or newer dictation.
    generation: Arc<AtomicU64>,
    /// Generation of the latest write that also claimed PRIMARY.
    primary_generation: AtomicU64,
    /// Incremented whenever the X11 clipboard worker serves our text payload
    /// (`UTF8_STRING` / `text/plain` / `STRING`, not `TARGETS` alone).
    x11_served: Arc<AtomicU64>,
    /// Cached X11 worker; automatically cleared and respawned if it fails to
    /// start or exits (e.g. XWayland restart).
    x11: Mutex<Option<X11ClipboardWorker>>,
}

impl LinuxClipboard {
    pub fn new() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            primary_generation: AtomicU64::new(0),
            x11_served: Arc::new(AtomicU64::new(0)),
            x11: Mutex::new(None),
        }
    }

    /// Number of X11 text `SelectionRequest`s fulfilled by Sambler so far.
    pub(crate) fn x11_served_count(&self) -> u64 {
        self.x11_served.load(Ordering::Acquire)
    }

    /// Returns `true` if `guard` still matches the latest Sambler clipboard
    /// write and has not observed Wayland selection cancellation.
    pub(crate) fn is_still_owner(&self, guard: &TransientGuard) -> bool {
        if self.generation.load(Ordering::Acquire) != guard.generation {
            return false;
        }
        if guard
            .wayland_ownership_lost
            .as_ref()
            .is_some_and(|lost| lost.load(Ordering::Acquire))
        {
            return false;
        }
        true
    }

    /// Snapshot the current clipboard content (text, rich text, copied files,
    /// image), bounded in time and size, so that a transient paste can restore
    /// it afterward. `None` when there is content but none of it can be saved:
    /// writing would then lose it for good.
    pub(crate) fn snapshot(&self) -> Option<ClipboardSnapshot> {
        if has_wayland_display() {
            match wayland_snapshot(SNAPSHOT_TIMEOUT) {
                WaylandReadOutcome::Snapshot(content) => {
                    return Some(ClipboardSnapshot { content });
                }
                WaylandReadOutcome::Unsaved => return None,
                WaylandReadOutcome::Unavailable => {
                    // Fall through to X11/XWayland when data-control is absent.
                }
            }
        }

        if has_x11_display()
            && let Some(worker) = self.x11_worker()
        {
            return worker
                .read(SNAPSHOT_TIMEOUT)
                .map(|content| ClipboardSnapshot { content });
        }

        None
    }

    /// Write transient text for an immediate paste, advertising the password
    /// manager exclusion hint so clipboard managers ignore it, and return an
    /// ownership guard for safe post-paste restoration or clearing.
    ///
    /// `with_primary` also claims the PRIMARY selection, which xterm and urxvt
    /// paste instead of the clipboard. It fails rather than writing only one of
    /// them: `Shift+Insert` would then insert an unrelated old selection.
    pub(crate) fn write_transient_guarded(
        &self,
        text: &str,
        with_primary: bool,
    ) -> Result<TransientGuard, ClipboardError> {
        if text.contains('\0') {
            return Err(ClipboardError::Other);
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if with_primary {
            self.primary_generation.store(generation, Ordering::Release);
        }
        // PRIMARY first: when it is unsupported, the user's clipboard is intact.
        let wayland_primary_lost = if with_primary && has_wayland_display() {
            match wayland_copy(Content::dictated(text), WlCopyClipboardType::Primary) {
                Ok(lost) => Some(lost),
                // No data-control at all: the X11 worker writes both.
                Err(err) if is_wayland_protocol_fallback_error(&err) => None,
                Err(_) => return Err(ClipboardError::Other),
            }
        } else {
            None
        };
        match self.write(Content::dictated(text), with_primary) {
            Ok((backend, wayland_ownership_lost)) => Ok(TransientGuard {
                generation,
                backend,
                wayland_ownership_lost,
                wayland_primary_lost,
            }),
            Err(err) => {
                release_wayland_primary(wayland_primary_lost.as_deref());
                Err(err)
            }
        }
    }

    /// Restore `snapshot` ONLY if Sambler still owns the clipboard selection
    /// for `guard` (both generation match and Wayland/X11 ownership check).
    /// The content comes back as it was: only what was private stays private.
    pub(crate) fn restore_if_still_owner(
        &self,
        snapshot: ClipboardSnapshot,
        guard: &TransientGuard,
    ) {
        release_wayland_primary(guard.wayland_primary_lost.as_deref());
        if !self.is_still_owner(guard) {
            // A newer dictation may have claimed PRIMARY for itself.
            if guard.backend == WriteBackend::X11
                && self.primary_generation.load(Ordering::Acquire) == guard.generation
                && let Some(worker) = self.x11_worker()
            {
                worker.release_primary();
            }
            return;
        }
        let content = snapshot.content;
        let through_x11 = match guard.backend {
            WriteBackend::X11 => true,
            WriteBackend::Wayland => {
                let restored = if content.formats.is_empty() {
                    wl_clipboard_rs::copy::clear(WlCopyClipboardType::Regular, WlCopySeat::All)
                } else {
                    wayland_copy(content.clone(), WlCopyClipboardType::Regular).map(|_| ())
                };
                restored.is_err_and(|err| is_wayland_protocol_fallback_error(&err))
                    && has_x11_display()
            }
        };
        if through_x11 && let Some(worker) = self.x11_worker() {
            worker.replace_if_owner(content);
        }
    }

    fn write(
        &self,
        content: Content,
        with_x11_primary: bool,
    ) -> Result<(WriteBackend, Option<Arc<AtomicBool>>), ClipboardError> {
        if has_wayland_display() {
            match wayland_copy(content.clone(), WlCopyClipboardType::Regular) {
                Ok(ownership_lost) => return Ok((WriteBackend::Wayland, Some(ownership_lost))),
                Err(err) if is_wayland_protocol_fallback_error(&err) => {
                    // Compositor lacks ext/wlr-data-control (e.g. GNOME without it):
                    // fall back cleanly to XWayland X11 CLIPBOARD if DISPLAY is set.
                }
                Err(_) => return Err(ClipboardError::Other),
            }
        }

        if has_x11_display()
            && let Some(worker) = self.x11_worker()
        {
            match worker.set(content.clone(), with_x11_primary) {
                Ok(()) => return Ok((WriteBackend::X11, None)),
                Err(err) => {
                    // If the worker died mid-call, invalidate and retry once.
                    if !worker.is_alive() {
                        self.drop_dead_x11_worker();
                        if let Some(fresh) = self.x11_worker() {
                            fresh.set(content, with_x11_primary)?;
                            return Ok((WriteBackend::X11, None));
                        }
                    }
                    return Err(err);
                }
            }
        }

        Err(ClipboardError::Other)
    }

    fn x11_worker(&self) -> Option<X11ClipboardWorker> {
        let mut guard = self.x11.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(worker) = guard.as_ref() {
            if worker.is_alive() {
                return Some(worker.clone());
            }
            *guard = None;
        }
        let spawned = X11ClipboardWorker::spawn(self.x11_served.clone())?;
        *guard = Some(spawned.clone());
        Some(spawned)
    }

    fn drop_dead_x11_worker(&self) {
        let mut guard = self.x11.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|w| !w.is_alive()) {
            *guard = None;
        }
    }
}

impl Default for LinuxClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipboard for LinuxClipboard {
    fn copy_private(&self, text: &str) -> Result<(), ClipboardError> {
        if text.contains('\0') {
            return Err(ClipboardError::Other);
        }
        // Bump generation first so any deferred paste restore is invalidated.
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.write(Content::dictated(text), false).map(|_| ())
    }
}

fn has_wayland_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

fn has_x11_display() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

// ---------------------------------------------------------------- Wayland clipboard

enum WaylandReadOutcome {
    Snapshot(Content),
    /// There is content, but none of it could be read in time.
    Unsaved,
    Unavailable,
}

fn is_wayland_protocol_fallback_error(err: &WlCopyError) -> bool {
    matches!(
        err,
        WlCopyError::MissingProtocol { .. }
            | WlCopyError::WaylandConnection(_)
            | WlCopyError::SocketOpenError(_)
            | WlCopyError::NoSeats
    )
}

fn is_wayland_paste_unavailable(err: &WlPasteError) -> bool {
    matches!(
        err,
        WlPasteError::MissingProtocol { .. }
            | WlPasteError::WaylandConnection(_)
            | WlPasteError::SocketOpenError(_)
            | WlPasteError::NoSeats
    )
}

struct FlagOnDrop {
    flag: Arc<AtomicBool>,
    value: bool,
}

impl Drop for FlagOnDrop {
    fn drop(&mut self) {
        self.flag.store(self.value, Ordering::Release);
    }
}

fn wayland_copy(
    content: Content,
    clipboard: WlCopyClipboardType,
) -> Result<Arc<AtomicBool>, WlCopyError> {
    let ownership_lost = Arc::new(AtomicBool::new(false));
    let thread_lost = ownership_lost.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), WlCopyError>>(1);

    // `PreparedCopy` is !Send and must be prepared on the background serving thread.
    // When a subsequent copy claims the Wayland selection, the compositor sends
    // `Event::Cancelled` to the previous data source so `prepared.serve()` returns
    // and flips `ownership_lost` to `true`.
    thread::Builder::new()
        .name("sambler-wl-clip".into())
        .spawn(move || {
            let _lost_guard = FlagOnDrop {
                flag: thread_lost,
                value: true,
            };
            let mut opts = WlCopyOptions::new();
            opts.clipboard(clipboard);
            opts.seat(WlCopySeat::All);
            opts.foreground(true);
            // Adds `x-kde-passwordManagerHint = secret`.
            opts.sensitive(content.private);
            // The usual aliases are for plain text: never offer HTML or a file
            // list as such.
            let plain = content.formats.first().is_some_and(|(m, _)| m == TEXT_MIME);
            opts.omit_additional_text_mime_types(!plain);

            let sources = content
                .formats
                .iter()
                .map(|(mime, bytes)| MimeSource {
                    source: Source::Bytes(bytes.as_slice().into()),
                    mime_type: WlCopyMimeType::Specific(mime.clone()),
                })
                .collect();
            drop(content);

            match opts.prepare_copy_multi(sources) {
                Ok(prepared) => {
                    let _ = ready_tx.send(Ok(()));
                    let _ = prepared.serve();
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            }
        })
        .map_err(WlCopyError::SocketOpenError)?;

    match ready_rx.recv_timeout(Duration::from_millis(500)) {
        Ok(Ok(())) => Ok(ownership_lost),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(WlCopyError::NoSeats),
    }
}

/// Take the dictated text back from the Wayland PRIMARY selection, unless
/// something else was selected since (`lost`).
fn release_wayland_primary(lost: Option<&AtomicBool>) {
    if lost.is_some_and(|lost| !lost.load(Ordering::Acquire)) {
        let _ = wl_clipboard_rs::copy::clear(WlCopyClipboardType::Primary, WlCopySeat::All);
    }
}

/// Progress of a snapshot thread, format by format.
enum ReadStep {
    Unavailable,
    Empty,
    Format(String, Zeroizing<Vec<u8>>),
}

fn wayland_snapshot(timeout: Duration) -> WaylandReadOutcome {
    let (tx, rx) = mpsc::channel::<ReadStep>();
    let spawned = thread::Builder::new()
        .name("sambler-wl-snap".into())
        .spawn(move || read_wayland_formats(&tx));
    if spawned.is_err() {
        return WaylandReadOutcome::Unavailable;
    }
    collect_snapshot(&rx, timeout)
}

fn read_wayland_formats(tx: &mpsc::Sender<ReadStep>) {
    let (clipboard, seat) = (WlPasteClipboardType::Regular, WlPasteSeat::Unspecified);
    let offered = match wl_clipboard_rs::paste::get_mime_types_ordered(clipboard, seat) {
        Ok(offered) => offered,
        Err(WlPasteError::ClipboardEmpty) => {
            let _ = tx.send(ReadStep::Empty);
            return;
        }
        Err(ref err) if is_wayland_paste_unavailable(err) => {
            let _ = tx.send(ReadStep::Unavailable);
            return;
        }
        Err(_) => return,
    };
    if !offers_data(&offered) {
        let _ = tx.send(ReadStep::Empty);
        return;
    }
    let mut left = MAX_SNAPSHOT_BYTES;
    for name in formats_to_save(&offered) {
        let Ok((pipe, _)) =
            wl_clipboard_rs::paste::get_contents(clipboard, seat, WlPasteMimeType::Specific(&name))
        else {
            continue;
        };
        let mut bytes = Zeroizing::new(Vec::new());
        // One byte more than allowed tells "too big" from "just fits".
        match pipe.take(left as u64 + 1).read_to_end(&mut bytes) {
            Ok(size) if size <= left => left -= size,
            _ => continue,
        }
        // The other side stops listening at the deadline.
        if tx.send(ReadStep::Format(name, bytes)).is_err() {
            return;
        }
    }
}

/// Gather formats until the reader is done or the time is up: a slow image
/// conversion must not lose the text that was already read.
fn collect_snapshot(rx: &mpsc::Receiver<ReadStep>, timeout: Duration) -> WaylandReadOutcome {
    let deadline = Instant::now() + timeout;
    let mut content = Content::default();
    while let Ok(step) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match step {
            ReadStep::Unavailable => return WaylandReadOutcome::Unavailable,
            ReadStep::Empty => return WaylandReadOutcome::Snapshot(Content::default()),
            ReadStep::Format(name, bytes) => content.add(&name, bytes),
        }
    }
    if content.formats.is_empty() {
        WaylandReadOutcome::Unsaved
    } else {
        WaylandReadOutcome::Snapshot(content)
    }
}

// ---------------------------------------------------------------- pure-Rust X11 clipboard

struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
}

impl WakePipe {
    fn new() -> Option<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe(2)`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: `pipe(2)` succeeded and returned two owned open file descriptors.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_nonblocking(read_fd.as_raw_fd());
        set_nonblocking(write_fd.as_raw_fd());
        Some(Self { read_fd, write_fd })
    }

    fn raw_read_fd(&self) -> RawFd {
        self.read_fd.as_raw_fd()
    }

    fn wake(&self) {
        let byte = 1u8;
        // SAFETY: `write_fd` is a valid open non-blocking pipe descriptor.
        let _ = unsafe {
            libc::write(
                self.write_fd.as_raw_fd(),
                (&byte as *const u8).cast::<libc::c_void>(),
                1,
            )
        };
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: `read_fd` is a valid open non-blocking pipe descriptor.
            let n = unsafe {
                libc::read(
                    self.read_fd.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
        }
    }
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: `fcntl(F_GETFL/F_SETFL)` on a valid descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

struct X11Atoms {
    clipboard: Atom,
    targets: Atom,
    utf8_string: Atom,
    text_plain_utf8: Atom,
    text_plain: Atom,
    string: Atom,
    kde_password_hint: Atom,
    primary: Atom,
    sel_prop: Atom,
    incr: Atom,
}

impl X11Atoms {
    fn intern(conn: &RustConnection) -> Option<Self> {
        let intern = |name: &[u8]| -> Option<Atom> {
            conn.intern_atom(false, name)
                .ok()?
                .reply()
                .ok()
                .map(|r| r.atom)
        };
        Some(Self {
            clipboard: intern(b"CLIPBOARD")?,
            targets: intern(b"TARGETS")?,
            utf8_string: intern(b"UTF8_STRING")?,
            text_plain_utf8: intern(b"text/plain;charset=utf-8")?,
            text_plain: intern(b"text/plain")?,
            string: AtomEnum::STRING.into(),
            kde_password_hint: intern(PASSWORD_MANAGER_HINT_MIME.as_bytes())?,
            primary: AtomEnum::PRIMARY.into(),
            sel_prop: intern(b"_SAMBLER_CLIPBOARD_DATA")?,
            incr: intern(b"INCR")?,
        })
    }
}

enum X11Cmd {
    Set {
        content: Content,
        with_primary: bool,
        reply: mpsc::SyncSender<Result<(), ClipboardError>>,
    },
    /// Replace our own content (or drop it when empty); never someone else's.
    ReplaceIfOwner {
        content: Content,
        reply: mpsc::SyncSender<()>,
    },
    ReleasePrimary,
    Read {
        timeout: Duration,
        reply: mpsc::SyncSender<Option<Content>>,
    },
}

#[derive(Clone)]
struct X11ClipboardWorker {
    tx: mpsc::Sender<X11Cmd>,
    wake: Arc<WakePipe>,
    alive: Arc<AtomicBool>,
}

impl X11ClipboardWorker {
    fn spawn(served_count: Arc<AtomicU64>) -> Option<Self> {
        let wake = Arc::new(WakePipe::new()?);
        let worker_wake = wake.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = alive.clone();
        let (tx, rx) = mpsc::channel::<X11Cmd>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);

        thread::Builder::new()
            .name("sambler-x11-clip".into())
            .spawn(move || {
                let _alive_guard = FlagOnDrop {
                    flag: worker_alive,
                    value: false,
                };
                let Ok((conn, screen_num)) = x11rb::connect(None) else {
                    let _ = ready_tx.send(false);
                    return;
                };
                let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
                    let _ = ready_tx.send(false);
                    return;
                };
                let Ok(owner_win) = conn.generate_id() else {
                    let _ = ready_tx.send(false);
                    return;
                };
                if conn
                    .create_window(
                        0,
                        owner_win,
                        root,
                        0,
                        0,
                        1,
                        1,
                        0,
                        WindowClass::INPUT_ONLY,
                        0,
                        &CreateWindowAux::new(),
                    )
                    .is_err()
                    || conn.flush().is_err()
                {
                    let _ = ready_tx.send(false);
                    return;
                }
                let Some(atoms) = X11Atoms::intern(&conn) else {
                    let _ = ready_tx.send(false);
                    return;
                };
                if ready_tx.send(true).is_err() {
                    return;
                }

                run_x11_clipboard_loop(&conn, owner_win, &atoms, rx, &worker_wake, &served_count);
            })
            .ok()?;

        match ready_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(true) => Some(Self { tx, wake, alive }),
            _ => None,
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn set(&self, content: Content, with_primary: bool) -> Result<(), ClipboardError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(X11Cmd::Set {
                content,
                with_primary,
                reply: reply_tx,
            })
            .map_err(|_| ClipboardError::Other)?;
        self.wake.wake();
        reply_rx
            .recv_timeout(X11_CMD_TIMEOUT)
            .unwrap_or(Err(ClipboardError::Busy))
    }

    fn replace_if_owner(&self, content: Content) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .send(X11Cmd::ReplaceIfOwner {
                content,
                reply: reply_tx,
            })
            .is_ok()
        {
            self.wake.wake();
            let _ = reply_rx.recv_timeout(X11_CMD_TIMEOUT);
        }
    }

    fn release_primary(&self) {
        if self.tx.send(X11Cmd::ReleasePrimary).is_ok() {
            self.wake.wake();
        }
    }

    fn read(&self, timeout: Duration) -> Option<Content> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(X11Cmd::Read {
                timeout,
                reply: reply_tx,
            })
            .ok()?;
        self.wake.wake();
        reply_rx
            .recv_timeout(timeout + Duration::from_millis(100))
            .ok()
            .flatten()
    }
}

/// What Sambler currently serves, per selection.
#[derive(Default)]
struct Owned {
    clipboard: Option<OwnedSelection>,
    primary: Option<OwnedSelection>,
}

struct OwnedSelection {
    content: Content,
    /// Target of each format of `content`.
    targets: Vec<Atom>,
}

impl OwnedSelection {
    fn new(conn: &RustConnection, content: Content) -> Option<Self> {
        let targets = content
            .formats
            .iter()
            .map(|(name, _)| intern_atom(conn, name))
            .collect::<Option<_>>()?;
        Some(Self { content, targets })
    }

    fn text(&self) -> Option<&[u8]> {
        self.content
            .formats
            .first()
            .filter(|(name, _)| name == TEXT_MIME)
            .map(|(_, bytes)| bytes.as_slice())
    }

    fn offered_targets(&self, atoms: &X11Atoms) -> Vec<Atom> {
        let mut targets = vec![atoms.targets];
        if self.text().is_some() {
            targets.extend([
                atoms.utf8_string,
                atoms.text_plain_utf8,
                atoms.text_plain,
                atoms.string,
            ]);
        }
        for &target in &self.targets {
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        if self.content.private {
            targets.push(atoms.kde_password_hint);
        }
        targets
    }

    fn is_text_target(target: Atom, atoms: &X11Atoms) -> bool {
        [
            atoms.utf8_string,
            atoms.text_plain_utf8,
            atoms.text_plain,
            atoms.string,
        ]
        .contains(&target)
    }

    /// Payload for one data target.
    fn payload(&self, target: Atom, atoms: &X11Atoms) -> Option<Zeroizing<Vec<u8>>> {
        if target == atoms.string {
            return self.text().map(to_latin1);
        }
        if Self::is_text_target(target, atoms) {
            return self.text().map(|text| Zeroizing::new(text.to_vec()));
        }
        if target == atoms.kde_password_hint {
            return self
                .content
                .private
                .then(|| Zeroizing::new(PASSWORD_MANAGER_HINT_VALUE.to_vec()));
        }
        let index = self.targets.iter().position(|&t| t == target)?;
        self.content
            .formats
            .get(index)
            .map(|(_, bytes)| bytes.clone())
    }
}

fn intern_atom(conn: &RustConnection, name: &str) -> Option<Atom> {
    Some(
        conn.intern_atom(false, name.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom,
    )
}

fn drain_x11_events(
    conn: &RustConnection,
    atoms: &X11Atoms,
    owned: &mut Owned,
    served_count: &AtomicU64,
) -> Result<bool, ()> {
    let mut drained_any = false;
    loop {
        match conn.poll_for_event() {
            Ok(Some(event)) => {
                handle_x11_event(conn, atoms, owned, served_count, event);
                drained_any = true;
            }
            Ok(None) => return Ok(drained_any),
            Err(_) => return Err(()),
        }
    }
}

fn owns_x11_selection(conn: &RustConnection, owner_win: Window, selection: Atom) -> bool {
    conn.get_selection_owner(selection)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.owner == owner_win)
}

fn run_x11_clipboard_loop(
    conn: &RustConnection,
    owner_win: Window,
    atoms: &X11Atoms,
    rx: mpsc::Receiver<X11Cmd>,
    wake: &WakePipe,
    served_count: &AtomicU64,
) {
    let x11_fd = conn.stream().as_raw_fd();
    let wake_fd = wake.raw_read_fd();
    let mut owned = Owned::default();

    loop {
        // Drain any already-buffered X11 events first.
        if drain_x11_events(conn, atoms, &mut owned, served_count).is_err() {
            break;
        }

        // Process queued commands.
        wake.drain();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(X11Cmd::Set {
                    content,
                    with_primary,
                    reply,
                }) => {
                    let result =
                        set_x11_content(conn, owner_win, atoms, &mut owned, content, with_primary);
                    let _ = reply.try_send(result);
                }
                Ok(X11Cmd::ReplaceIfOwner { content, reply }) => {
                    release_x11_selection(conn, owner_win, atoms.primary, &mut owned.primary);
                    replace_x11_clipboard(conn, owner_win, atoms, &mut owned, content);
                    let _ = reply.try_send(());
                }
                Ok(X11Cmd::ReleasePrimary) => {
                    release_x11_selection(conn, owner_win, atoms.primary, &mut owned.primary);
                }
                Ok(X11Cmd::Read { timeout, reply }) => {
                    let content = read_x11_clipboard(
                        conn,
                        owner_win,
                        atoms,
                        &mut owned,
                        served_count,
                        timeout,
                    );
                    let _ = reply.try_send(content);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if disconnected {
            break;
        }

        // CRITICAL: X11 replies read while handling commands above (such as
        // `get_selection_owner().reply()`) can pull subsequent X11 events
        // (`SelectionRequest`, `SelectionClear`) into `x11rb`'s internal buffer
        // while draining the kernel socket. Drain `poll_for_event()` again
        // immediately before `libc::poll(-1)` so buffered events never stall!
        match drain_x11_events(conn, atoms, &mut owned, served_count) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(()) => break,
        }

        // Wait efficiently until either X11 has an event or a command arrives.
        let mut pfds = [
            libc::pollfd {
                fd: x11_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` points to 2 valid `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
    }
}

fn set_x11_content(
    conn: &RustConnection,
    owner_win: Window,
    atoms: &X11Atoms,
    owned: &mut Owned,
    content: Content,
    with_primary: bool,
) -> Result<(), ClipboardError> {
    let primary = if with_primary {
        Some(OwnedSelection::new(conn, content.clone()).ok_or(ClipboardError::Other)?)
    } else {
        None
    };
    let clipboard = OwnedSelection::new(conn, content).ok_or(ClipboardError::Other)?;
    // PRIMARY first: if it fails, the user's clipboard is intact.
    if primary.is_some() {
        claim_x11_selection(conn, owner_win, atoms.primary)?;
        owned.primary = primary;
    }
    let claimed = claim_x11_selection(conn, owner_win, atoms.clipboard);
    if claimed.is_ok() {
        owned.clipboard = Some(clipboard);
    } else {
        release_x11_selection(conn, owner_win, atoms.primary, &mut owned.primary);
    }
    claimed
}

/// Replace what we serve on CLIPBOARD, or give it up when `content` is empty,
/// unless another application owns the selection by now.
fn replace_x11_clipboard(
    conn: &RustConnection,
    owner_win: Window,
    atoms: &X11Atoms,
    owned: &mut Owned,
    content: Content,
) {
    if owned.clipboard.is_some()
        && !content.formats.is_empty()
        && owns_x11_selection(conn, owner_win, atoms.clipboard)
        && let Some(next) = OwnedSelection::new(conn, content)
    {
        owned.clipboard = Some(next);
        // Claim it again so that applications caching the available formats
        // (browsers, GTK) notice the change.
        let _ = claim_x11_selection(conn, owner_win, atoms.clipboard);
    } else {
        release_x11_selection(conn, owner_win, atoms.clipboard, &mut owned.clipboard);
    }
}

fn release_x11_selection(
    conn: &RustConnection,
    owner_win: Window,
    selection: Atom,
    slot: &mut Option<OwnedSelection>,
) {
    if slot.take().is_some() && owns_x11_selection(conn, owner_win, selection) {
        let _ = conn.set_selection_owner(x11rb::NONE, selection, x11rb::CURRENT_TIME);
        let _ = conn.flush();
    }
}

fn claim_x11_selection(
    conn: &RustConnection,
    owner_win: Window,
    selection: Atom,
) -> Result<(), ClipboardError> {
    conn.set_selection_owner(owner_win, selection, x11rb::CURRENT_TIME)
        .map_err(|_| ClipboardError::Other)?;
    conn.flush().map_err(|_| ClipboardError::Other)?;
    let reply = conn
        .get_selection_owner(selection)
        .map_err(|_| ClipboardError::Other)?
        .reply()
        .map_err(|_| ClipboardError::Other)?;
    if reply.owner == owner_win {
        Ok(())
    } else {
        Err(ClipboardError::Busy)
    }
}

fn handle_x11_event(
    conn: &RustConnection,
    atoms: &X11Atoms,
    owned: &mut Owned,
    served_count: &AtomicU64,
    event: X11Event,
) {
    match event {
        X11Event::SelectionRequest(req) => {
            let selection = if req.selection == atoms.clipboard {
                owned.clipboard.as_ref()
            } else if req.selection == atoms.primary {
                owned.primary.as_ref()
            } else {
                None
            };
            serve_selection_request(conn, atoms, selection, served_count, &req);
        }
        // The event may predate our latest claim: ask who owns it now.
        X11Event::SelectionClear(ev) if !owns_x11_selection(conn, ev.owner, ev.selection) => {
            if ev.selection == atoms.clipboard {
                owned.clipboard = None;
            } else if ev.selection == atoms.primary {
                owned.primary = None;
            }
        }
        _ => {}
    }
}

fn serve_selection_request(
    conn: &RustConnection,
    atoms: &X11Atoms,
    owned: Option<&OwnedSelection>,
    served_count: &AtomicU64,
    req: &SelectionRequestEvent,
) {
    let mut notify_property = x11rb::NONE;

    if let Some(selection) = owned {
        let prop = if req.property == x11rb::NONE {
            req.target
        } else {
            req.property
        };

        let wrote = if req.target == atoms.targets {
            conn.change_property32(
                PropMode::REPLACE,
                req.requestor,
                prop,
                AtomEnum::ATOM,
                &selection.offered_targets(atoms),
            )
            .is_ok()
        } else {
            selection.payload(req.target, atoms).is_some_and(|bytes| {
                conn.change_property8(PropMode::REPLACE, req.requestor, prop, req.target, &bytes)
                    .is_ok()
            })
        };

        if wrote {
            notify_property = prop;
            if OwnedSelection::is_text_target(req.target, atoms) {
                served_count.fetch_add(1, Ordering::Release);
            }
        }
    }

    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: req.time,
        requestor: req.requestor,
        selection: req.selection,
        target: req.target,
        property: notify_property,
    };
    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
    let _ = conn.flush();
}

fn read_x11_clipboard(
    conn: &RustConnection,
    owner_win: Window,
    atoms: &X11Atoms,
    owned: &mut Owned,
    served_count: &AtomicU64,
    timeout: Duration,
) -> Option<Content> {
    let current_owner = conn
        .get_selection_owner(atoms.clipboard)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if current_owner == x11rb::NONE {
        return Some(Content::default());
    }
    if current_owner == owner_win {
        let own = owned.clipboard.as_ref();
        return Some(own.map(|own| own.content.clone()).unwrap_or_default());
    }

    // A window of its own per snapshot: destroying it ends any transfer still
    // in progress, which could otherwise write into the next snapshot.
    let requestor = conn.generate_id().ok()?;
    conn.create_window(
        0,
        requestor,
        owner_win,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?;
    let mut reader = X11Reader {
        conn,
        atoms,
        owned,
        served_count,
        requestor,
        deadline: Instant::now() + timeout,
    };
    let content = reader.read_all();
    let _ = conn.destroy_window(requestor);
    let _ = conn.flush();
    content
}

/// Reads another application's CLIPBOARD while still serving our own events.
struct X11Reader<'a> {
    conn: &'a RustConnection,
    atoms: &'a X11Atoms,
    owned: &'a mut Owned,
    served_count: &'a AtomicU64,
    requestor: Window,
    deadline: Instant,
}

/// Property type and content.
type TypedBytes = (Atom, Zeroizing<Vec<u8>>);

/// The deadline passed, or the X connection failed.
struct ReadAborted;

impl X11Reader<'_> {
    /// Every worthwhile format received before the deadline; `None` when there
    /// is content but nothing could be read.
    fn read_all(&mut self) -> Option<Content> {
        let mut content = Content::default();
        let nothing_offered = self.read_into(&mut content).is_ok_and(|data| !data);
        (nothing_offered || !content.formats.is_empty()).then_some(content)
    }

    /// Whether the owner offers any data.
    fn read_into(&mut self, content: &mut Content) -> Result<bool, ReadAborted> {
        let offered = self.offered()?;
        let names: Vec<String> = offered.iter().map(|(name, _)| name.clone()).collect();
        for name in formats_to_save(&names) {
            if let Some(&(_, target)) = offered.iter().find(|(offer, _)| *offer == name) {
                self.read_format(&name, target, content)?;
            }
        }
        if offered.is_empty() {
            // Very old applications answer without announcing `TARGETS`.
            for (name, target) in [
                ("UTF8_STRING", self.atoms.utf8_string),
                ("STRING", self.atoms.string),
            ] {
                if content.formats.is_empty() {
                    self.read_format(name, target, content)?;
                }
            }
            return Ok(!content.formats.is_empty());
        }
        Ok(offers_data(&names))
    }

    fn read_format(
        &mut self,
        name: &str,
        target: Atom,
        content: &mut Content,
    ) -> Result<(), ReadAborted> {
        let left = MAX_SNAPSHOT_BYTES - content.size();
        if let Some((kind, bytes)) = self.convert(target, left)? {
            let latin1 = is_plain_text(name) && kind == self.atoms.string;
            content.add(name, if latin1 { from_latin1(&bytes) } else { bytes });
        }
        Ok(())
    }

    /// Names and atoms of the offered formats.
    fn offered(&mut self) -> Result<Vec<(String, Atom)>, ReadAborted> {
        let Some((_, bytes)) = self.convert(self.atoms.targets, 64 * 1024)? else {
            return Ok(Vec::new());
        };
        // Send every request before waiting for the first answer.
        let cookies: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&raw| u32::from_ne_bytes(raw))
            .filter_map(|atom| Some((atom, self.conn.get_atom_name(atom).ok()?)))
            .collect();
        Ok(cookies
            .into_iter()
            .filter_map(|(atom, cookie)| {
                let name = String::from_utf8(cookie.reply().ok()?.name).ok()?;
                Some((name, atom))
            })
            .collect())
    }

    /// Type and bytes of the selection as `target`; `None` when the owner
    /// refuses it or when it exceeds `limit`.
    fn convert(&mut self, target: Atom, limit: usize) -> Result<Option<TypedBytes>, ReadAborted> {
        self.conn
            .convert_selection(
                self.requestor,
                self.atoms.clipboard,
                target,
                self.atoms.sel_prop,
                x11rb::CURRENT_TIME,
            )
            .map_err(|_| ReadAborted)?;
        self.conn.flush().map_err(|_| ReadAborted)?;
        let property = loop {
            if let X11Event::SelectionNotify(ev) = self.next_event()?
                && ev.requestor == self.requestor
                && ev.selection == self.atoms.clipboard
                && ev.target == target
            {
                break ev.property;
            }
        };
        if property == x11rb::NONE {
            return Ok(None);
        }
        let Some((kind, bytes)) = self.take_property(property, limit)? else {
            return Ok(None);
        };
        if kind != self.atoms.incr {
            return Ok(Some((kind, bytes)));
        }

        // ICCCM incremental transfer: having deleted the property asks for the
        // first chunk, and so on until an empty one.
        let mut data = Zeroizing::new(Vec::new());
        let mut kind = x11rb::NONE;
        let mut fits = true;
        loop {
            match self.next_event()? {
                X11Event::PropertyNotify(ev)
                    if ev.window == self.requestor
                        && ev.atom == property
                        && ev.state == Property::NEW_VALUE => {}
                _ => continue,
            }
            // Oversized content is still drained, so the next format is clean.
            match self.take_property(property, limit)? {
                Some((_, chunk)) if chunk.is_empty() => break,
                Some((chunk_kind, chunk)) if fits && chunk.len() <= limit - data.len() => {
                    kind = chunk_kind;
                    data.extend_from_slice(&chunk);
                }
                _ => fits = false,
            }
        }
        Ok(fits.then_some((kind, data)))
    }

    /// Read and delete a property; `None` when it exceeds `limit`.
    fn take_property(
        &self,
        property: Atom,
        limit: usize,
    ) -> Result<Option<TypedBytes>, ReadAborted> {
        let words = u32::try_from(limit / 4 + 1).unwrap_or(u32::MAX);
        let reply = self
            .conn
            .get_property(true, self.requestor, property, AtomEnum::ANY, 0, words)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .ok_or(ReadAborted)?;
        let bytes = Zeroizing::new(reply.value);
        if reply.bytes_after != 0 {
            // Not deleted by the server in this case.
            let _ = self.conn.delete_property(self.requestor, property);
            let _ = self.conn.flush();
            return Ok(None);
        }
        Ok((bytes.len() <= limit).then_some((reply.type_, bytes)))
    }

    /// Next event for the requestor window; ours are served on the way.
    fn next_event(&mut self) -> Result<X11Event, ReadAborted> {
        loop {
            while let Some(event) = self.conn.poll_for_event().map_err(|_| ReadAborted)? {
                if matches!(
                    event,
                    X11Event::SelectionNotify(_) | X11Event::PropertyNotify(_)
                ) {
                    return Ok(event);
                }
                handle_x11_event(self.conn, self.atoms, self.owned, self.served_count, event);
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ReadAborted);
            }
            let mut pfd = libc::pollfd {
                fd: self.conn.stream().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Rounded up, or the last millisecond would spin.
            let timeout_ms = remaining.as_millis() as libc::c_int + 1;
            // SAFETY: `pfd` is a valid single-element pollfd.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Err(ReadAborted);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_debug_is_redacted() {
        let secret = "super-secret-dictated-text";
        let snap = ClipboardSnapshot {
            content: Content::dictated(secret),
        };
        let rendered = format!("{snap:?}");
        assert!(!rendered.contains(secret));
        assert_eq!(rendered, "ClipboardSnapshot(..)");
    }

    #[test]
    fn rejects_nul_bytes_without_mutating_clipboard() {
        let clip = LinuxClipboard::new();
        assert_eq!(clip.copy_private("abc\0def"), Err(ClipboardError::Other));
        assert_eq!(
            clip.write_transient_guarded("abc\0def", false).err(),
            Some(ClipboardError::Other)
        );
    }

    #[test]
    fn transient_guard_checks_generation_and_wayland_ownership_loss() {
        let clip = LinuxClipboard::new();
        let lost = Arc::new(AtomicBool::new(false));
        let guard = TransientGuard {
            generation: 0,
            backend: WriteBackend::Wayland,
            wayland_ownership_lost: Some(lost.clone()),
            wayland_primary_lost: None,
        };
        assert!(clip.is_still_owner(&guard));

        lost.store(true, Ordering::Release);
        assert!(!clip.is_still_owner(&guard));

        lost.store(false, Ordering::Release);
        assert!(clip.is_still_owner(&guard));

        clip.generation.fetch_add(1, Ordering::AcqRel);
        assert!(!clip.is_still_owner(&guard));
    }

    fn names(offered: &[&str]) -> Vec<String> {
        let offered: Vec<String> = offered.iter().map(|&name| name.to_owned()).collect();
        formats_to_save(&offered)
    }

    #[test]
    fn snapshots_keep_text_files_and_one_image() {
        // Text copied from a browser: aliases collapse into one plain text.
        assert_eq!(
            names(&[
                "TARGETS",
                "text/html",
                "text/plain",
                "UTF8_STRING",
                "STRING"
            ]),
            ["UTF8_STRING", "text/html"]
        );
        assert_eq!(names(&["STRING", "COMPOUND_TEXT"]), ["STRING"]);
        // Files copied from a file manager.
        assert_eq!(
            names(&[
                "x-special/gnome-copied-files",
                "text/uri-list",
                TEXT_MIME,
                "application/x-kde-cutselection"
            ]),
            [
                TEXT_MIME,
                "text/uri-list",
                "x-special/gnome-copied-files",
                "application/x-kde-cutselection"
            ]
        );
        // Images: PNG rather than every on-demand conversion.
        assert_eq!(
            names(&["image/bmp", "image/jpeg", "image/png", "image/svg+xml"]),
            ["image/png", "image/svg+xml"]
        );
        assert_eq!(names(&["image/jpeg", "image/webp"]), ["image/jpeg"]);
        // A password manager's own hint is saved with its text.
        assert_eq!(
            names(&["text/plain", PASSWORD_MANAGER_HINT_MIME]),
            [PASSWORD_MANAGER_HINT_MIME, "text/plain"]
        );
        // An application's private format, only when there is nothing better.
        assert_eq!(
            names(&["TARGETS", "TIMESTAMP", "application/x-unknown"]),
            ["application/x-unknown"]
        );
        assert_eq!(
            names(&["application/x-unknown", "text/plain"]),
            ["text/plain"]
        );
    }

    #[test]
    fn a_selection_without_data_counts_as_empty() {
        let offers =
            |names: &[&str]| offers_data(&names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>());
        assert!(!offers(&[]));
        assert!(!offers(&["TARGETS", "TIMESTAMP", "MULTIPLE"]));
        assert!(!offers(&[PASSWORD_MANAGER_HINT_MIME]));
        assert!(offers(&["TARGETS", "image/png"]));
        assert!(offers(&["PIXMAP"]));
    }

    fn bytes(data: &[u8]) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(data.to_vec())
    }

    #[test]
    fn only_content_that_was_private_is_restored_as_private() {
        let mut ordinary = Content::default();
        ordinary.add("text/html", bytes(b"<b>x</b>"));
        ordinary.add("UTF8_STRING", bytes(b"x"));
        assert!(!ordinary.private);
        // Plain text comes first, under its canonical name.
        assert_eq!(ordinary.formats[0].0, TEXT_MIME);
        assert_eq!(ordinary.size(), 9);

        let mut secret = Content::default();
        secret.add(PASSWORD_MANAGER_HINT_MIME, bytes(b"secret"));
        secret.add("text/plain", bytes(b"hunter2"));
        assert!(secret.private);
        assert_eq!(secret.formats.len(), 1);

        assert!(Content::dictated("x").private);
    }

    #[test]
    fn string_target_is_latin1() {
        assert_eq!(to_latin1("Été ñ".as_bytes()).as_slice(), b"\xc9t\xe9 \xf1");
        assert_eq!(
            to_latin1("l’œuf… «\u{202f}où\u{202f}» 日".as_bytes()).as_slice(),
            b"l'oeuf... \xab\xa0o\xf9\xa0\xbb ?"
        );
        assert_eq!(from_latin1(b"\xc9t\xe9").as_slice(), "Été".as_bytes());
    }

    #[test]
    fn a_slow_format_does_not_lose_the_ones_already_read() {
        let (tx, rx) = mpsc::channel();
        tx.send(ReadStep::Format("text/plain".into(), bytes(b"kept")))
            .unwrap();
        // `tx` stays open, as during a slow image conversion.
        let WaylandReadOutcome::Snapshot(content) =
            collect_snapshot(&rx, Duration::from_millis(20))
        else {
            panic!("the text was read in time");
        };
        assert_eq!(content.formats.len(), 1);
        assert!(matches!(
            collect_snapshot(&rx, Duration::from_millis(5)),
            WaylandReadOutcome::Unsaved
        ));
        tx.send(ReadStep::Empty).unwrap();
        assert!(matches!(
            collect_snapshot(&rx, Duration::from_millis(20)),
            WaylandReadOutcome::Snapshot(content) if content.formats.is_empty()
        ));
    }

    /// Two independent X11 clients: a "user application" and Sambler.
    /// Run alone, with `WAYLAND_DISPLAY` unset: `xvfb-run cargo test -- --ignored x11_clipboard`.
    #[test]
    #[ignore = "needs an X server; replaces its clipboard"]
    fn live_x11_clipboard_restores_images_files_and_long_transfers() {
        let timeout = Duration::from_secs(5);
        let worker = || X11ClipboardWorker::spawn(Arc::default()).expect("X server");
        let (user, sambler) = (worker(), worker());
        let image: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut original = Content::default();
        for (name, data) in [
            (TEXT_MIME, "déjà".as_bytes()),
            ("text/uri-list", b"file:///tmp/a.png\r\n"),
            ("image/png", &image),
        ] {
            original.add(name, bytes(data));
        }
        user.set(original.clone(), false).unwrap();
        let saved = sambler.read(timeout).expect("snapshot");
        assert!(saved.formats == original.formats && !saved.private);

        // While the dictation is pasted, both selections carry it, privately.
        sambler.set(Content::dictated("dictée"), true).unwrap();
        let pasted = user.read(timeout).expect("dictation");
        assert_eq!(pasted.formats[0].1.as_slice(), "dictée".as_bytes());
        assert!(pasted.private);

        sambler.replace_if_owner(saved);
        let restored = user.read(timeout).expect("restored");
        assert!(restored.formats == original.formats);
        assert!(!restored.private, "user content must not become secret");

        // A copy made meanwhile is never overwritten.
        user.set(original, false).unwrap();
        sambler.replace_if_owner(Content::default());
        assert!(sambler.read(timeout).is_some_and(|c| c.formats.len() == 3));

        // xclip sends anything above a quarter of the request limit by INCR.
        let long = "é".repeat(3_000_000);
        let mut xclip = std::process::Command::new("xclip")
            .args(["-selection", "clipboard", "-quiet"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("xclip");
        let mut stdin = xclip.stdin.take().unwrap();
        std::io::Write::write_all(&mut stdin, long.as_bytes()).unwrap();
        drop(stdin);
        thread::sleep(Duration::from_millis(500));
        let content = sambler.read(timeout);
        // Beyond the size limit: refused, without hanging or partial content.
        let too_long = "é".repeat(MAX_SNAPSHOT_BYTES / 2 + 1);
        let _ = xclip.kill();
        let _ = xclip.wait();
        assert!(content.is_some_and(|c| c.formats[0].1.as_slice() == long.as_bytes()));
        user.set(Content::dictated(&too_long), false).unwrap();
        assert!(sambler.read(timeout).is_none());
    }

    /// Run alone under a wlroots compositor (`WLR_BACKENDS=headless sway`), with
    /// `DISPLAY` unset: `cargo test -- --ignored live_wayland_clipboard`.
    #[test]
    #[ignore = "needs a Wayland compositor with data-control; replaces its clipboard"]
    fn live_wayland_clipboard_restores_images_and_files_without_a_hint() {
        use wl_clipboard_rs::paste::{get_contents, get_mime_types};
        let (regular, seat) = (WlPasteClipboardType::Regular, WlPasteSeat::Unspecified);
        let read = |clipboard, mime| {
            let (mut pipe, _) =
                get_contents(clipboard, seat, WlPasteMimeType::Specific(mime)).ok()?;
            let mut out = Vec::new();
            pipe.read_to_end(&mut out).ok()?;
            Some(out)
        };
        let settle = || thread::sleep(Duration::from_millis(100));
        let clipboard = LinuxClipboard::new();
        let image: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();

        for (name, data, with_text) in [
            ("text/uri-list", b"file:///tmp/a.png\r\n".as_slice(), true),
            ("image/png", &image, false),
        ] {
            let mut original = Content::default();
            original.add(name, bytes(data));
            if with_text {
                original.add("text/plain", bytes(b"/tmp/a.png"));
            }
            wayland_copy(original, WlCopyClipboardType::Regular).unwrap();
            settle();
            let snapshot = clipboard.snapshot().expect("snapshot");
            let guard = clipboard.write_transient_guarded("dictée", true).unwrap();
            settle();
            for selection in [regular, WlPasteClipboardType::Primary] {
                assert_eq!(read(selection, TEXT_MIME).unwrap(), "dictée".as_bytes());
            }
            let offered = get_mime_types(regular, seat).unwrap();
            assert!(offered.contains(PASSWORD_MANAGER_HINT_MIME));

            clipboard.restore_if_still_owner(snapshot, &guard);
            settle();
            assert_eq!(read(regular, name).as_deref(), Some(data));
            let offered = get_mime_types(regular, seat).unwrap();
            assert!(!offered.contains(PASSWORD_MANAGER_HINT_MIME));
            assert_eq!(offered.contains(TEXT_MIME), with_text, "{offered:?}");
            // The dictation does not linger in the primary selection.
            assert!(read(WlPasteClipboardType::Primary, TEXT_MIME).is_none());
        }

        // An empty clipboard comes back empty.
        wl_clipboard_rs::copy::clear(WlCopyClipboardType::Regular, WlCopySeat::All).unwrap();
        settle();
        let snapshot = clipboard.snapshot().expect("empty snapshot");
        let guard = clipboard.write_transient_guarded("dictée", false).unwrap();
        settle();
        clipboard.restore_if_still_owner(snapshot, &guard);
        settle();
        assert!(matches!(
            get_mime_types(regular, seat),
            Err(WlPasteError::ClipboardEmpty)
        ));
    }
}
