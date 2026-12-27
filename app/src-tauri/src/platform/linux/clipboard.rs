//! Linux private clipboard (Wayland `ext/wlr-data-control` + pure-Rust X11 `CLIPBOARD`).
//!
//! Privacy rules:
//! - Dictated text is never logged or exposed in `Debug` output.
//! - Every private or transient write advertises `x-kde-passwordManagerHint`
//!   with value `"secret"` so KDE Klipper and compatible clipboard managers
//!   exclude it from history.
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
            SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window,
            WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as X11WrapperExt,
};
use zeroize::Zeroizing;

const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";
const PASSWORD_MANAGER_HINT_VALUE: &[u8] = b"secret";
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(200);
const X11_CMD_TIMEOUT: Duration = Duration::from_millis(400);

/// Saved user clipboard content before a transient paste insertion.
pub(crate) struct ClipboardSnapshot {
    content: SnapshotContent,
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
}

enum SnapshotContent {
    Empty,
    Text {
        bytes: Zeroizing<Vec<u8>>,
        mime: String,
    },
}

pub struct LinuxClipboard {
    /// Monotonic counter bumped on every write (`copy_private` / `write_transient_guarded`).
    /// Deferred paste restoration checks this counter so it never clobbers a
    /// subsequent explicit user copy or newer dictation.
    generation: Arc<AtomicU64>,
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

    /// Snapshot the current UTF-8 clipboard text (bounded to 200 ms) so
    /// transient paste can restore it afterward.
    pub(crate) fn snapshot(&self) -> Option<ClipboardSnapshot> {
        if has_wayland_display() {
            match wayland_snapshot(SNAPSHOT_TIMEOUT) {
                WaylandReadOutcome::Snapshot(content) => {
                    return Some(ClipboardSnapshot { content });
                }
                WaylandReadOutcome::NonText => return None,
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
    pub(crate) fn write_transient_guarded(
        &self,
        text: &str,
    ) -> Result<TransientGuard, ClipboardError> {
        if text.contains('\0') {
            return Err(ClipboardError::Other);
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (backend, wayland_ownership_lost) = self.write_private_bytes(
            Zeroizing::new(text.as_bytes().to_vec()),
            "text/plain;charset=utf-8",
        )?;
        Ok(TransientGuard {
            generation,
            backend,
            wayland_ownership_lost,
        })
    }

    /// Restore `snapshot` ONLY if Sambler still owns the clipboard selection
    /// for `guard` (both generation match and Wayland/X11 ownership check).
    pub(crate) fn restore_if_still_owner(
        &self,
        snapshot: ClipboardSnapshot,
        guard: &TransientGuard,
    ) {
        if !self.is_still_owner(guard) {
            return;
        }
        match guard.backend {
            WriteBackend::Wayland => match snapshot.content {
                SnapshotContent::Empty => {
                    if let Err(err) =
                        wl_clipboard_rs::copy::clear(WlCopyClipboardType::Regular, WlCopySeat::All)
                        && is_wayland_protocol_fallback_error(&err)
                        && has_x11_display()
                        && let Some(worker) = self.x11_worker()
                    {
                        worker.clear_if_owner();
                    }
                }
                SnapshotContent::Text { bytes, mime } => {
                    if let Err(err) = wayland_copy_private(bytes.clone(), &mime)
                        && is_wayland_protocol_fallback_error(&err)
                        && has_x11_display()
                        && let Some(worker) = self.x11_worker()
                    {
                        worker.restore_if_owner(bytes, true);
                    }
                }
            },
            WriteBackend::X11 => {
                if let Some(worker) = self.x11_worker() {
                    match snapshot.content {
                        SnapshotContent::Empty => {
                            worker.clear_if_owner();
                        }
                        SnapshotContent::Text { bytes, .. } => {
                            worker.restore_if_owner(bytes, true);
                        }
                    }
                }
            }
        }
    }

    /// Clear dictated text from the clipboard ONLY if Sambler still owns the
    /// clipboard selection for `guard` (used when `snapshot()` returned `None`
    /// for non-text clipboard contents such as images/files).
    pub(crate) fn clear_if_still_owner(&self, guard: &TransientGuard) {
        if !self.is_still_owner(guard) {
            return;
        }
        match guard.backend {
            WriteBackend::Wayland => {
                if let Err(err) =
                    wl_clipboard_rs::copy::clear(WlCopyClipboardType::Regular, WlCopySeat::All)
                    && is_wayland_protocol_fallback_error(&err)
                    && has_x11_display()
                    && let Some(worker) = self.x11_worker()
                {
                    worker.clear_if_owner();
                }
            }
            WriteBackend::X11 => {
                if let Some(worker) = self.x11_worker() {
                    worker.clear_if_owner();
                }
            }
        }
    }

    fn write_private_bytes(
        &self,
        bytes: Zeroizing<Vec<u8>>,
        mime: &str,
    ) -> Result<(WriteBackend, Option<Arc<AtomicBool>>), ClipboardError> {
        if has_wayland_display() {
            match wayland_copy_private(bytes.clone(), mime) {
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
            match worker.set(bytes.clone(), true) {
                Ok(()) => return Ok((WriteBackend::X11, None)),
                Err(err) => {
                    // If the worker died mid-call, invalidate and retry once.
                    if !worker.is_alive() {
                        self.drop_dead_x11_worker();
                        if let Some(fresh) = self.x11_worker() {
                            fresh.set(bytes, true)?;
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
        self.write_private_bytes(
            Zeroizing::new(text.as_bytes().to_vec()),
            "text/plain;charset=utf-8",
        )
        .map(|_| ())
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
    Snapshot(SnapshotContent),
    NonText,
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

fn wayland_copy_private(
    bytes: Zeroizing<Vec<u8>>,
    mime: &str,
) -> Result<Arc<AtomicBool>, WlCopyError> {
    let mime_owned = mime.to_owned();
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
            let payload: Box<[u8]> = bytes.as_slice().to_vec().into_boxed_slice();
            drop(bytes);

            let mut opts = WlCopyOptions::new();
            opts.clipboard(WlCopyClipboardType::Regular);
            opts.seat(WlCopySeat::All);
            opts.foreground(true);
            opts.sensitive(true);

            let sources = vec![
                MimeSource {
                    source: Source::Bytes(payload),
                    mime_type: WlCopyMimeType::Specific(mime_owned),
                },
                MimeSource {
                    source: Source::Bytes(PASSWORD_MANAGER_HINT_VALUE.to_vec().into_boxed_slice()),
                    mime_type: WlCopyMimeType::Specific(PASSWORD_MANAGER_HINT_MIME.to_owned()),
                },
            ];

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

fn wayland_snapshot(timeout: Duration) -> WaylandReadOutcome {
    let (tx, rx) = mpsc::sync_channel::<WaylandReadOutcome>(1);
    let spawned = thread::Builder::new()
        .name("sambler-wl-snap".into())
        .spawn(move || {
            let outcome = match wl_clipboard_rs::paste::get_contents(
                WlPasteClipboardType::Regular,
                WlPasteSeat::Unspecified,
                WlPasteMimeType::Text,
            ) {
                Ok((pipe, mime)) => {
                    let mut buf = Zeroizing::new(Vec::new());
                    let mut limited = pipe.take((MAX_SNAPSHOT_BYTES + 1) as u64);
                    match limited.read_to_end(&mut buf) {
                        Ok(n) if n <= MAX_SNAPSHOT_BYTES => {
                            WaylandReadOutcome::Snapshot(SnapshotContent::Text { bytes: buf, mime })
                        }
                        _ => WaylandReadOutcome::NonText,
                    }
                }
                Err(WlPasteError::ClipboardEmpty) => {
                    WaylandReadOutcome::Snapshot(SnapshotContent::Empty)
                }
                Err(WlPasteError::NoMimeType) => WaylandReadOutcome::NonText,
                Err(ref err) if is_wayland_paste_unavailable(err) => {
                    WaylandReadOutcome::Unavailable
                }
                Err(_) => WaylandReadOutcome::NonText,
            };
            let _ = tx.try_send(outcome);
        });

    if spawned.is_err() {
        return WaylandReadOutcome::Unavailable;
    }
    rx.recv_timeout(timeout)
        .unwrap_or(WaylandReadOutcome::NonText)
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
            sel_prop: intern(b"_SAMBLER_CLIPBOARD_DATA")?,
            incr: intern(b"INCR")?,
        })
    }
}

enum X11Cmd {
    Set {
        bytes: Zeroizing<Vec<u8>>,
        private: bool,
        reply: mpsc::SyncSender<Result<(), ClipboardError>>,
    },
    RestoreIfOwner {
        bytes: Zeroizing<Vec<u8>>,
        private: bool,
        reply: mpsc::SyncSender<bool>,
    },
    ClearIfOwner {
        reply: mpsc::SyncSender<bool>,
    },
    Read {
        timeout: Duration,
        reply: mpsc::SyncSender<Option<SnapshotContent>>,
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

    fn set(&self, bytes: Zeroizing<Vec<u8>>, private: bool) -> Result<(), ClipboardError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(X11Cmd::Set {
                bytes,
                private,
                reply: reply_tx,
            })
            .map_err(|_| ClipboardError::Other)?;
        self.wake.wake();
        reply_rx
            .recv_timeout(X11_CMD_TIMEOUT)
            .unwrap_or(Err(ClipboardError::Busy))
    }

    fn restore_if_owner(&self, bytes: Zeroizing<Vec<u8>>, private: bool) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .send(X11Cmd::RestoreIfOwner {
                bytes,
                private,
                reply: reply_tx,
            })
            .is_ok()
        {
            self.wake.wake();
            let _ = reply_rx.recv_timeout(X11_CMD_TIMEOUT);
        }
    }

    fn clear_if_owner(&self) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .send(X11Cmd::ClearIfOwner { reply: reply_tx })
            .is_ok()
        {
            self.wake.wake();
            let _ = reply_rx.recv_timeout(X11_CMD_TIMEOUT);
        }
    }

    fn read(&self, timeout: Duration) -> Option<SnapshotContent> {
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

struct OwnedSelection {
    bytes: Zeroizing<Vec<u8>>,
    private: bool,
}

fn drain_x11_events(
    conn: &RustConnection,
    atoms: &X11Atoms,
    owned: &mut Option<OwnedSelection>,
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

fn is_x11_clipboard_owner(conn: &RustConnection, owner_win: Window, atoms: &X11Atoms) -> bool {
    conn.get_selection_owner(atoms.clipboard)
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
    let mut owned: Option<OwnedSelection> = None;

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
                    bytes,
                    private,
                    reply,
                }) => {
                    let result = claim_x11_clipboard(conn, owner_win, atoms);
                    if result.is_ok() {
                        owned = Some(OwnedSelection { bytes, private });
                    }
                    let _ = reply.try_send(result);
                }
                Ok(X11Cmd::RestoreIfOwner {
                    bytes,
                    private,
                    reply,
                }) => {
                    let restored =
                        if owned.is_some() && is_x11_clipboard_owner(conn, owner_win, atoms) {
                            owned = Some(OwnedSelection { bytes, private });
                            true
                        } else {
                            owned = None;
                            false
                        };
                    let _ = reply.try_send(restored);
                }
                Ok(X11Cmd::ClearIfOwner { reply }) => {
                    let cleared =
                        if owned.is_some() && is_x11_clipboard_owner(conn, owner_win, atoms) {
                            owned = None;
                            let _ = conn.set_selection_owner(
                                x11rb::NONE,
                                atoms.clipboard,
                                x11rb::CURRENT_TIME,
                            );
                            let _ = conn.flush();
                            true
                        } else {
                            owned = None;
                            false
                        };
                    let _ = reply.try_send(cleared);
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

fn claim_x11_clipboard(
    conn: &RustConnection,
    owner_win: Window,
    atoms: &X11Atoms,
) -> Result<(), ClipboardError> {
    conn.set_selection_owner(owner_win, atoms.clipboard, x11rb::CURRENT_TIME)
        .map_err(|_| ClipboardError::Other)?;
    conn.flush().map_err(|_| ClipboardError::Other)?;
    let reply = conn
        .get_selection_owner(atoms.clipboard)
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
    owned: &mut Option<OwnedSelection>,
    served_count: &AtomicU64,
    event: X11Event,
) {
    match event {
        X11Event::SelectionRequest(req) => {
            serve_selection_request(conn, atoms, owned.as_ref(), served_count, &req);
        }
        X11Event::SelectionClear(ev) if ev.selection == atoms.clipboard => {
            *owned = None;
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

    if req.selection == atoms.clipboard
        && let Some(selection) = owned
    {
        let prop = if req.property == x11rb::NONE {
            req.target
        } else {
            req.property
        };

        let mut served_text = false;
        let wrote = if req.target == atoms.targets {
            let mut targets = vec![
                atoms.targets,
                atoms.utf8_string,
                atoms.text_plain_utf8,
                atoms.text_plain,
                atoms.string,
            ];
            if selection.private {
                targets.push(atoms.kde_password_hint);
            }
            conn.change_property32(
                PropMode::REPLACE,
                req.requestor,
                prop,
                AtomEnum::ATOM,
                &targets,
            )
            .is_ok()
        } else if req.target == atoms.utf8_string
            || req.target == atoms.text_plain_utf8
            || req.target == atoms.text_plain
            || req.target == atoms.string
        {
            let ok = conn
                .change_property8(
                    PropMode::REPLACE,
                    req.requestor,
                    prop,
                    req.target,
                    selection.bytes.as_slice(),
                )
                .is_ok();
            served_text = ok;
            ok
        } else if selection.private && req.target == atoms.kde_password_hint {
            conn.change_property8(
                PropMode::REPLACE,
                req.requestor,
                prop,
                atoms.kde_password_hint,
                PASSWORD_MANAGER_HINT_VALUE,
            )
            .is_ok()
        } else {
            false
        };

        if wrote {
            notify_property = prop;
            if served_text {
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
    owned: &mut Option<OwnedSelection>,
    served_count: &AtomicU64,
    timeout: Duration,
) -> Option<SnapshotContent> {
    let current_owner = conn
        .get_selection_owner(atoms.clipboard)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if current_owner == x11rb::NONE {
        return Some(SnapshotContent::Empty);
    }
    if current_owner == owner_win {
        return owned.as_ref().map(|sel| SnapshotContent::Text {
            bytes: Zeroizing::new(sel.bytes.to_vec()),
            mime: "text/plain;charset=utf-8".to_owned(),
        });
    }

    let deadline = Instant::now() + timeout;
    for target in [atoms.utf8_string, atoms.string] {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let _ = conn.delete_property(owner_win, atoms.sel_prop);
        conn.convert_selection(
            owner_win,
            atoms.clipboard,
            target,
            atoms.sel_prop,
            x11rb::CURRENT_TIME,
        )
        .ok()?;
        conn.flush().ok()?;

        if let Some(prop_atom) =
            wait_selection_notify(conn, atoms, owned, served_count, target, deadline)
        {
            if prop_atom == x11rb::NONE {
                // Owner refused this target; try the next fallback target.
                continue;
            }
            let reply = conn
                .get_property(
                    true,
                    owner_win,
                    prop_atom,
                    AtomEnum::ANY,
                    0,
                    (MAX_SNAPSHOT_BYTES / 4) as u32,
                )
                .ok()?
                .reply()
                .ok()?;
            if reply.type_ == atoms.incr || reply.format != 8 || reply.bytes_after != 0 {
                return None;
            }
            return Some(SnapshotContent::Text {
                bytes: Zeroizing::new(reply.value),
                mime: "text/plain;charset=utf-8".to_owned(),
            });
        }
    }
    None
}

fn wait_selection_notify(
    conn: &RustConnection,
    atoms: &X11Atoms,
    owned: &mut Option<OwnedSelection>,
    served_count: &AtomicU64,
    expected_target: Atom,
    deadline: Instant,
) -> Option<Atom> {
    let x11_fd = conn.stream().as_raw_fd();
    loop {
        while let Ok(Some(event)) = conn.poll_for_event() {
            match event {
                X11Event::SelectionNotify(ev)
                    if ev.selection == atoms.clipboard && ev.target == expected_target =>
                {
                    return Some(ev.property);
                }
                other => handle_x11_event(conn, atoms, owned, served_count, other),
            }
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: x11_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid single-element pollfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc <= 0 {
            if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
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
            content: SnapshotContent::Text {
                bytes: Zeroizing::new(secret.as_bytes().to_vec()),
                mime: "text/plain;charset=utf-8".into(),
            },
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
            clip.write_transient_guarded("abc\0def").err(),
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
        };
        assert!(clip.is_still_owner(&guard));

        lost.store(true, Ordering::Release);
        assert!(!clip.is_still_owner(&guard));

        lost.store(false, Ordering::Release);
        assert!(clip.is_still_owner(&guard));

        clip.generation.fetch_add(1, Ordering::AcqRel);
        assert!(!clip.is_still_owner(&guard));
    }
}
