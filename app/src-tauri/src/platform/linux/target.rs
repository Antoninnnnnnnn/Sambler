//! Linux target field probe (X11 EWMH + AT-SPI2 password detection).
//!
//! Privacy rule: never reads document text, clipboard contents or window titles
//! (`WM_NAME` / `_NET_WM_NAME`). Only inspects AT-SPI2 role/state/attributes
//! (for password field protection), X11 `_NET_ACTIVE_WINDOW` / `_NET_WM_PID` /
//! `WM_CLASS`, the focused window's application id and opaque window id reported by
//! sway or Hyprland, and `/proc/<pid>/{exe,comm}` base names.

use super::session;
use crate::{
    ipc::DisplayServer,
    ports::{
        AppKind, TargetChange, TargetInfo, TargetProbe, TargetToken, TargetVerdict,
        UncertainReason, WatchGuard,
    },
    settings::AppIdentity,
};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection as X11Connection,
    protocol::xproto::{AtomEnum, ConnectionExt as XProtoExt, Window},
    rust_connection::RustConnection,
};
use zbus::{
    blocking::{Connection as DbusConnection, MessageIterator},
    zvariant::{OwnedObjectPath, OwnedValue},
};
use zeroize::Zeroizing;

/// AT-SPI2 `ATSPI_ROLE_PASSWORD_TEXT` from `atspi-constants.h`.
const ATSPI_ROLE_PASSWORD_TEXT: u32 = 40;
/// AT-SPI2 `ATSPI_ROLE_PARAGRAPH`.
const ATSPI_ROLE_PARAGRAPH: u32 = 73;
/// AT-SPI2 `ATSPI_STATE_ACTIVE` bit index.
const ATSPI_STATE_ACTIVE: u32 = 1;
/// AT-SPI2 `ATSPI_STATE_DEFUNCT` bit index: the object no longer exists.
const ATSPI_STATE_DEFUNCT: u32 = 6;
/// AT-SPI2 `ATSPI_STATE_FOCUSED` bit index.
const ATSPI_STATE_FOCUSED: u32 = 12;

const ATSPI_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const ATSPI_QUERY_TIMEOUT: Duration = Duration::from_millis(140);
const ATSPI_TREE_BUDGET: Duration = Duration::from_millis(90);
const ATSPI_RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
const X11_WATCH_PERIOD: Duration = Duration::from_millis(150);
const WAYLAND_WATCH_PERIOD: Duration = Duration::from_millis(200);
/// Between takes nothing is sent anywhere: look less often.
const WATCH_IDLE_PERIOD: Duration = Duration::from_millis(500);
const X11_PARENT_WALK_MAX: usize = 8;
/// Longest wait for the whole `org.a11y.Status` answer.
const A11Y_STATUS_TIMEOUT: Duration = Duration::from_millis(400);
/// Bound on one sway / Hyprland IPC exchange.
const COMPOSITOR_IPC_TIMEOUT: Duration = Duration::from_millis(80);
/// A sway tree of several hundred windows stays far below this.
const COMPOSITOR_REPLY_MAX: usize = 4 * 1024 * 1024;
/// Sambler's own overlay may hold the focus for a moment while it appears.
const OWN_FOCUS_RECHECKS: usize = 4;
const OWN_FOCUS_RECHECK_DELAY: Duration = Duration::from_millis(50);
/// WebKitGTK runs pages in a child (or, sandboxed, a grandchild) process.
const OWN_PROCESS_WALK_MAX: usize = 4;

/// Internal metadata stored inside [`TargetToken`].
#[derive(Debug)]
pub(crate) struct LinuxTarget {
    pub(crate) display_server: DisplayServer,
    pub(crate) x11_window: Option<u32>,
    pub(crate) x11_pid: Option<u32>,
    pub(crate) atspi_pid: Option<u32>,
    /// Focused window according to sway or Hyprland (see [`CompositorWindow`]).
    pub(crate) compositor_window: Option<String>,
    /// The focused object itself, when AT-SPI2 reports one.
    pub(crate) field: Option<AtspiObject>,
    /// Where its caret is, counted in characters.
    pub(crate) caret: Option<i32>,
    /// Set once the person came back for a waiting text: from then on only this
    /// very field will do, up to the last check before writing.
    pub(crate) resumed: AtomicBool,
    /// Set by the first keystroke, which moves the caret.
    pub(crate) writing: AtomicBool,
    pub(crate) is_terminal: bool,
    pub(crate) app_identity: Option<AppIdentity>,
    pub(crate) write_allowed: OnceLock<Arc<AtomicBool>>,
}

/// Bind the controller's revocable cancel/lock gate to a captured Linux target
/// token so native insertion stops immediately when the take is cancelled or
/// the session locks.
pub(crate) fn bind_write_permission(token: &TargetToken, gate: &Arc<AtomicBool>) {
    if let Some(target) = token.0.downcast_ref::<LinuxTarget>() {
        let _ = target.write_allowed.set(gate.clone());
    }
}

/// Returns `true` if no write gate has been bound yet, or if the bound gate
/// still permits writing.
pub(crate) fn is_write_allowed(token: &TargetToken) -> bool {
    token
        .0
        .downcast_ref::<LinuxTarget>()
        .and_then(|t| t.write_allowed.get())
        .is_none_or(|gate| gate.load(Ordering::Acquire))
}

/// Call it right before the first keystroke of a typed text: from then on, a
/// caret that moved is no longer the person's doing.
pub(crate) fn mark_writing(token: &TargetToken) {
    if let Some(target) = token.0.downcast_ref::<LinuxTarget>() {
        target.writing.store(true, Ordering::Release);
    }
}

/// Query `org.a11y.Status.IsEnabled` on the session D-Bus.
///
/// Runs on its own thread: `zbus::blocking` panics inside a Tokio runtime, and
/// a wedged bus must not hang the caller.
pub(crate) fn a11y_enabled() -> Option<bool> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("sambler-a11y-status".into())
        .spawn(move || {
            let _ = tx.try_send(query_a11y_enabled());
        })
        .ok()?;
    rx.recv_timeout(A11Y_STATUS_TIMEOUT).ok().flatten()
}

fn query_a11y_enabled() -> Option<bool> {
    let session = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(ATSPI_CONNECT_TIMEOUT)
        .build()
        .ok()?;
    let reply = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.a11y.Status", "IsEnabled"),
        )
        .ok()?;
    let val: OwnedValue = reply.body().deserialize().ok()?;
    bool::try_from(val).ok()
}

pub(crate) fn token_is_terminal(token: &TargetToken) -> bool {
    token
        .0
        .downcast_ref::<LinuxTarget>()
        .is_some_and(|t| t.is_terminal)
}

/// `true` for xterm and urxvt, which have no `Ctrl+Shift+V`: they paste the
/// PRIMARY selection with `Shift+Insert`.
pub(crate) fn token_is_legacy_xterm(token: &TargetToken) -> bool {
    token
        .0
        .downcast_ref::<LinuxTarget>()
        .and_then(|t| t.app_identity.as_ref())
        .is_some_and(|app| matches!(app.id.as_str(), "xterm" | "urxvt"))
}

pub(crate) fn token_x11_window(token: &TargetToken) -> Option<u32> {
    token
        .0
        .downcast_ref::<LinuxTarget>()
        .and_then(|t| t.x11_window)
}

pub(crate) fn token_display_server(token: &TargetToken) -> DisplayServer {
    token
        .0
        .downcast_ref::<LinuxTarget>()
        .map_or_else(resolve_display_server, |t| t.display_server)
}

pub(crate) fn resolve_display_server() -> DisplayServer {
    match session::display_server() {
        DisplayServer::Unknown => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                DisplayServer::Wayland
            } else if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
                DisplayServer::X11
            } else {
                DisplayServer::Unknown
            }
        }
        other => other,
    }
}

pub struct LinuxTargetProbe {
    atspi: Arc<AtspiClient>,
}

impl LinuxTargetProbe {
    pub fn new() -> Self {
        Self {
            atspi: Arc::new(AtspiClient::new()),
        }
    }

    /// Watch for password-field focus when no eligible external target was
    /// captured (`Uncertain` or `Sambler` takes). Calls `on_protected` at most
    /// once; dropping the guard stops the watch.
    pub(crate) fn watch_protection_only(
        &self,
        on_protected: Box<dyn FnOnce() + Send>,
    ) -> WatchGuard {
        let server = resolve_display_server();
        let atspi = self.atspi.clone();
        spawn_protection_watch(
            watch_period(server),
            move || protected_focus(server, &atspi),
            on_protected,
        )
    }
}

fn watch_period(server: DisplayServer) -> Duration {
    match server {
        DisplayServer::X11 => X11_WATCH_PERIOD,
        _ => WAYLAND_WATCH_PERIOD,
    }
}

/// Whether the focus is on a password field, wherever it is.
fn protected_focus(server: DisplayServer, atspi: &AtspiClient) -> bool {
    let pid = match server {
        DisplayServer::X11 => query_active_x11_window_and_pid().and_then(|(_, pid)| pid),
        _ => None,
    };
    atspi.query_focus(pid, ATSPI_QUERY_TIMEOUT).is_protected()
}

/// Poll `protected` until it holds, then call `on_protected` once and stop.
fn spawn_protection_watch(
    period: Duration,
    mut protected: impl FnMut() -> bool + Send + 'static,
    on_protected: Box<dyn FnOnce() + Send>,
) -> WatchGuard {
    let stopped = Arc::new(AtomicBool::new(false));
    let worker_stop = stopped.clone();
    let spawned = thread::Builder::new()
        .name("sambler-linux-watch".into())
        .spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                thread::park_timeout(period);
                if worker_stop.load(Ordering::Acquire) {
                    return;
                }
                if protected() {
                    if !worker_stop.load(Ordering::Acquire) {
                        on_protected();
                    }
                    return;
                }
            }
        });
    match spawned {
        Ok(join) => Box::new(WatchHandle {
            stopped,
            thread: join.thread().clone(),
        }),
        Err(_) => Box::new(()),
    }
}

impl LinuxTargetProbe {
    /// The caret of the field of `target`, if it has the focus right now.
    fn focus_in_field(&self, target: &LinuxTarget) -> Result<Option<i32>, TargetChange> {
        let focus = self.atspi.query_focus(target.x11_pid, ATSPI_QUERY_TIMEOUT);
        if focus.is_protected() {
            return Err(TargetChange::Protected);
        }
        if target.field.is_none() || target.field != focus.object {
            return Err(TargetChange::FocusMoved);
        }
        Ok(focus.caret)
    }
}

impl Default for LinuxTargetProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl TargetProbe for LinuxTargetProbe {
    fn capture(&self) -> TargetVerdict {
        let server = resolve_display_server();
        let my_pid = std::process::id();

        match server {
            DisplayServer::X11 => {
                let Some(x11) = X11FocusInfo::query() else {
                    // Even if X11 query fails transiently, still guard against passwords.
                    if self
                        .atspi
                        .query_focus(None, ATSPI_QUERY_TIMEOUT)
                        .is_protected()
                    {
                        return TargetVerdict::Protected;
                    }
                    return TargetVerdict::Uncertain {
                        reason: UncertainReason::NoFocusedField,
                    };
                };

                if x11.pid == Some(my_pid) {
                    return TargetVerdict::Sambler;
                }

                // Check AT-SPI2 for password fields on X11 as well.
                let atspi = self.atspi.query_focus(x11.pid, ATSPI_QUERY_TIMEOUT);
                if atspi.is_protected() {
                    return TargetVerdict::Protected;
                }

                let raw_id = pick_best_app_raw_id(
                    x11.wm_class.as_ref(),
                    x11.pid.and_then(proc_app_name).as_deref(),
                    atspi.app_name.as_deref(),
                );
                let (app, app_identity, is_terminal) = match raw_id {
                    Some(raw) => {
                        let (kind, ident, term) = classify_app(&raw);
                        (kind, Some(ident), term)
                    }
                    None => (AppKind::Other, None, false),
                };

                let target = LinuxTarget {
                    display_server: DisplayServer::X11,
                    x11_window: Some(x11.window),
                    x11_pid: x11.pid,
                    atspi_pid: atspi.pid,
                    compositor_window: None,
                    field: atspi.object,
                    caret: atspi.caret,
                    resumed: AtomicBool::new(false),
                    writing: AtomicBool::new(false),
                    is_terminal,
                    app_identity: app_identity.clone(),
                    write_allowed: OnceLock::new(),
                };
                TargetVerdict::Eligible {
                    token: TargetToken(Arc::new(target)),
                    info: TargetInfo {
                        app,
                        app_identity,
                        multiline: Some(true),
                    },
                }
            }
            DisplayServer::Wayland
            | DisplayServer::Unknown
            | DisplayServer::Windows
            | DisplayServer::Macos => {
                // On Wayland compositors intentionally hide foreign window metadata
                // (sway and Hyprland tell it over their own IPC). Check AT-SPI2 for
                // password fields and Sambler self-focus, and never falsely block
                // dictation into normal applications.
                let atspi = self.atspi.query_focus(None, ATSPI_QUERY_TIMEOUT);
                if atspi.is_protected() {
                    return TargetVerdict::Protected;
                }
                if atspi.pid.is_some_and(is_own_process) {
                    return TargetVerdict::Sambler;
                }

                // The compositor knows terminals without any accessibility
                // support (kitty, Alacritty, foot, WezTerm), and is never stale.
                let window = (server == DisplayServer::Wayland)
                    .then(compositor_window)
                    .flatten()
                    .unwrap_or_default();
                if window.is_own() {
                    return TargetVerdict::Sambler;
                }
                let proc_name = atspi.pid.and_then(proc_app_name);
                let raw_id = window.app_id.or_else(|| {
                    pick_best_app_raw_id(None, proc_name.as_deref(), atspi.app_name.as_deref())
                });
                let (app, app_identity, is_terminal) = match raw_id {
                    Some(raw) => {
                        let (kind, ident, term) = classify_app(&raw);
                        (kind, Some(ident), term)
                    }
                    None => (AppKind::Other, None, false),
                };

                let target = LinuxTarget {
                    display_server: server,
                    x11_window: None,
                    x11_pid: None,
                    atspi_pid: atspi.pid,
                    compositor_window: window.id,
                    field: atspi.object,
                    caret: atspi.caret,
                    resumed: AtomicBool::new(false),
                    writing: AtomicBool::new(false),
                    is_terminal,
                    app_identity: app_identity.clone(),
                    write_allowed: OnceLock::new(),
                };
                TargetVerdict::Eligible {
                    token: TargetToken(Arc::new(target)),
                    info: TargetInfo {
                        app,
                        app_identity,
                        multiline: Some(true),
                    },
                }
            }
        }
    }

    /// Reports [`TargetChange::Protected`] only. Ordinary focus moves are
    /// harmless during a take (`revalidate` decides where text may go) and must
    /// not end the watch: the next field may well be a password.
    fn watch(
        &self,
        token: &TargetToken,
        on_change: Box<dyn FnOnce(TargetChange) + Send>,
    ) -> WatchGuard {
        let server = token_display_server(token);
        let atspi = self.atspi.clone();
        spawn_protection_watch(
            watch_period(server),
            move || protected_focus(server, &atspi),
            Box::new(move || on_change(TargetChange::Protected)),
        )
    }

    fn revalidate(&self, token: &TargetToken) -> Result<(), TargetChange> {
        let Some(target) = token.0.downcast_ref::<LinuxTarget>() else {
            return Err(TargetChange::Unknown);
        };
        if let Some(change) = check_target_change(target, &self.atspi) {
            return Err(change);
        }
        if target.resumed.load(Ordering::Acquire) {
            let caret = self.focus_in_field(target)?;
            if !target.writing.load(Ordering::Acquire) && (caret.is_none() || caret != target.caret)
            {
                // The person typed, or pasted the text already.
                return Err(TargetChange::SelectionChanged);
            }
        } else if target.caret.is_some()
            && let Some(field) = &target.field
        {
            // Another text field of the same window, unless the application
            // rebuilt the first one or it is a paragraph of the same text. Any other focus says nothing.
            let focus = self.atspi.query_focus(target.x11_pid, ATSPI_QUERY_TIMEOUT);
            if focus.is_protected() {
                return Err(TargetChange::Protected);
            }
            if focus.caret.is_some()
                && let Some(object) = focus.object
                && object != *field
                && !self.atspi.is_replaced(field, object)
            {
                return Err(TargetChange::FocusMoved);
            }
        }
        Ok(())
    }

    fn landed(&self, written: &TargetToken, chars: usize) -> Option<TargetToken> {
        let TargetVerdict::Eligible { token, .. } = self.capture() else {
            return None;
        };
        let was = written.0.downcast_ref::<LinuxTarget>()?;
        let now = token.0.downcast_ref::<LinuxTarget>()?;
        let after = usize::try_from(now.caret?).is_ok_and(|caret| caret >= chars);
        (after && now.field.is_some() && now.field == was.field).then_some(token)
    }

    fn watch_idle(&self, on_protected: Box<dyn FnOnce() + Send>) -> WatchGuard {
        let server = resolve_display_server();
        let atspi = self.atspi.clone();
        spawn_protection_watch(
            WATCH_IDLE_PERIOD,
            move || protected_focus(server, &atspi),
            on_protected,
        )
    }

    fn is_back(&self, original: &TargetToken) -> bool {
        let Some(target) = original.0.downcast_ref::<LinuxTarget>() else {
            return false;
        };
        // Asking the display server or AT-SPI2 may block: `resume` does it, on a
        // thread of its own.
        target.field.is_some()
    }

    fn knows_field(&self, original: &TargetToken) -> bool {
        original
            .0
            .downcast_ref::<LinuxTarget>()
            // Without a caret it is no text field, or nothing could tell that
            // the person pasted the text already.
            .is_some_and(|target| target.field.is_some() && target.caret.is_some())
    }

    fn resume(&self, original: &TargetToken) -> Result<(), TargetChange> {
        self.revalidate(original)?;
        let Some(target) = original.0.downcast_ref::<LinuxTarget>() else {
            return Err(TargetChange::Unknown);
        };
        let caret = self.focus_in_field(target)?;
        if caret.is_none() || caret != target.caret {
            return Err(TargetChange::SelectionChanged);
        }
        target.resumed.store(true, Ordering::Release);
        Ok(())
    }
}

fn check_target_change(target: &LinuxTarget, atspi: &AtspiClient) -> Option<TargetChange> {
    if target.display_server == DisplayServer::X11
        && let Some(expected_window) = target.x11_window
    {
        match query_active_x11_window_and_pid() {
            None | Some((0, _)) => {
                if atspi.query_focus(None, ATSPI_QUERY_TIMEOUT).is_protected() {
                    return Some(TargetChange::Protected);
                }
                return Some(TargetChange::WindowGone);
            }
            Some((current_window, current_pid)) if current_window != expected_window => {
                if atspi
                    .query_focus(current_pid, ATSPI_QUERY_TIMEOUT)
                    .is_protected()
                {
                    return Some(TargetChange::Protected);
                }
                return Some(TargetChange::FocusMoved);
            }
            Some((_, current_pid)) => {
                // Pass the active window's PID so a stale password field from
                // another app never falsely blocks insertion into this window.
                let expected_pid = target.x11_pid.or(current_pid).or(target.atspi_pid);
                if atspi
                    .query_focus(expected_pid, ATSPI_QUERY_TIMEOUT)
                    .is_protected()
                {
                    return Some(TargetChange::Protected);
                }
                return None;
            }
        }
    }

    let wayland = target.display_server == DisplayServer::Wayland;
    let captured = WaylandFocus {
        pid: target.atspi_pid.filter(|_| wayland),
        window: target.compositor_window.clone().filter(|_| wayland),
    };
    wayland_focus_change(
        &captured,
        || {
            let atspi = atspi.query_focus(None, ATSPI_QUERY_TIMEOUT);
            if atspi.is_protected() {
                return Err(TargetChange::Protected);
            }
            // Most terminals have no accessibility support: only the compositor
            // can tell that another window has the focus now.
            let window = captured
                .window
                .as_ref()
                .and_then(|_| compositor_window())
                .unwrap_or_default();
            let own = window.is_own() || atspi.pid.is_some_and(is_own_process);
            let focus = WaylandFocus {
                pid: atspi.pid,
                window: window.id,
            };
            Ok((focus, own))
        },
        || thread::sleep(OWN_FOCUS_RECHECK_DELAY),
    )
}

/// What is known about the focus on Wayland; `None` is unknown, not "nothing".
#[derive(Debug, Default)]
struct WaylandFocus {
    pid: Option<u32>,
    window: Option<String>,
}

impl WaylandFocus {
    fn moved_to(&self, current: &Self) -> bool {
        fn differ<T: PartialEq>(captured: &Option<T>, current: &Option<T>) -> bool {
            matches!((captured, current), (Some(a), Some(b)) if a != b)
        }
        differ(&self.pid, &current.pid) || differ(&self.window, &current.window)
    }
}

/// Compare the focus with the captured one. `focus` also tells whether Sambler
/// has it: its overlay may take the focus while it appears, so look again before
/// calling that a move.
fn wayland_focus_change(
    captured: &WaylandFocus,
    mut focus: impl FnMut() -> Result<(WaylandFocus, bool), TargetChange>,
    mut pause: impl FnMut(),
) -> Option<TargetChange> {
    for attempt in 0.. {
        let (current, own) = match focus() {
            Ok(focus) => focus,
            Err(change) => return Some(change),
        };
        if !captured.moved_to(&current) {
            return None;
        }
        if attempt >= OWN_FOCUS_RECHECKS || !own {
            break;
        }
        pause();
    }
    Some(TargetChange::FocusMoved)
}

struct WatchHandle {
    stopped: Arc<AtomicBool>,
    thread: thread::Thread,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

// ---------------------------------------------------------------- X11 EWMH queries

struct X11FocusInfo {
    window: u32,
    pid: Option<u32>,
    wm_class: Option<(String, String)>,
}

impl X11FocusInfo {
    fn query() -> Option<Self> {
        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let window = active_window_on(&conn, root)?;
        if window == 0 || window == root {
            return None;
        }
        let pid = window_pid_with_ancestors(&conn, root, window);
        let wm_class = window_wm_class_with_ancestors(&conn, root, window);
        Some(Self {
            window,
            pid,
            wm_class,
        })
    }
}

fn query_active_x11_window_and_pid() -> Option<(u32, Option<u32>)> {
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let window = active_window_on(&conn, root)?;
    if window == 0 || window == root {
        return Some((0, None));
    }
    let pid = window_pid_with_ancestors(&conn, root, window);
    Some((window, pid))
}

fn active_window_on(conn: &RustConnection, root: Window) -> Option<u32> {
    if let Some(atom_reply) = conn
        .intern_atom(true, b"_NET_ACTIVE_WINDOW")
        .ok()
        .and_then(|c| c.reply().ok())
        && atom_reply.atom != x11rb::NONE
        && let Some(prop) = conn
            .get_property(false, root, atom_reply.atom, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
        && let Some(win) = prop.value32().and_then(|mut it| it.next())
    {
        if win == 0 {
            return Some(0);
        }
        if win != root {
            return Some(win);
        }
    }

    // Fallback for minimal window managers that do not maintain _NET_ACTIVE_WINDOW.
    let focus = conn.get_input_focus().ok()?.reply().ok()?.focus;
    // 0 = NONE, 1 = POINTER_ROOT
    if focus <= 1 || focus == root {
        None
    } else {
        Some(focus)
    }
}

fn window_pid_with_ancestors(conn: &RustConnection, root: Window, start: Window) -> Option<u32> {
    let pid_atom = conn
        .intern_atom(true, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;
    if pid_atom == x11rb::NONE {
        return None;
    }

    let mut current = start;
    for _ in 0..X11_PARENT_WALK_MAX {
        if let Some(prop) = conn
            .get_property(false, current, pid_atom, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            && let Some(pid) = prop.value32().and_then(|mut it| it.next())
            && pid != 0
        {
            return Some(pid);
        }
        let parent = conn.query_tree(current).ok()?.reply().ok()?.parent;
        if parent == 0 || parent == root || parent == current {
            break;
        }
        current = parent;
    }
    None
}

fn window_wm_class_with_ancestors(
    conn: &RustConnection,
    root: Window,
    start: Window,
) -> Option<(String, String)> {
    let mut current = start;
    for _ in 0..X11_PARENT_WALK_MAX {
        if let Some(prop) = conn
            .get_property(false, current, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            && !prop.value.is_empty()
            && let Some(pair) = parse_wm_class(&prop.value)
        {
            return Some(pair);
        }
        let parent = conn.query_tree(current).ok()?.reply().ok()?.parent;
        if parent == 0 || parent == root || parent == current {
            break;
        }
        current = parent;
    }
    None
}

fn parse_wm_class(raw: &[u8]) -> Option<(String, String)> {
    let mut parts = raw.split(|&b| b == 0);
    let instance = parts
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();
    let class = parts
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();
    if instance.is_empty() && class.is_empty() {
        None
    } else {
        Some((instance, class))
    }
}

fn proc_app_name(pid: u32) -> Option<String> {
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe"))
        && let Some(name) = exe.file_name().and_then(|n| n.to_str())
    {
        let cleaned = name.strip_suffix(" (deleted)").unwrap_or(name).trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        let cleaned = comm.trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    None
}

/// Sambler itself, or one of the WebKitGTK processes it started for its windows.
fn is_own_process(pid: u32) -> bool {
    let my_pid = std::process::id();
    if pid == my_pid {
        return true;
    }
    if !proc_app_name(pid).is_some_and(|name| name.starts_with("WebKit")) {
        return false;
    }
    let mut current = pid;
    for _ in 0..OWN_PROCESS_WALK_MAX {
        match parent_pid(current) {
            Some(parent) if parent == my_pid => return true,
            Some(parent) if parent > 1 => current = parent,
            _ => return false,
        }
    }
    false
}

/// Whether a process on the accessibility bus belongs to a sandboxed
/// application, whose windows announce another pid: Flatpak's bus proxy, or a
/// process with its own pid namespace.
fn has_foreign_pid(pid: u32) -> bool {
    proc_app_name(pid).is_some_and(|name| name == "xdg-dbus-proxy")
        || std::fs::read_to_string(format!("/proc/{pid}/status"))
            .is_ok_and(|status| has_nested_pid(&status))
}

/// `NSpid:` lists one pid per nested namespace, starting with ours.
fn has_nested_pid(status: &str) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("NSpid:"))
        .is_some_and(|pids| pids.split_whitespace().count() > 1)
}

fn parent_pid(pid: u32) -> Option<u32> {
    parse_parent_pid(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// `pid (comm) state ppid …`, where `comm` may itself contain parentheses.
fn parse_parent_pid(stat: &str) -> Option<u32> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

// ---------------------------------------------------------------- compositor IPC

/// The focused window, from sway or Hyprland.
#[derive(Debug, Default, PartialEq, Eq)]
struct CompositorWindow {
    /// Identifies the window for as long as it exists.
    id: Option<String>,
    app_id: Option<String>,
}

impl CompositorWindow {
    fn is_own(&self) -> bool {
        self.app_id.as_deref().is_some_and(|app_id| {
            ["sambler", "org.sambler.app"]
                .iter()
                .any(|own| app_id.eq_ignore_ascii_case(own))
        })
    }
}

fn compositor_window() -> Option<CompositorWindow> {
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(socket) = var("SWAYSOCK")
        && let Some(window) = sway_window(Path::new(&socket))
    {
        return Some(window);
    }
    let instance = var("HYPRLAND_INSTANCE_SIGNATURE")?;
    // `/tmp/hypr` until Hyprland 0.40.
    var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("/tmp")])
        .map(|dir| dir.join("hypr").join(&instance).join(".socket.sock"))
        .find_map(|socket| hyprland_window(&socket))
}

/// One IPC exchange with a deadline covering every read and write.
struct CompositorIpc {
    stream: UnixStream,
    deadline: Instant,
}

impl CompositorIpc {
    fn connect(socket: &Path) -> Option<Self> {
        let deadline = Instant::now() + COMPOSITOR_IPC_TIMEOUT;
        let stream = UnixStream::connect(socket).ok()?;
        stream
            .set_write_timeout(Some(COMPOSITOR_IPC_TIMEOUT))
            .ok()?;
        Some(Self { stream, deadline })
    }

    /// Append at most `limit` bytes; `true` once they have all been read, and
    /// `false` when the compositor closed the connection before.
    fn read_up_to(&mut self, limit: usize, out: &mut Vec<u8>) -> Option<bool> {
        let mut left = limit;
        let mut buffer = Zeroizing::new([0u8; 8192]);
        while left > 0 {
            let remaining = self.deadline.checked_duration_since(Instant::now())?;
            // A zero timeout would mean "forever".
            let remaining = remaining.max(Duration::from_millis(1));
            self.stream.set_read_timeout(Some(remaining)).ok()?;
            let chunk = left.min(buffer.len());
            match self.stream.read(&mut buffer[..chunk]) {
                Ok(0) => return Some(false),
                Ok(n) => {
                    out.extend_from_slice(&buffer[..n]);
                    left -= n;
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        Some(true)
    }
}

const SWAY_MAGIC: &[u8; 6] = b"i3-ipc";
const SWAY_GET_TREE: u32 = 4;
const SWAY_HEADER_LEN: usize = SWAY_MAGIC.len() + 8;

fn sway_window(socket: &Path) -> Option<CompositorWindow> {
    let mut ipc = CompositorIpc::connect(socket)?;
    let mut request = SWAY_MAGIC.to_vec();
    request.extend_from_slice(&0u32.to_ne_bytes());
    request.extend_from_slice(&SWAY_GET_TREE.to_ne_bytes());
    ipc.stream.write_all(&request).ok()?;

    let mut header = Vec::with_capacity(SWAY_HEADER_LEN);
    if !ipc.read_up_to(SWAY_HEADER_LEN, &mut header)? {
        return None;
    }
    let length = sway_payload_length(&header)?;
    // The tree also carries window titles: wiped after use, never parsed.
    let mut payload = Zeroizing::new(Vec::with_capacity(length));
    if !ipc.read_up_to(length, &mut payload)? {
        return None;
    }
    parse_sway_tree(&payload)
}

fn sway_payload_length(header: &[u8]) -> Option<usize> {
    let rest = header.strip_prefix(SWAY_MAGIC)?;
    let (length, kind) = rest.split_first_chunk::<4>()?;
    if kind != SWAY_GET_TREE.to_ne_bytes() {
        return None;
    }
    usize::try_from(u32::from_ne_bytes(*length))
        .ok()
        .filter(|&length| length <= COMPOSITOR_REPLY_MAX)
}

fn hyprland_window(socket: &Path) -> Option<CompositorWindow> {
    let mut ipc = CompositorIpc::connect(socket)?;
    ipc.stream.write_all(b"j/activewindow").ok()?;
    let mut payload = Zeroizing::new(Vec::new());
    // The answer ends with the connection.
    if ipc.read_up_to(COMPOSITOR_REPLY_MAX, &mut payload)? {
        return None;
    }
    parse_hyprland_window(&payload)
}

/// The fields Sambler needs; everything else, titles included, is skipped.
#[derive(Deserialize)]
struct SwayNode {
    id: Option<i64>,
    #[serde(default)]
    focused: bool,
    app_id: Option<String>,
    window_properties: Option<SwayWindowProperties>,
    #[serde(default)]
    nodes: Vec<SwayNode>,
    #[serde(default)]
    floating_nodes: Vec<SwayNode>,
}

/// XWayland windows have an X11 class instead of an application id.
#[derive(Deserialize)]
struct SwayWindowProperties {
    class: Option<String>,
}

#[derive(Deserialize)]
struct HyprlandWindow {
    address: Option<String>,
    class: Option<String>,
    #[serde(rename = "initialClass")]
    initial_class: Option<String>,
}

fn parse_json<T: DeserializeOwned>(payload: &[u8]) -> Option<T> {
    serde_json::from_slice(payload).ok()
}

fn first_app_id(candidates: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    candidates.into_iter().flatten().find_map(|candidate| {
        let id = candidate.trim();
        (!id.is_empty() && !is_generic_runtime_binary(id)).then(|| id.to_owned())
    })
}

fn parse_sway_tree(payload: &[u8]) -> Option<CompositorWindow> {
    fn focused(node: SwayNode) -> Option<SwayNode> {
        if node.focused {
            return Some(node);
        }
        node.nodes
            .into_iter()
            .chain(node.floating_nodes)
            .find_map(focused)
    }
    let node = focused(parse_json(payload)?)?;
    Some(CompositorWindow {
        id: node.id.map(|id| format!("sway:{id}")),
        app_id: first_app_id([node.app_id, node.window_properties.and_then(|p| p.class)]),
    })
}

fn parse_hyprland_window(payload: &[u8]) -> Option<CompositorWindow> {
    let window: HyprlandWindow = parse_json(payload)?;
    let window = CompositorWindow {
        id: window
            .address
            .filter(|address| !address.is_empty())
            .map(|address| format!("hyprland:{address}")),
        app_id: first_app_id([window.class, window.initial_class]),
    };
    // `{}` when no window has the focus.
    (window != CompositorWindow::default()).then_some(window)
}

fn is_generic_runtime_binary(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "electron"
            | "node"
            | "java"
            | "python"
            | "python3"
            | "ruby"
            | "perl"
            | "sh"
            | "bash"
            | "zsh"
            | "flatpak"
            | "bwrap"
            | "appimage"
            // Flatpak's bus proxy, which speaks for the sandboxed application.
            | "xdg-dbus-proxy"
    ) || lower.starts_with("python3.")
        || lower.starts_with("electron")
}

fn pick_best_app_raw_id(
    wm_class: Option<&(String, String)>,
    proc_name: Option<&str>,
    atspi_app: Option<&str>,
) -> Option<String> {
    if let Some((instance, class)) = wm_class {
        // Prefer the WM_CLASS class/instance when it gives a specific app name
        // (especially for Electron/Java/Flatpak apps whose /proc/exe is generic).
        for candidate in [class.as_str(), instance.as_str()] {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() && !is_generic_runtime_binary(trimmed) {
                return Some(trimmed.to_owned());
            }
        }
    }
    if let Some(proc_bin) = proc_name {
        let trimmed = proc_bin.trim();
        if !trimmed.is_empty() && !is_generic_runtime_binary(trimmed) {
            return Some(trimmed.to_owned());
        }
    }
    if let Some(app) = atspi_app {
        let trimmed = app.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    proc_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ---------------------------------------------------------------- AT-SPI2 client

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProtectionState {
    Protected,
    Clear,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default)]
struct AtspiFocusSnapshot {
    protection: ProtectionState,
    pid: Option<u32>,
    app_name: Option<String>,
    object: Option<AtspiObject>,
    caret: Option<i32>,
}

impl AtspiFocusSnapshot {
    /// A focused password field protects whatever process it belongs to: a
    /// Flatpak talks to the bus through a proxy, under another pid than its
    /// `_NET_WM_PID`.
    fn protected() -> Self {
        Self {
            protection: ProtectionState::Protected,
            ..Self::default()
        }
    }

    fn is_protected(&self) -> bool {
        self.protection == ProtectionState::Protected
    }
}

/// Whether an ordinary focused object describes the active window of `expected`
/// pid. Another process means stale AT-SPI2 focus.
fn pid_matches(pid: Option<u32>, expected: Option<u32>) -> bool {
    expected.is_none() || pid.is_none() || pid == expected
}

/// An accessible object: its application on the bus, and its path there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AtspiObject {
    sender: String,
    path: String,
}

struct AtspiState {
    tracked: Option<AtspiObject>,
}

enum AtspiRequest {
    QueryFocus {
        expected_pid: Option<u32>,
        reply: mpsc::SyncSender<AtspiFocusSnapshot>,
    },
    IsReplaced {
        object: AtspiObject,
        by: AtspiObject,
        reply: mpsc::SyncSender<bool>,
    },
}

struct AtspiClient {
    tx: Option<mpsc::SyncSender<AtspiRequest>>,
}

impl AtspiClient {
    fn new() -> Self {
        let shared = Arc::new(Mutex::new(AtspiState { tracked: None }));
        // Start the AT-SPI2 worker and focus event listener eagerly at startup
        // rather than lazily on the first hotkey press.
        let tx = spawn_atspi_workers(shared);
        Self { tx }
    }

    /// Whether its application says that `object` no longer exists, or that
    /// `by` is another paragraph of the same text. Silence counts as neither.
    fn is_replaced(&self, object: &AtspiObject, by: AtspiObject) -> bool {
        let (reply, answer) = mpsc::sync_channel(1);
        self.tx.as_ref().is_some_and(|tx| {
            tx.try_send(AtspiRequest::IsReplaced {
                object: object.clone(),
                by,
                reply,
            })
            .is_ok()
        }) && answer.recv_timeout(ATSPI_QUERY_TIMEOUT).unwrap_or(false)
    }

    fn query_focus(&self, expected_pid: Option<u32>, timeout: Duration) -> AtspiFocusSnapshot {
        let Some(tx) = self.tx.as_ref() else {
            return AtspiFocusSnapshot::default();
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if tx
            .try_send(AtspiRequest::QueryFocus {
                expected_pid,
                reply: reply_tx,
            })
            .is_err()
        {
            // Never reuse a stale `Clear` snapshot when the worker is saturated.
            return AtspiFocusSnapshot::default();
        }
        // Never reuse a stale `Clear` snapshot on timeout: return `Unknown`.
        reply_rx.recv_timeout(timeout).unwrap_or_default()
    }
}

fn spawn_atspi_workers(shared: Arc<Mutex<AtspiState>>) -> Option<mpsc::SyncSender<AtspiRequest>> {
    // Dedicated OS thread so `zbus::blocking` never executes inside a Tokio
    // runtime thread and never blocks the caller if the a11y bus is absent.
    let (tx, rx) = mpsc::sync_channel::<AtspiRequest>(4);
    let shared_query = shared.clone();

    thread::Builder::new()
        .name("sambler-atspi-worker".into())
        .spawn(move || {
            let mut conn: Option<DbusConnection> = None;
            let mut listener_alive = Arc::new(AtomicBool::new(false));
            let mut last_connect_attempt: Option<Instant> = None;

            // Connect eagerly at startup so focus tracking is already active
            // before the first dictation hotkey press.
            if let Some(a11y) = connect_atspi_bus() {
                listener_alive = spawn_atspi_event_listener(a11y.clone(), shared_query.clone());
                conn = Some(a11y);
            } else {
                last_connect_attempt = Some(Instant::now());
            }

            while let Ok(req) = rx.recv() {
                let (expected_pid, reply) = match req {
                    AtspiRequest::QueryFocus {
                        expected_pid,
                        reply,
                    } => (expected_pid, reply),
                    AtspiRequest::IsReplaced { object, by, reply } => {
                        let replaced = conn.as_ref().is_some_and(|conn| {
                            atspi_object_gone(conn, &object) || atspi_same_text(conn, &object, &by)
                        });
                        let _ = reply.try_send(replaced);
                        continue;
                    }
                };

                // Detect closed bus or exited event listener (e.g. AT-SPI2 bus
                // restart) and reset `conn` so we reconnect automatically.
                if conn.as_ref().is_some_and(DbusConnection::is_closed)
                    || (conn.is_some() && !listener_alive.load(Ordering::Acquire))
                {
                    conn = None;
                    if let Ok(mut guard) = shared_query.lock() {
                        guard.tracked = None;
                    }
                    last_connect_attempt = None;
                }

                if conn.is_none()
                    && last_connect_attempt.is_none_or(|t| t.elapsed() >= ATSPI_RECONNECT_BACKOFF)
                {
                    last_connect_attempt = Some(Instant::now());
                    if let Some(a11y) = connect_atspi_bus() {
                        listener_alive =
                            spawn_atspi_event_listener(a11y.clone(), shared_query.clone());
                        conn = Some(a11y);
                    }
                }

                let snapshot = match conn.as_ref() {
                    Some(a11y) => {
                        let tracked = shared_query.lock().ok().and_then(|s| s.tracked.clone());
                        let (result, bus_error) =
                            query_atspi_focus(a11y, tracked.as_ref(), expected_pid);
                        if bus_error || a11y.is_closed() {
                            conn = None;
                            if let Ok(mut guard) = shared_query.lock() {
                                guard.tracked = None;
                            }
                            last_connect_attempt = None;
                        }
                        result
                    }
                    None => AtspiFocusSnapshot::default(),
                };
                let _ = reply.try_send(snapshot);
            }
        })
        .ok()?;

    Some(tx)
}

fn connect_atspi_bus() -> Option<DbusConnection> {
    let addr = resolve_atspi_bus_address()?;
    if addr.trim().is_empty() {
        return None;
    }
    zbus::blocking::connection::Builder::address(addr.as_str())
        .ok()?
        .method_timeout(ATSPI_CONNECT_TIMEOUT)
        .build()
        .ok()
}

fn resolve_atspi_bus_address() -> Option<String> {
    if let Ok(addr) = std::env::var("AT_SPI_BUS_ADDRESS")
        && !addr.trim().is_empty()
    {
        return Some(addr);
    }
    let session = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(ATSPI_CONNECT_TIMEOUT)
        .build()
        .ok()?;
    let reply = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        )
        .ok()?;
    let addr: String = reply.body().deserialize().ok()?;
    (!addr.trim().is_empty()).then_some(addr)
}

struct ListenerExitGuard {
    alive: Arc<AtomicBool>,
    shared: Arc<Mutex<AtspiState>>,
}

impl Drop for ListenerExitGuard {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if let Ok(mut guard) = self.shared.lock() {
            guard.tracked = None;
        }
    }
}

fn spawn_atspi_event_listener(
    conn: DbusConnection,
    shared: Arc<Mutex<AtspiState>>,
) -> Arc<AtomicBool> {
    let alive = Arc::new(AtomicBool::new(true));
    let thread_alive = alive.clone();
    let spawned = thread::Builder::new()
        .name("sambler-atspi-events".into())
        .spawn(move || {
            let _exit_guard = ListenerExitGuard {
                alive: thread_alive,
                shared: shared.clone(),
            };
            // Register focus events with the AT-SPI2 registry (best-effort).
            for event in ["object:state-changed:focused", "focus:"] {
                let _ = conn.call_method(
                    Some("org.a11y.atspi.Registry"),
                    "/org/a11y/atspi/registry",
                    Some("org.a11y.atspi.Registry"),
                    "RegisterEvent",
                    &(event,),
                );
            }
            for rule in [
                "type='signal',interface='org.a11y.atspi.Event.Object',member='StateChanged'",
                "type='signal',interface='org.a11y.atspi.Event.Focus'",
            ] {
                let _ = conn.call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "AddMatch",
                    &(rule,),
                );
            }

            let iter = MessageIterator::from(conn);
            for msg in iter {
                let Ok(msg) = msg else {
                    break;
                };
                let header = msg.header();
                if header.message_type() != zbus::message::Type::Signal {
                    continue;
                }
                let iface = header.interface().map(|i| i.as_str()).unwrap_or("");
                let member = header.member().map(|m| m.as_str()).unwrap_or("");

                let gained_focus = match (iface, member) {
                    ("org.a11y.atspi.Event.Object", "StateChanged") => {
                        parse_state_changed_focused_gained(&msg)
                    }
                    ("org.a11y.atspi.Event.Focus", "Focus") => true,
                    _ => false,
                };

                if gained_focus
                    && let (Some(sender), Some(path)) = (header.sender(), header.path())
                    && let Ok(mut guard) = shared.lock()
                {
                    guard.tracked = Some(AtspiObject {
                        sender: sender.as_str().to_owned(),
                        path: path.as_str().to_owned(),
                    });
                }
            }
        });
    if spawned.is_err() {
        alive.store(false, Ordering::Release);
    }
    alive
}

fn parse_state_changed_focused_gained(msg: &zbus::Message) -> bool {
    let body = msg.body();
    // Newer AT-SPI2 uses `siiva{sv}`; older AT-SPI2 uses `siiv(so)`.
    if let Ok((kind, detail1, _detail2, _any, _props)) =
        body.deserialize::<(String, i32, i32, OwnedValue, HashMap<String, OwnedValue>)>()
    {
        return kind == "focused" && detail1 != 0;
    }
    if let Ok((kind, detail1, _detail2, _any, _app)) =
        body.deserialize::<(String, i32, i32, OwnedValue, (String, OwnedObjectPath))>()
    {
        return kind == "focused" && detail1 != 0;
    }
    false
}

fn is_bus_transport_error(err: &zbus::Error) -> bool {
    matches!(err, zbus::Error::InputOutput(_))
}

fn query_atspi_focus(
    conn: &DbusConnection,
    tracked: Option<&AtspiObject>,
    expected_pid: Option<u32>,
) -> (AtspiFocusSnapshot, bool) {
    if let Some(acc) = tracked {
        match atspi_get_state(conn, &acc.sender, &acc.path) {
            Ok(states) if has_atspi_state(&states, ATSPI_STATE_FOCUSED) => {
                let (protection, bus_error) = atspi_protection_state(conn, &acc.sender, &acc.path);
                if bus_error {
                    return (AtspiFocusSnapshot::default(), true);
                }
                // Nothing else matters: answer before the caller stops waiting.
                if protection == ProtectionState::Protected {
                    return (AtspiFocusSnapshot::protected(), false);
                }
                let pid = dbus_sender_pid(conn, &acc.sender);
                if pid_matches(pid, expected_pid) {
                    let app_name = atspi_app_name(conn, &acc.sender, &acc.path);
                    return (
                        AtspiFocusSnapshot {
                            protection,
                            pid,
                            app_name,
                            object: Some(acc.clone()),
                            caret: atspi_caret(conn, &acc.sender, &acc.path),
                        },
                        false,
                    );
                }
            }
            Err(true) => return (AtspiFocusSnapshot::default(), true),
            _ => {}
        }
    }

    // Bounded fallback scan when no focus signal was observed yet (for example,
    // a password field was already focused before Sambler launched).
    scan_active_atspi_app(conn, expected_pid, Instant::now() + ATSPI_TREE_BUDGET)
}

fn scan_active_atspi_app(
    conn: &DbusConnection,
    expected_pid: Option<u32>,
    deadline: Instant,
) -> (AtspiFocusSnapshot, bool) {
    let reply = match conn.call_method(
        Some("org.a11y.atspi.Registry"),
        "/org/a11y/atspi/accessible/root",
        Some("org.a11y.atspi.Accessible"),
        "GetChildren",
        &(),
    ) {
        Ok(reply) => reply,
        Err(err) => {
            return (AtspiFocusSnapshot::default(), is_bus_transport_error(&err));
        }
    };
    let Ok(apps) = reply.body().deserialize::<Vec<(String, OwnedObjectPath)>>() else {
        return (AtspiFocusSnapshot::default(), false);
    };

    // The expected application first, then the sandboxed ones, where only a
    // focused password field counts (see `AtspiFocusSnapshot::protected`).
    let mut ordered = Vec::with_capacity(apps.len());
    for (sender, app_path) in apps {
        if Instant::now() >= deadline {
            break;
        }
        let pid = dbus_sender_pid(conn, &sender);
        let other = expected_pid.is_some() && pid != expected_pid;
        if !other || pid.is_none_or(has_foreign_pid) {
            ordered.push((other, sender, app_path, pid));
        }
    }
    ordered.sort_by_key(|&(other, ..)| other);

    for (other, sender, app_path, pid) in ordered {
        if Instant::now() >= deadline {
            break;
        }
        // Check top-level windows of this application for an active frame/dialog.
        let win_reply = match conn.call_method(
            Some(sender.as_str()),
            app_path.as_str(),
            Some("org.a11y.atspi.Accessible"),
            "GetChildren",
            &(),
        ) {
            Ok(reply) => reply,
            Err(err) if is_bus_transport_error(&err) => {
                return (AtspiFocusSnapshot::default(), true);
            }
            Err(_) => continue,
        };
        let Ok(windows) = win_reply
            .body()
            .deserialize::<Vec<(String, OwnedObjectPath)>>()
        else {
            continue;
        };
        for (win_sender, win_path) in windows.into_iter().take(8) {
            if Instant::now() >= deadline {
                break;
            }
            let states = match atspi_get_state(conn, &win_sender, win_path.as_str()) {
                Ok(states) => states,
                Err(true) => return (AtspiFocusSnapshot::default(), true),
                Err(false) => continue,
            };
            if !has_atspi_state(&states, ATSPI_STATE_ACTIVE) {
                continue;
            }
            let app_name = || atspi_accessible_name(conn, &sender, app_path.as_str());
            let mut visited = 0usize;
            if let Some(focused) = find_focused_descendant(
                conn,
                &win_sender,
                win_path.as_str(),
                0,
                &mut visited,
                deadline,
            ) {
                let (protection, bus_error) =
                    atspi_protection_state(conn, &focused.sender, &focused.path);
                if bus_error {
                    return (AtspiFocusSnapshot::default(), true);
                }
                if protection == ProtectionState::Protected {
                    return (AtspiFocusSnapshot::protected(), false);
                }
                if other {
                    continue;
                }
                return (
                    AtspiFocusSnapshot {
                        protection,
                        pid,
                        app_name: app_name(),
                        caret: atspi_caret(conn, &focused.sender, &focused.path),
                        object: Some(focused),
                    },
                    false,
                );
            }
            if other {
                continue;
            }
            return (
                AtspiFocusSnapshot {
                    protection: ProtectionState::Unknown,
                    pid,
                    app_name: app_name(),
                    object: None,
                    caret: None,
                },
                false,
            );
        }
    }

    (AtspiFocusSnapshot::default(), false)
}

fn find_focused_descendant(
    conn: &DbusConnection,
    sender: &str,
    path: &str,
    depth: usize,
    visited: &mut usize,
    deadline: Instant,
) -> Option<AtspiObject> {
    if depth > 6 || *visited >= 64 || Instant::now() >= deadline {
        return None;
    }
    *visited += 1;

    if let Ok(states) = atspi_get_state(conn, sender, path)
        && has_atspi_state(&states, ATSPI_STATE_FOCUSED)
    {
        return Some(AtspiObject {
            sender: sender.to_owned(),
            path: path.to_owned(),
        });
    }

    let reply = conn
        .call_method(
            Some(sender),
            path,
            Some("org.a11y.atspi.Accessible"),
            "GetChildren",
            &(),
        )
        .ok()?;
    let children: Vec<(String, OwnedObjectPath)> = reply.body().deserialize().ok()?;
    for (child_sender, child_path) in children.into_iter().take(24) {
        if Instant::now() >= deadline || *visited >= 64 {
            break;
        }
        if let Some(found) = find_focused_descendant(
            conn,
            &child_sender,
            child_path.as_str(),
            depth + 1,
            visited,
            deadline,
        ) {
            return Some(found);
        }
    }
    None
}

/// Position of the caret in a text object: a number, never the text around it.
fn atspi_caret(conn: &DbusConnection, sender: &str, path: &str) -> Option<i32> {
    let reply = conn
        .call_method(
            Some(sender),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.a11y.atspi.Text", "CaretOffset"),
        )
        .ok()?;
    let value: OwnedValue = reply.body().deserialize().ok()?;
    i32::try_from(value).ok().filter(|&offset| offset >= 0)
}

fn atspi_protection_state(
    conn: &DbusConnection,
    sender: &str,
    path: &str,
) -> (ProtectionState, bool) {
    let mut got_metadata = false;

    match conn.call_method(
        Some(sender),
        path,
        Some("org.a11y.atspi.Accessible"),
        "GetRole",
        &(),
    ) {
        Ok(reply) => {
            if let Ok(role) = reply.body().deserialize::<u32>() {
                if role == ATSPI_ROLE_PASSWORD_TEXT {
                    return (ProtectionState::Protected, false);
                }
                got_metadata = true;
            }
        }
        Err(err) if is_bus_transport_error(&err) => {
            return (ProtectionState::Unknown, true);
        }
        Err(_) => {}
    }

    // Also inspect widget metadata attributes (never document text) for web /
    // toolkit password inputs that expose `text-input-type=password` or similar.
    match conn.call_method(
        Some(sender),
        path,
        Some("org.a11y.atspi.Accessible"),
        "GetAttributes",
        &(),
    ) {
        Ok(reply) => {
            if let Ok(attrs) = reply.body().deserialize::<HashMap<String, String>>() {
                if attributes_indicate_password(&attrs) {
                    return (ProtectionState::Protected, false);
                }
                got_metadata = true;
            }
        }
        Err(err) if is_bus_transport_error(&err) => {
            return (ProtectionState::Unknown, true);
        }
        Err(_) => {}
    }

    if got_metadata {
        (ProtectionState::Clear, false)
    } else {
        (ProtectionState::Unknown, false)
    }
}

fn atspi_get_state(conn: &DbusConnection, sender: &str, path: &str) -> Result<Vec<u32>, bool> {
    let reply = conn
        .call_method(
            Some(sender),
            path,
            Some("org.a11y.atspi.Accessible"),
            "GetState",
            &(),
        )
        .map_err(|err| is_bus_transport_error(&err))?;
    reply.body().deserialize::<Vec<u32>>().map_err(|_| false)
}

/// LibreOffice gives the focus to a paragraph, not to its document.
fn atspi_same_text(conn: &DbusConnection, a: &AtspiObject, b: &AtspiObject) -> bool {
    let parent = |object: &AtspiObject| {
        let call = |interface, method, body: &(&str, &str)| {
            let (sender, path) = (Some(object.sender.as_str()), object.path.as_str());
            if body.0.is_empty() {
                conn.call_method(sender, path, Some(interface), method, &())
            } else {
                conn.call_method(sender, path, Some(interface), method, body)
            }
            .ok()
        };
        let accessible = "org.a11y.atspi.Accessible";
        let role: u32 = call(accessible, "GetRole", &("", ""))?
            .body()
            .deserialize()
            .ok()?;
        if role != ATSPI_ROLE_PARAGRAPH {
            return None;
        }
        let value: OwnedValue = call(
            "org.freedesktop.DBus.Properties",
            "Get",
            &(accessible, "Parent"),
        )?
        .body()
        .deserialize()
        .ok()?;
        <(String, OwnedObjectPath)>::try_from(value).ok()
    };
    let parent_of_a = parent(a);
    parent_of_a.is_some() && parent_of_a == parent(b)
}

fn atspi_object_gone(conn: &DbusConnection, object: &AtspiObject) -> bool {
    match conn.call_method(
        Some(object.sender.as_str()),
        object.path.as_str(),
        Some("org.a11y.atspi.Accessible"),
        "GetState",
        &(),
    ) {
        Ok(reply) => reply
            .body()
            .deserialize::<Vec<u32>>()
            .is_ok_and(|states| has_atspi_state(&states, ATSPI_STATE_DEFUNCT)),
        Err(zbus::Error::MethodError(name, _, _)) => is_unknown_object_error(name.as_str()),
        Err(_) => false,
    }
}

/// Answers of a toolkit that dropped the object, or of the bus when the whole
/// application left.
fn is_unknown_object_error(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.ServiceUnknown"
    )
}

fn atspi_app_name(conn: &DbusConnection, sender: &str, path: &str) -> Option<String> {
    let reply = conn
        .call_method(
            Some(sender),
            path,
            Some("org.a11y.atspi.Accessible"),
            "GetApplication",
            &(),
        )
        .ok()?;
    let (app_sender, app_path): (String, OwnedObjectPath) = reply.body().deserialize().ok()?;
    // Privacy: read Name ONLY on the application root object, never on a window or control.
    atspi_accessible_name(conn, &app_sender, app_path.as_str())
}

fn atspi_accessible_name(conn: &DbusConnection, sender: &str, path: &str) -> Option<String> {
    let reply = conn
        .call_method(
            Some(sender),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.a11y.atspi.Accessible", "Name"),
        )
        .ok()?;
    let val: OwnedValue = reply.body().deserialize().ok()?;
    let name: String = val.try_into().ok()?;
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn dbus_sender_pid(conn: &DbusConnection, sender: &str) -> Option<u32> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixProcessID",
            &(sender,),
        )
        .ok()?;
    reply
        .body()
        .deserialize::<u32>()
        .ok()
        .filter(|&pid| pid != 0)
}

fn has_atspi_state(words: &[u32], bit: u32) -> bool {
    let idx = (bit / 32) as usize;
    let shift = bit % 32;
    words.get(idx).is_some_and(|w| (w & (1u32 << shift)) != 0)
}

fn attributes_indicate_password(attrs: &HashMap<String, String>) -> bool {
    attrs.iter().any(|(k, v)| {
        let key = k.to_ascii_lowercase();
        let val = v.to_ascii_lowercase();
        match key.as_str() {
            "text-input-type" | "input-purpose" | "xml-roles" => val == "password",
            "protected" | "is-password" => val == "true" || val == "1",
            _ => false,
        }
    })
}

// ---------------------------------------------------------------- app identity & terminals

/// Canonicalize a raw WM_CLASS / executable / desktop ID to a lowercase token.
pub(crate) fn normalize_app_token(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(".desktop");
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    // Strip reverse-DNS prefixes such as `org.mozilla.firefox`, `org.kde.kate`,
    // `com.mitchellh.ghostty`, `org.gnome.texteditor`, `org.wezfurlong.wezterm`.
    if let Some(last) = lower.rsplit('.').next()
        && lower.contains('.')
        && !lower.ends_with(".bin")
        && !lower.ends_with(".exe")
    {
        return last.to_owned();
    }
    lower
}

/// Returns `true` when `raw_id` identifies a known Linux terminal emulator
/// where pasting requires `Ctrl+Shift+V` rather than `Ctrl+V`.
pub(crate) fn is_terminal_app(raw_id: &str) -> bool {
    let token = normalize_app_token(raw_id);
    matches!(
        token.as_str(),
        "gnome-terminal"
            | "gnome-terminal-server"
            | "konsole"
            | "kitty"
            | "alacritty"
            | "wezterm"
            | "wezterm-gui"
            | "foot"
            | "footclient"
            | "tilix"
            | "terminator"
            | "xfce4-terminal"
            | "xterm"
            | "uxterm"
            | "urxvt"
            | "rxvt"
            | "rxvt-unicode"
            | "ghostty"
            | "ptyxis"
            | "st"
            | "st-256color"
            | "rio"
            | "sakura"
            | "mate-terminal"
            | "kgx"
            | "gnome-console"
            | "console" // org.gnome.Console
            | "terminal" // org.gnome.Terminal, io.elementary.terminal
            | "qterminal"
            | "lxterminal"
            | "guake"
            | "yakuake"
            | "tilda"
            | "contour"
            | "blackbox"
            | "warp" // dev.warp.Warp
            | "warp-terminal"
            | "cosmicterm" // com.system76.CosmicTerm
            | "cosmic-term"
    )
}

/// Map a Linux WM_CLASS / executable name to `(AppKind, AppIdentity, is_terminal)`.
pub(crate) fn classify_app(raw: &str) -> (AppKind, AppIdentity, bool) {
    let token = normalize_app_token(raw);
    let is_terminal = is_terminal_app(&token);

    let (kind, id, name): (AppKind, &str, &str) = match token.as_str() {
        // Browsers
        "firefox" | "firefox-esr" | "firefox-bin" | "navigator" => {
            (AppKind::Other, "firefox", "Firefox")
        }
        "librewolf" => (AppKind::Other, "librewolf", "LibreWolf"),
        "zen" | "zen-browser" | "zen-alpha" => (AppKind::Other, "zen", "Zen Browser"),
        "chrome" | "google-chrome" | "google-chrome-stable" | "google-chrome-beta" => {
            (AppKind::Chrome, "chrome", "Chrome")
        }
        "chromium" | "chromium-browser" | "ungoogled-chromium" => {
            (AppKind::Chrome, "chromium", "Chromium")
        }
        "brave" | "brave-browser" => (AppKind::Chrome, "brave", "Brave"),
        "vivaldi" | "vivaldi-stable" | "vivaldi-bin" => (AppKind::Chrome, "vivaldi", "Vivaldi"),
        "opera" => (AppKind::Chrome, "opera", "Opera"),
        "msedge" | "microsoft-edge" | "microsoft-edge-stable" => (AppKind::Edge, "msedge", "Edge"),

        // Editors & IDEs
        "code" | "code-oss" | "code-url-handler" => (AppKind::VsCode, "code", "Visual Studio Code"),
        "codium" | "vscodium" => (AppKind::VsCode, "vscodium", "VSCodium"),
        "cursor" => (AppKind::VsCode, "cursor", "Cursor"),
        "windsurf" => (AppKind::VsCode, "windsurf", "Windsurf"),
        "zed" | "zed-editor" => (AppKind::VsCode, "zed", "Zed"),
        "gnome-text-editor" | "texteditor" => (AppKind::Other, "gnome-text-editor", "Text Editor"),
        "gedit" => (AppKind::Other, "gedit", "gedit"),
        "kate" => (AppKind::Other, "kate", "Kate"),
        "kwrite" => (AppKind::Other, "kwrite", "KWrite"),
        "mousepad" => (AppKind::Other, "mousepad", "Mousepad"),
        "sublime_text" | "subl" => (AppKind::Other, "sublime_text", "Sublime Text"),
        "neovide" => (AppKind::Other, "neovide", "Neovide"),
        "emacs" => (AppKind::Other, "emacs", "Emacs"),

        // Office, Mail, Notes & Chat
        "soffice"
        | "soffice.bin"
        | "libreoffice"
        | "libreoffice-writer"
        | "libreoffice-calc"
        | "libreoffice-impress"
        | "libreoffice-startcenter" => (AppKind::Other, "libreoffice", "LibreOffice"),
        "thunderbird" | "thunderbird-bin" | "thunderbird-esr" => {
            (AppKind::Other, "thunderbird", "Thunderbird")
        }
        "obsidian" => (AppKind::Other, "obsidian", "Obsidian"),
        "notion" | "notion-app" => (AppKind::Other, "notion", "Notion"),
        "slack" => (AppKind::Other, "slack", "Slack"),
        "discord" | "discord-canary" | "discord-ptb" | "vesktop" => {
            (AppKind::Other, "discord", "Discord")
        }
        "telegram" | "telegram-desktop" => (AppKind::Other, "telegram", "Telegram"),
        "signal" | "signal-desktop" => (AppKind::Other, "signal", "Signal"),
        "element" | "element-desktop" => (AppKind::Other, "element", "Element"),

        // Terminals
        "gnome-terminal" | "gnome-terminal-server" => {
            (AppKind::Other, "gnome-terminal", "GNOME Terminal")
        }
        "terminal" if raw.trim().to_ascii_lowercase().starts_with("org.gnome.") => {
            (AppKind::Other, "gnome-terminal", "GNOME Terminal")
        }
        "terminal" => (AppKind::Other, "terminal", "Terminal"),
        "konsole" => (AppKind::Other, "konsole", "Konsole"),
        "kitty" => (AppKind::Other, "kitty", "Kitty"),
        "alacritty" => (AppKind::Other, "alacritty", "Alacritty"),
        "wezterm" | "wezterm-gui" => (AppKind::Other, "wezterm", "WezTerm"),
        "foot" | "footclient" => (AppKind::Other, "foot", "Foot"),
        "tilix" => (AppKind::Other, "tilix", "Tilix"),
        "terminator" => (AppKind::Other, "terminator", "Terminator"),
        "xfce4-terminal" => (AppKind::Other, "xfce4-terminal", "XFCE Terminal"),
        "xterm" | "uxterm" => (AppKind::Other, "xterm", "XTerm"),
        "urxvt" | "rxvt" | "rxvt-unicode" => (AppKind::Other, "urxvt", "URxvt"),
        "ghostty" => (AppKind::Other, "ghostty", "Ghostty"),
        "ptyxis" => (AppKind::Other, "ptyxis", "Ptyxis"),
        "st" | "st-256color" => (AppKind::Other, "st", "st"),
        "rio" => (AppKind::Other, "rio", "Rio"),
        "sakura" => (AppKind::Other, "sakura", "Sakura"),
        "mate-terminal" => (AppKind::Other, "mate-terminal", "MATE Terminal"),
        "kgx" | "gnome-console" | "console" => (AppKind::Other, "gnome-console", "Console"),
        "warp" | "warp-terminal" => (AppKind::Other, "warp-terminal", "Warp"),
        "cosmicterm" | "cosmic-term" => (AppKind::Other, "cosmic-term", "COSMIC Terminal"),

        _ => {
            let fallback_name = title_case_fallback(raw.trim(), &token);
            return (
                AppKind::Other,
                AppIdentity {
                    id: token,
                    name: fallback_name,
                },
                is_terminal,
            );
        }
    };

    (
        kind,
        AppIdentity {
            id: id.to_owned(),
            name: name.to_owned(),
        },
        is_terminal,
    )
}

fn title_case_fallback(raw: &str, token: &str) -> String {
    let source = if !token.is_empty() { token } else { raw };
    let mut chars = source.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_all_known_linux_terminals_without_false_positives() {
        for terminal in [
            "gnome-terminal",
            "gnome-terminal-server",
            "konsole",
            "org.kde.konsole",
            "kitty",
            "Alacritty",
            "wezterm",
            "org.wezfurlong.wezterm",
            "foot",
            "tilix",
            "terminator",
            "xfce4-terminal",
            "xterm",
            "urxvt",
            "ghostty",
            "com.mitchellh.ghostty",
            "ptyxis",
            "org.gnome.Ptyxis",
            "st",
            "st-256color",
            "rio",
            "sakura",
            "mate-terminal",
            "org.gnome.Console",
            "org.gnome.Terminal",
            "io.elementary.terminal",
            "dev.warp.Warp",
            "warp-terminal",
            "com.system76.CosmicTerm",
            "cosmic-term",
        ] {
            assert!(is_terminal_app(terminal), "expected terminal: {terminal}");
        }

        for non_terminal in [
            "firefox",
            "steam",
            "studio",
            "chromium",
            "obsidian",
            "code",
            "libreoffice",
            "slack",
            "discord",
            "kate",
        ] {
            assert!(
                !is_terminal_app(non_terminal),
                "unexpected terminal match: {non_terminal}"
            );
        }
    }

    #[test]
    fn maps_common_linux_apps_to_expected_identities_and_kinds() {
        let cases = [
            ("firefox", AppKind::Other, "firefox", "Firefox", false),
            (
                "org.mozilla.firefox",
                AppKind::Other,
                "firefox",
                "Firefox",
                false,
            ),
            ("Code", AppKind::VsCode, "code", "Visual Studio Code", false),
            ("google-chrome", AppKind::Chrome, "chrome", "Chrome", false),
            (
                "soffice.bin",
                AppKind::Other,
                "libreoffice",
                "LibreOffice",
                false,
            ),
            (
                "thunderbird",
                AppKind::Other,
                "thunderbird",
                "Thunderbird",
                false,
            ),
            ("obsidian", AppKind::Other, "obsidian", "Obsidian", false),
            ("Slack", AppKind::Other, "slack", "Slack", false),
            ("discord", AppKind::Other, "discord", "Discord", false),
            (
                "org.gnome.TextEditor",
                AppKind::Other,
                "gnome-text-editor",
                "Text Editor",
                false,
            ),
            ("org.kde.kate", AppKind::Other, "kate", "Kate", false),
            ("kitty", AppKind::Other, "kitty", "Kitty", true),
            (
                "org.gnome.Console",
                AppKind::Other,
                "gnome-console",
                "Console",
                true,
            ),
            (
                "org.gnome.Terminal",
                AppKind::Other,
                "gnome-terminal",
                "GNOME Terminal",
                true,
            ),
            (
                "io.elementary.terminal",
                AppKind::Other,
                "terminal",
                "Terminal",
                true,
            ),
            (
                "dev.warp.Warp",
                AppKind::Other,
                "warp-terminal",
                "Warp",
                true,
            ),
            (
                "com.system76.CosmicTerm",
                AppKind::Other,
                "cosmic-term",
                "COSMIC Terminal",
                true,
            ),
        ];

        for (raw, expected_kind, expected_id, expected_name, expected_terminal) in cases {
            let (kind, identity, terminal) = classify_app(raw);
            assert_eq!(kind, expected_kind, "kind mismatch for {raw}");
            assert_eq!(identity.id, expected_id, "id mismatch for {raw}");
            assert_eq!(identity.name, expected_name, "name mismatch for {raw}");
            assert_eq!(terminal, expected_terminal, "terminal mismatch for {raw}");
        }
    }

    #[test]
    fn parses_x11_wm_class_and_atspi_state_bits() {
        assert_eq!(
            parse_wm_class(b"navigator\0firefox\0"),
            Some(("navigator".into(), "firefox".into()))
        );
        assert_eq!(parse_wm_class(b"\0\0"), None);

        assert!(has_atspi_state(
            &[1 << ATSPI_STATE_FOCUSED, 0],
            ATSPI_STATE_FOCUSED
        ));
        assert!(!has_atspi_state(
            &[1 << ATSPI_STATE_ACTIVE, 0],
            ATSPI_STATE_FOCUSED
        ));
        assert!(has_atspi_state(
            &[1 << ATSPI_STATE_ACTIVE, 0],
            ATSPI_STATE_ACTIVE
        ));

        let mut attrs = HashMap::new();
        attrs.insert("text-input-type".into(), "password".into());
        assert!(attributes_indicate_password(&attrs));
    }

    #[test]
    fn token_helpers_extract_linux_target_metadata() {
        let token = TargetToken(Arc::new(LinuxTarget {
            display_server: DisplayServer::X11,
            x11_window: Some(0x0420_0007),
            x11_pid: Some(4242),
            atspi_pid: Some(4242),
            compositor_window: None,
            field: None,
            caret: None,
            resumed: AtomicBool::new(false),
            writing: AtomicBool::new(false),
            is_terminal: true,
            app_identity: Some(AppIdentity {
                id: "kitty".into(),
                name: "Kitty".into(),
            }),
            write_allowed: OnceLock::new(),
        }));
        assert!(token_is_terminal(&token));
        assert_eq!(token_x11_window(&token), Some(0x0420_0007));
        assert_eq!(token_display_server(&token), DisplayServer::X11);
        assert!(is_write_allowed(&token));

        let gate = Arc::new(AtomicBool::new(true));
        bind_write_permission(&token, &gate);
        assert!(is_write_allowed(&token));
        gate.store(false, Ordering::Release);
        assert!(!is_write_allowed(&token));
    }

    #[test]
    fn a_flatpak_is_named_by_its_accessible_application() {
        assert!(is_generic_runtime_binary("xdg-dbus-proxy"));
        let picked = |atspi| pick_best_app_raw_id(None, Some("xdg-dbus-proxy"), atspi);
        assert_eq!(
            picked(Some("org.gnome.Ptyxis")).as_deref(),
            Some("org.gnome.Ptyxis")
        );
        assert!(is_terminal_app(&picked(Some("org.gnome.Ptyxis")).unwrap()));
    }

    #[test]
    fn unknown_wayland_focus_is_never_a_move() {
        let snap = AtspiFocusSnapshot::default();
        assert_eq!(snap.protection, ProtectionState::Unknown);
        assert!(!snap.is_protected());

        let focus = |pid, window: Option<&str>| WaylandFocus {
            pid,
            window: window.map(str::to_owned),
        };
        let captured = focus(Some(100), Some("sway:7"));
        for (pid, window, moved) in [
            (None, None, false),
            (Some(100), None, false),
            (None, Some("sway:7"), false),
            (Some(100), Some("sway:7"), false),
            (Some(200), Some("sway:7"), true),
            (Some(200), None, true),
            // Two windows of one process, or a terminal without AT-SPI2.
            (Some(100), Some("sway:8"), true),
            (None, Some("sway:8"), true),
        ] {
            let current = focus(pid, window);
            assert_eq!(captured.moved_to(&current), moved, "{current:?}");
            assert!(!focus(None, None).moved_to(&current));
        }
    }

    fn token_for(raw_id: &str) -> TargetToken {
        let (_, identity, is_terminal) = classify_app(raw_id);
        TargetToken(Arc::new(LinuxTarget {
            display_server: DisplayServer::X11,
            x11_window: None,
            x11_pid: None,
            atspi_pid: None,
            compositor_window: None,
            field: None,
            caret: None,
            resumed: AtomicBool::new(false),
            writing: AtomicBool::new(false),
            is_terminal,
            app_identity: Some(identity),
            write_allowed: OnceLock::new(),
        }))
    }

    #[test]
    fn only_xterm_and_urxvt_need_the_legacy_paste() {
        for legacy in ["XTerm", "UXTerm", "xterm", "URxvt", "rxvt-unicode"] {
            let token = token_for(legacy);
            assert!(token_is_terminal(&token), "{legacy}");
            assert!(token_is_legacy_xterm(&token), "{legacy}");
        }
        for modern in ["st-256color", "kitty", "foot", "firefox"] {
            assert!(!token_is_legacy_xterm(&token_for(modern)), "{modern}");
        }
    }

    #[test]
    fn sway_tree_gives_the_focused_application_only() {
        let tree = br#"{"id":1,"type":"root","focused":false,"name":"root","nodes":[
            {"type":"output","focused":false,"nodes":[
                {"type":"workspace","focused":false,"nodes":[
                    {"id":7,"type":"con","focused":false,"name":"secret title","app_id":"firefox","pid":10,"nodes":[],"floating_nodes":[]},
                    {"id":8,"type":"con","focused":true,"name":"other title","app_id":"foot","pid":11,"nodes":[],"floating_nodes":[]}
                ],"floating_nodes":[]}
            ],"floating_nodes":[]}
        ],"floating_nodes":[]}"#;
        let window = |id: Option<&str>, app_id: Option<&str>| {
            Some(CompositorWindow {
                id: id.map(str::to_owned),
                app_id: app_id.map(str::to_owned),
            })
        };
        assert_eq!(parse_sway_tree(tree), window(Some("sway:8"), Some("foot")));
        assert!(is_terminal_app("foot"));

        // Floating XWayland window: no app_id, but an X11 class.
        let xwayland = br#"{"focused":false,"nodes":[],"floating_nodes":[
            {"focused":true,"app_id":null,"window_properties":{"class":"XTerm","title":"t"},"nodes":[]}]}"#;
        assert_eq!(parse_sway_tree(xwayland), window(None, Some("XTerm")));

        // Empty focused workspace, generic id.
        for (json, id) in [
            (
                r#"{"id":1,"nodes":[{"id":3,"type":"workspace","focused":true,"nodes":[]}]}"#,
                "sway:3",
            ),
            (r#"{"id":4,"focused":true,"app_id":"electron"}"#, "sway:4"),
        ] {
            assert_eq!(parse_sway_tree(json.as_bytes()), window(Some(id), None));
        }
        // Nothing focused, garbage.
        for none in [r#"{"nodes":[{"app_id":"kitty"}]}"#, "[]", ""] {
            assert_eq!(parse_sway_tree(none.as_bytes()), None, "{none}");
        }
    }

    #[test]
    fn hyprland_window_gives_its_address_and_class() {
        for (json, id, app_id) in [
            (
                r#"{"address":"0x1","class":"Alacritty","title":"secret","initialClass":"x","pid":7}"#,
                Some("hyprland:0x1"),
                Some("Alacritty"),
            ),
            (
                r#"{"class":"","initialClass":"org.wezfurlong.wezterm","pid":-1}"#,
                None,
                Some("org.wezfurlong.wezterm"),
            ),
        ] {
            let window = parse_hyprland_window(json.as_bytes()).expect(json);
            assert_eq!(window.id.as_deref(), id, "{json}");
            assert_eq!(window.app_id.as_deref(), app_id, "{json}");
        }
        for none in ["{}", "unknown request"] {
            assert_eq!(parse_hyprland_window(none.as_bytes()), None, "{none}");
        }
        assert!(is_terminal_app("org.wezfurlong.wezterm"));
    }

    #[test]
    fn the_compositor_recognizes_sambler_itself() {
        let own = |app_id: &str| {
            CompositorWindow {
                id: None,
                app_id: Some(app_id.to_owned()),
            }
            .is_own()
        };
        assert!(own("sambler") && own("Sambler") && own("org.sambler.app"));
        assert!(!own("sampler") && !own("org.example.app"));
        assert!(!CompositorWindow::default().is_own());
    }

    /// Serves one canned IPC answer, then keeps the connection as asked.
    fn fake_compositor(
        name: &str,
        request_len: usize,
        reply: Vec<u8>,
        hold: Duration,
    ) -> (PathBuf, thread::JoinHandle<()>) {
        let path = std::env::temp_dir().join(format!("sambler-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.read_exact(&mut vec![0; request_len]).unwrap();
            stream.write_all(&reply).unwrap();
            thread::sleep(hold);
        });
        (path, server)
    }

    #[test]
    fn compositor_ipc_reads_framed_and_streamed_answers_and_never_hangs() {
        let app_id = |window: Option<CompositorWindow>| window.and_then(|w| w.app_id);
        let tree = br#"{"focused":true,"app_id":"kitty"}"#;
        let mut framed = SWAY_MAGIC.to_vec();
        framed.extend_from_slice(&(tree.len() as u32).to_ne_bytes());
        framed.extend_from_slice(&SWAY_GET_TREE.to_ne_bytes());
        framed.extend_from_slice(tree);
        let (path, server) = fake_compositor("sway", 14, framed, Duration::ZERO);
        assert_eq!(app_id(sway_window(&path)).as_deref(), Some("kitty"));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);

        let window = br#"{"class":"foot"}"#.to_vec();
        let (path, server) = fake_compositor("hypr", 14, window, Duration::ZERO);
        assert_eq!(app_id(hyprland_window(&path)).as_deref(), Some("foot"));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);

        // A silent compositor only costs the timeout.
        let (path, server) = fake_compositor("mute", 14, Vec::new(), Duration::from_millis(400));
        let started = Instant::now();
        assert_eq!(hyprland_window(&path), None);
        assert!(started.elapsed() < Duration::from_millis(350));
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_focused_password_protects_whatever_its_pid() {
        let protected = AtspiFocusSnapshot::protected();
        assert!(protected.is_protected());
        assert_eq!(protected.pid, None);
        // Any other focus of another process is stale.
        assert!(!pid_matches(Some(900), Some(2)));
        assert!(pid_matches(Some(2), Some(2)));
        assert!(pid_matches(None, Some(2)));
        assert!(pid_matches(Some(900), None));
    }

    /// Focus on these windows in turn; window 1 is Sambler's, 0 a password.
    fn focus_sequence(windows: &[u32]) -> (Option<TargetChange>, usize) {
        let focus = |window: u32| WaylandFocus {
            pid: None,
            window: Some(window.to_string()),
        };
        let mut seen = windows.iter();
        let mut pauses = 0;
        let change = wayland_focus_change(
            &focus(100),
            || match *seen.next().unwrap() {
                0 => Err(TargetChange::Protected),
                window => Ok((focus(window), window == 1)),
            },
            || pauses += 1,
        );
        (change, pauses)
    }

    #[test]
    fn a_transient_overlay_focus_is_not_a_focus_move() {
        assert_eq!(focus_sequence(&[100]), (None, 0));
        assert_eq!(focus_sequence(&[1, 1, 100]), (None, 2));
        assert_eq!(focus_sequence(&[200]), (Some(TargetChange::FocusMoved), 0));
        assert_eq!(focus_sequence(&[1, 0]), (Some(TargetChange::Protected), 1));
        // Sambler really has the focus: never paste into it.
        assert_eq!(
            focus_sequence(&[1; OWN_FOCUS_RECHECKS + 1]),
            (Some(TargetChange::FocusMoved), OWN_FOCUS_RECHECKS)
        );
    }

    #[test]
    fn own_process_is_recognized_from_proc() {
        assert!(is_own_process(std::process::id()));
        assert!(!is_own_process(1));
        assert_eq!(parse_parent_pid("42 (WebKit (x) y) S 7 1 1 0"), Some(7));
        assert_eq!(parse_parent_pid("garbage"), None);
        assert!(has_nested_pid("Name:\tapp\nNSpid:\t4242\t2\n"));
        assert!(!has_nested_pid("Name:\tapp\nNSpid:\t4242\n"));
        assert!(!has_nested_pid(""));
        // SAFETY: `getppid` takes no arguments and always succeeds.
        let parent = unsafe { libc::getppid() };
        assert_eq!(parent_pid(std::process::id()), u32::try_from(parent).ok());
    }

    #[test]
    fn protection_watch_outlives_ordinary_checks_and_fires_once() {
        let (tx, rx) = mpsc::channel();
        let mut checks = 0;
        let guard = spawn_protection_watch(
            Duration::from_millis(1),
            move || {
                checks += 1;
                checks > 5
            },
            Box::new(move || tx.send(()).unwrap()),
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(()));
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(guard);

        let (tx, rx) = mpsc::channel::<()>();
        let guard = spawn_protection_watch(
            Duration::from_secs(60),
            || true,
            Box::new(move || tx.send(()).unwrap()),
        );
        drop(guard);
        // The callback is dropped unused: the channel closes without a message.
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    /// Run in a sway session with a focused terminal.
    #[test]
    #[ignore = "needs sway, with foot as the focused window"]
    fn live_sway_identifies_the_focused_terminal() {
        let window = compositor_window().expect("answer from sway");
        assert_eq!(window.app_id.as_deref(), Some("foot"));
        assert!(window.id.is_some());
        let probe = LinuxTargetProbe::new();
        let TargetVerdict::Eligible { token, info } = probe.capture() else {
            panic!("a terminal is an ordinary target");
        };
        assert!(token_is_terminal(&token));
        assert_eq!(info.app_identity.unwrap().id, "foot");
        assert_eq!(probe.revalidate(&token), Ok(()));

        // A second window of the same application is another target.
        let mut other = std::process::Command::new("foot").spawn().expect("foot");
        thread::sleep(Duration::from_secs(2));
        let moved = probe.revalidate(&token);
        let _ = other.kill();
        let _ = other.wait();
        assert_eq!(moved, Err(TargetChange::FocusMoved));
        thread::sleep(Duration::from_secs(1));
        assert_eq!(probe.revalidate(&token), Ok(()));
    }
}
