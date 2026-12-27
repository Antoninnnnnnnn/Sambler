//! Linux target field probe (X11 EWMH + AT-SPI2 password detection).
//!
//! Privacy rule: never reads document text, clipboard contents or window titles
//! (`WM_NAME` / `_NET_WM_NAME`). Only inspects AT-SPI2 role/state/attributes
//! (for password field protection), X11 `_NET_ACTIVE_WINDOW` / `_NET_WM_PID` /
//! `WM_CLASS`, and `/proc/<pid>/{exe,comm}` base names.

use super::session;
use crate::{
    ipc::DisplayServer,
    ports::{
        AppKind, TargetChange, TargetInfo, TargetProbe, TargetToken, TargetVerdict,
        UncertainReason, WatchGuard,
    },
    settings::AppIdentity,
};
use std::{
    collections::HashMap,
    path::Path,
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

/// AT-SPI2 `ATSPI_ROLE_PASSWORD_TEXT` from `atspi-constants.h`.
const ATSPI_ROLE_PASSWORD_TEXT: u32 = 40;
/// AT-SPI2 `ATSPI_STATE_ACTIVE` bit index.
const ATSPI_STATE_ACTIVE: u32 = 1;
/// AT-SPI2 `ATSPI_STATE_FOCUSED` bit index.
const ATSPI_STATE_FOCUSED: u32 = 12;

const ATSPI_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const ATSPI_QUERY_TIMEOUT: Duration = Duration::from_millis(140);
const ATSPI_TREE_BUDGET: Duration = Duration::from_millis(90);
const ATSPI_RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
const X11_WATCH_PERIOD: Duration = Duration::from_millis(150);
const WAYLAND_WATCH_PERIOD: Duration = Duration::from_millis(200);
const X11_PARENT_WALK_MAX: usize = 8;

/// Internal metadata stored inside [`TargetToken`].
#[derive(Clone, Debug)]
pub(crate) struct LinuxTarget {
    pub(crate) display_server: DisplayServer,
    pub(crate) x11_window: Option<u32>,
    pub(crate) x11_pid: Option<u32>,
    pub(crate) atspi_pid: Option<u32>,
    pub(crate) is_terminal: bool,
    #[allow(dead_code)]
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

/// Query `org.a11y.Status.IsEnabled` on the session D-Bus.
#[allow(dead_code)]
pub(crate) fn a11y_enabled() -> Option<bool> {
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
            DisplayServer::Wayland | DisplayServer::Unknown | DisplayServer::Windows => {
                // On Wayland compositors intentionally hide foreign window metadata.
                // Check AT-SPI2 for password fields and Sambler self-focus, and
                // never falsely block dictation into normal applications.
                let atspi = self.atspi.query_focus(None, ATSPI_QUERY_TIMEOUT);
                if atspi.is_protected() {
                    return TargetVerdict::Protected;
                }
                if atspi.pid == Some(my_pid) {
                    return TargetVerdict::Sambler;
                }

                let proc_name = atspi.pid.and_then(proc_app_name);
                let raw_id =
                    pick_best_app_raw_id(None, proc_name.as_deref(), atspi.app_name.as_deref());
                let (app, app_identity, is_terminal) = match raw_id {
                    Some(raw) => {
                        let (kind, ident, term) = classify_app(&raw);
                        (kind, Some(ident), term)
                    }
                    None => (AppKind::Other, None, false),
                };

                let target = LinuxTarget {
                    display_server: if server == DisplayServer::Wayland {
                        DisplayServer::Wayland
                    } else {
                        server
                    },
                    x11_window: None,
                    x11_pid: None,
                    atspi_pid: atspi.pid,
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

    fn watch(
        &self,
        token: &TargetToken,
        on_change: Box<dyn FnOnce(TargetChange) + Send>,
    ) -> WatchGuard {
        let Some(target) = token.0.downcast_ref::<LinuxTarget>().cloned() else {
            return Box::new(());
        };
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stop = stopped.clone();
        let atspi = self.atspi.clone();
        let period = match target.display_server {
            DisplayServer::X11 => X11_WATCH_PERIOD,
            _ => WAYLAND_WATCH_PERIOD,
        };

        let handle = thread::Builder::new()
            .name("sambler-linux-watch".into())
            .spawn(move || {
                let mut callback = Some(on_change);
                while !worker_stop.load(Ordering::Acquire) {
                    thread::park_timeout(period);
                    if worker_stop.load(Ordering::Acquire) {
                        break;
                    }

                    let change = check_target_change(&target, &atspi);
                    if let Some(change) = change {
                        if !worker_stop.load(Ordering::Acquire)
                            && let Some(cb) = callback.take()
                        {
                            cb(change);
                        }
                        break;
                    }
                }
            });

        match handle {
            Ok(join) => Box::new(WatchHandle {
                stopped,
                thread: join.thread().clone(),
            }),
            Err(_) => Box::new(()),
        }
    }

    fn revalidate(&self, token: &TargetToken) -> Result<(), TargetChange> {
        let Some(target) = token.0.downcast_ref::<LinuxTarget>() else {
            return Err(TargetChange::Unknown);
        };
        match check_target_change(target, &self.atspi) {
            Some(change) => Err(change),
            None => Ok(()),
        }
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

    let current = atspi.query_focus(None, ATSPI_QUERY_TIMEOUT);
    if current.is_protected() {
        return Some(TargetChange::Protected);
    }
    if target.display_server == DisplayServer::Wayland
        && wayland_pid_changed(target.atspi_pid, current.pid)
    {
        return Some(TargetChange::FocusMoved);
    }
    None
}

fn wayland_pid_changed(captured_pid: Option<u32>, current_pid: Option<u32>) -> bool {
    matches!((captured_pid, current_pid), (Some(expected), Some(current)) if expected != current)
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
}

impl AtspiFocusSnapshot {
    fn is_protected(&self) -> bool {
        self.protection == ProtectionState::Protected
    }
}

#[derive(Clone, Debug)]
struct TrackedAccessible {
    sender: String,
    path: String,
}

struct AtspiState {
    tracked: Option<TrackedAccessible>,
}

enum AtspiRequest {
    QueryFocus {
        expected_pid: Option<u32>,
        reply: mpsc::SyncSender<AtspiFocusSnapshot>,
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
                let AtspiRequest::QueryFocus {
                    expected_pid,
                    reply,
                } = req;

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
                    guard.tracked = Some(TrackedAccessible {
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
    tracked: Option<&TrackedAccessible>,
    expected_pid: Option<u32>,
) -> (AtspiFocusSnapshot, bool) {
    if let Some(acc) = tracked {
        match atspi_get_state(conn, &acc.sender, &acc.path) {
            Ok(states) if has_atspi_state(&states, ATSPI_STATE_FOCUSED) => {
                let pid = dbus_sender_pid(conn, &acc.sender);
                // When an active PID was supplied, ignore stale AT-SPI2 focus
                // from a different process that has not yet emitted a new signal.
                if expected_pid.is_none() || pid.is_none() || pid == expected_pid {
                    let (protection, bus_error) =
                        atspi_protection_state(conn, &acc.sender, &acc.path);
                    if bus_error {
                        return (AtspiFocusSnapshot::default(), true);
                    }
                    let app_name = atspi_app_name(conn, &acc.sender, &acc.path);
                    return (
                        AtspiFocusSnapshot {
                            protection,
                            pid,
                            app_name,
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

    for (sender, app_path) in apps {
        if Instant::now() >= deadline {
            break;
        }
        let pid = dbus_sender_pid(conn, &sender);
        if let Some(want_pid) = expected_pid
            && pid != Some(want_pid)
        {
            continue;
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
            let app_name = atspi_accessible_name(conn, &sender, app_path.as_str());
            let mut visited = 0usize;
            if let Some(focused_path) = find_focused_descendant(
                conn,
                &win_sender,
                win_path.as_str(),
                0,
                &mut visited,
                deadline,
            ) {
                let (protection, bus_error) =
                    atspi_protection_state(conn, &win_sender, &focused_path);
                if bus_error {
                    return (AtspiFocusSnapshot::default(), true);
                }
                return (
                    AtspiFocusSnapshot {
                        protection,
                        pid,
                        app_name,
                    },
                    false,
                );
            }
            return (
                AtspiFocusSnapshot {
                    protection: ProtectionState::Unknown,
                    pid,
                    app_name,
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
) -> Option<String> {
    if depth > 6 || *visited >= 64 || Instant::now() >= deadline {
        return None;
    }
    *visited += 1;

    if let Ok(states) = atspi_get_state(conn, sender, path)
        && has_atspi_state(&states, ATSPI_STATE_FOCUSED)
    {
        return Some(path.to_owned());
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
            | "rio"
            | "sakura"
            | "mate-terminal"
            | "kgx"
            | "gnome-console"
            | "qterminal"
            | "lxterminal"
            | "guake"
            | "yakuake"
            | "tilda"
            | "contour"
            | "blackbox"
            | "warp-terminal"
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
        "st" => (AppKind::Other, "st", "st"),
        "rio" => (AppKind::Other, "rio", "Rio"),
        "sakura" => (AppKind::Other, "sakura", "Sakura"),
        "mate-terminal" => (AppKind::Other, "mate-terminal", "MATE Terminal"),
        "kgx" | "gnome-console" => (AppKind::Other, "gnome-console", "Console"),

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
            "rio",
            "sakura",
            "mate-terminal",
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
    fn protection_state_defaults_to_unknown_and_wayland_pid_change_detects_mismatch() {
        let snap = AtspiFocusSnapshot::default();
        assert_eq!(snap.protection, ProtectionState::Unknown);
        assert!(!snap.is_protected());

        assert!(!wayland_pid_changed(None, Some(100)));
        assert!(!wayland_pid_changed(Some(100), None));
        assert!(!wayland_pid_changed(Some(100), Some(100)));
        assert!(wayland_pid_changed(Some(100), Some(200)));
    }
}
