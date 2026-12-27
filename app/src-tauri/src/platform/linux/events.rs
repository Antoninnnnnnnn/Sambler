//! Linux session lock/unlock and suspend/resume events via logind system D-Bus
//! and freedesktop/GNOME ScreenSaver session D-Bus fallback.

use crate::{
    model::SystemEvent,
    ports::{Subscription, SystemEvents},
};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use zbus::{
    blocking::{Connection, MessageIterator, Proxy, connection::Builder as ConnectionBuilder},
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue},
};

const LOGIN1_SERVICE: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIN1_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const DBUS_PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const FDO_SCREENSAVER_IFACE: &str = "org.freedesktop.ScreenSaver";
const GNOME_SCREENSAVER_IFACE: &str = "org.gnome.ScreenSaver";

/// A `Lock` signal only asks for a lock. Time left to the locker to confirm it
/// (`LockedHint`, `ActiveChanged`), which swaylock and i3lock never do.
const LOCK_SIGNAL_GRACE: Duration = Duration::from_secs(2);
/// Bound on every D-Bus call: a wedged service must not stop lock detection.
const DBUS_METHOD_TIMEOUT: Duration = Duration::from_secs(5);
const SUSPEND_INHIBIT_GRACE: Duration = Duration::from_millis(50);
const DROP_JOIN_BUDGET: Duration = Duration::from_millis(200);
const DROP_JOIN_SLICE: Duration = Duration::from_millis(10);

type Callback = Arc<dyn Fn(SystemEvent) + Send + Sync>;

#[derive(Default)]
pub struct LogindSystemEvents;

impl LogindSystemEvents {
    pub fn new() -> Self {
        Self
    }
}

fn notify(callback: &Callback, stop: &AtomicBool, event: SystemEvent) {
    if stop.load(Ordering::Acquire) {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| callback(event)));
}

struct LockState {
    /// `LockedHint`: the durable logind state.
    logind_locked: bool,
    /// A `Lock` signal whose grace period is running.
    lock_requested: bool,
    /// Identifies the latest `Lock` signal.
    lock_request: u64,
    session_active: bool,
    screensaver_active: bool,
    last_emitted: Option<bool>,
}

impl Default for LockState {
    fn default() -> Self {
        Self {
            logind_locked: false,
            lock_requested: false,
            lock_request: 0,
            session_active: true,
            screensaver_active: false,
            last_emitted: None,
        }
    }
}

impl LockState {
    fn effective_locked(&self) -> bool {
        self.logind_locked || self.lock_requested || !self.session_active || self.screensaver_active
    }

    fn transition(&mut self) -> Option<SystemEvent> {
        let locked = self.effective_locked();
        if self.last_emitted == Some(locked) {
            return None;
        }
        self.last_emitted = Some(locked);
        Some(if locked {
            SystemEvent::SessionLocked
        } else {
            SystemEvent::SessionUnlocked
        })
    }

    fn seed_initial(
        &mut self,
        locked_hint: Option<bool>,
        active: Option<bool>,
    ) -> Option<SystemEvent> {
        if let Some(locked) = locked_hint {
            self.logind_locked = locked;
        }
        if let Some(is_active) = active {
            self.session_active = is_active;
        }
        let locked = self.effective_locked();
        self.last_emitted = Some(locked);
        locked.then_some(SystemEvent::SessionLocked)
    }

    /// `Lock` signal: interrupt at once, but only for the grace period. The
    /// returned id is for [`Self::expire_lock_request`].
    fn request_lock(&mut self) -> (u64, Option<SystemEvent>) {
        self.lock_requested = true;
        self.lock_request += 1;
        (self.lock_request, self.transition())
    }

    /// End of the grace period: only the durable state still counts.
    fn expire_lock_request(&mut self, request: u64) -> Option<SystemEvent> {
        if self.lock_request != request {
            return None;
        }
        self.lock_requested = false;
        self.transition()
    }

    /// `Unlock` signal.
    fn unlock(&mut self) -> Option<SystemEvent> {
        self.logind_locked = false;
        self.lock_requested = false;
        self.transition()
    }

    fn set_session_properties(
        &mut self,
        locked_hint: Option<bool>,
        active: Option<bool>,
    ) -> Option<SystemEvent> {
        if let Some(locked) = locked_hint {
            self.logind_locked = locked;
        }
        if let Some(is_active) = active {
            self.session_active = is_active;
        }
        self.transition()
    }

    fn set_screensaver_active(&mut self, active: bool) -> Option<SystemEvent> {
        self.screensaver_active = active;
        self.transition()
    }
}

fn acquire_sleep_delay_inhibitor(conn: &Connection) -> Option<OwnedFd> {
    let manager = Proxy::new(conn, LOGIN1_SERVICE, LOGIN1_PATH, LOGIN1_MANAGER_IFACE).ok()?;
    manager
        .call::<_, _, OwnedFd>(
            "Inhibit",
            &(
                "sleep",
                "Sambler",
                "Clear dictation audio before suspend",
                "delay",
            ),
        )
        .ok()
}

fn resolve_session_path(conn: &Connection) -> Option<OwnedObjectPath> {
    let manager = Proxy::new(conn, LOGIN1_SERVICE, LOGIN1_PATH, LOGIN1_MANAGER_IFACE).ok()?;
    if let Ok(path) =
        manager.call::<_, _, OwnedObjectPath>("GetSessionByPID", &(std::process::id(),))
    {
        return Some(path);
    }
    if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
        && !session_id.is_empty()
        && let Ok(path) =
            manager.call::<_, _, OwnedObjectPath>("GetSession", &(session_id.as_str(),))
    {
        return Some(path);
    }
    manager
        .call::<_, _, OwnedObjectPath>("GetSession", &("auto",))
        .ok()
}

fn read_initial_session_state(
    conn: &Connection,
    session_path: &str,
) -> (Option<bool>, Option<bool>) {
    let Ok(session) = Proxy::new(conn, LOGIN1_SERVICE, session_path, LOGIN1_SESSION_IFACE) else {
        return (None, None);
    };
    let locked_hint = session.get_property::<bool>("LockedHint").ok();
    let active = session.get_property::<bool>("Active").ok();
    (locked_hint, active)
}

fn add_system_match_rules(conn: &Connection, session_path: Option<&str>) {
    let Ok(dbus) = Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    ) else {
        return;
    };

    let sleep_rule = format!(
        "type='signal',sender='{LOGIN1_SERVICE}',interface='{LOGIN1_MANAGER_IFACE}',member='PrepareForSleep'"
    );
    let _: Result<(), _> = dbus.call("AddMatch", &(sleep_rule.as_str(),));

    if let Some(path) = session_path {
        let lock_rule = format!(
            "type='signal',sender='{LOGIN1_SERVICE}',path='{path}',interface='{LOGIN1_SESSION_IFACE}',member='Lock'"
        );
        let unlock_rule = format!(
            "type='signal',sender='{LOGIN1_SERVICE}',path='{path}',interface='{LOGIN1_SESSION_IFACE}',member='Unlock'"
        );
        let props_rule = format!(
            "type='signal',sender='{LOGIN1_SERVICE}',path='{path}',interface='{DBUS_PROPERTIES_IFACE}',member='PropertiesChanged'"
        );
        for rule in [&lock_rule, &unlock_rule, &props_rule] {
            let _: Result<(), _> = dbus.call("AddMatch", &(rule.as_str(),));
        }
    }
}

fn add_screensaver_match_rules(conn: &Connection) {
    let Ok(dbus) = Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    ) else {
        return;
    };

    for iface in [FDO_SCREENSAVER_IFACE, GNOME_SCREENSAVER_IFACE] {
        let rule = format!("type='signal',interface='{iface}',member='ActiveChanged'");
        let _: Result<(), _> = dbus.call("AddMatch", &(rule.as_str(),));
    }
}

fn connect(builder: zbus::Result<ConnectionBuilder<'_>>) -> Option<Connection> {
    builder
        .ok()?
        .method_timeout(DBUS_METHOD_TIMEOUT)
        .build()
        .ok()
}

fn register_connection(
    conn: &Connection,
    stop: &AtomicBool,
    conn_slot: &Mutex<Option<Connection>>,
) -> bool {
    let mut slot = conn_slot.lock().unwrap_or_else(|e| e.into_inner());
    if stop.load(Ordering::Acquire) {
        return false;
    }
    *slot = Some(conn.clone());
    true
}

fn expire_lock_request_later(
    callback: &Callback,
    stop: &Arc<AtomicBool>,
    lock_state: &Arc<Mutex<LockState>>,
    request: u64,
) {
    let expire = {
        let (callback, stop, lock_state) = (callback.clone(), stop.clone(), lock_state.clone());
        move |grace| {
            thread::sleep(grace);
            let event = lock_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .expire_lock_request(request);
            if let Some(event) = event {
                notify(&callback, &stop, event);
            }
        }
    };
    let later = expire.clone();
    if thread::Builder::new()
        .name("sambler-lock-grace".into())
        .spawn(move || later(LOCK_SIGNAL_GRACE))
        .is_err()
    {
        // Never leave Sambler locked for want of a thread.
        expire(Duration::ZERO);
    }
}

fn run_system_listener(
    callback: Callback,
    stop: Arc<AtomicBool>,
    conn_slot: Arc<Mutex<Option<Connection>>>,
    lock_state: Arc<Mutex<LockState>>,
) {
    let Some(conn) = connect(ConnectionBuilder::system()) else {
        // System D-Bus unavailable (e.g. container / WSL): exit gracefully.
        return;
    };

    if !register_connection(&conn, &stop, &conn_slot) {
        let _ = conn.close();
        return;
    }

    // Listen before subscribing and reading the state: a lock that happens
    // meanwhile waits here instead of being lost.
    let messages = MessageIterator::from(&conn);

    // Hold a logind sleep delay inhibitor so PrepareForSleep(true) lets Sambler
    // disarm standby and zeroize pre-roll RAM before the kernel suspends.
    let mut sleep_inhibitor = acquire_sleep_delay_inhibitor(&conn);

    let session_path = resolve_session_path(&conn);
    add_system_match_rules(&conn, session_path.as_ref().map(|p| p.as_str()));

    if let Some(path) = session_path.as_ref() {
        let (locked_hint, active) = read_initial_session_state(&conn, path.as_str());
        let initial_event = lock_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .seed_initial(locked_hint, active);
        if let Some(event) = initial_event {
            notify(&callback, &stop, event);
        }
    }

    for msg in messages {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(msg) = msg else {
            break;
        };
        let header = msg.header();
        let iface = header.interface().map(|i| i.as_str());
        let member = header.member().map(|m| m.as_str());
        let path = header.path().map(|p| p.as_str());

        match (iface, member) {
            (Some(LOGIN1_MANAGER_IFACE), Some("PrepareForSleep")) => {
                if let Ok(sleeping) = msg.body().deserialize::<bool>() {
                    if sleeping {
                        notify(&callback, &stop, SystemEvent::Suspending);
                        if !stop.load(Ordering::Acquire) {
                            thread::sleep(SUSPEND_INHIBIT_GRACE);
                        }
                        // Release the delay inhibitor so logind proceeds with suspend.
                        sleep_inhibitor = None;
                    } else {
                        sleep_inhibitor = acquire_sleep_delay_inhibitor(&conn);
                        notify(&callback, &stop, SystemEvent::Resumed);
                    }
                }
            }
            (Some(LOGIN1_SESSION_IFACE), Some("Lock"))
                if session_path
                    .as_ref()
                    .is_some_and(|p| Some(p.as_str()) == path) =>
            {
                let (request, event) = lock_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .request_lock();
                if let Some(event) = event {
                    notify(&callback, &stop, event);
                }
                expire_lock_request_later(&callback, &stop, &lock_state, request);
            }
            (Some(LOGIN1_SESSION_IFACE), Some("Unlock"))
                if session_path
                    .as_ref()
                    .is_some_and(|p| Some(p.as_str()) == path) =>
            {
                let event = lock_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .unlock();
                if let Some(event) = event {
                    notify(&callback, &stop, event);
                }
            }
            (Some(DBUS_PROPERTIES_IFACE), Some("PropertiesChanged"))
                if session_path
                    .as_ref()
                    .is_some_and(|p| Some(p.as_str()) == path) =>
            {
                if let Ok((changed_iface, changed, _)) =
                    msg.body()
                        .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                    && changed_iface == LOGIN1_SESSION_IFACE
                {
                    let locked_hint = changed
                        .get("LockedHint")
                        .and_then(|val| bool::try_from(val).ok());
                    let active = changed
                        .get("Active")
                        .and_then(|val| bool::try_from(val).ok());
                    if locked_hint.is_some() || active.is_some() {
                        let event = lock_state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .set_session_properties(locked_hint, active);
                        if let Some(event) = event {
                            notify(&callback, &stop, event);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    drop(sleep_inhibitor);
    let _ = conn_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
}

fn run_screensaver_listener(
    callback: Callback,
    stop: Arc<AtomicBool>,
    conn_slot: Arc<Mutex<Option<Connection>>>,
    lock_state: Arc<Mutex<LockState>>,
) {
    let Some(conn) = connect(ConnectionBuilder::session()) else {
        return;
    };

    if !register_connection(&conn, &stop, &conn_slot) {
        let _ = conn.close();
        return;
    }

    let messages = MessageIterator::from(&conn);
    add_screensaver_match_rules(&conn);

    for msg in messages {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(msg) = msg else {
            break;
        };
        let header = msg.header();
        let iface = header.interface().map(|i| i.as_str());
        let member = header.member().map(|m| m.as_str());

        if matches!(
            (iface, member),
            (
                Some(FDO_SCREENSAVER_IFACE | GNOME_SCREENSAVER_IFACE),
                Some("ActiveChanged")
            )
        ) && let Ok(active) = msg.body().deserialize::<bool>()
        {
            let event = lock_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_screensaver_active(active);
            if let Some(event) = event {
                notify(&callback, &stop, event);
            }
        }
    }

    let _ = conn_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
}

fn close_connections_detached(conns: Vec<Connection>) {
    if conns.is_empty() {
        return;
    }
    let pending = Arc::new(Mutex::new(Some(conns)));
    let pending_thread = pending.clone();
    let spawned = thread::Builder::new()
        .name("sambler-dbus-close".into())
        .spawn(move || {
            if let Some(conns) = pending_thread
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                for conn in conns {
                    let _ = conn.close();
                }
            }
        });
    if spawned.is_err()
        && let Ok(handle) = tokio::runtime::Handle::try_current()
        && let Some(conns) = pending.lock().unwrap_or_else(|e| e.into_inner()).take()
    {
        for conn in conns {
            let async_conn = conn.into_inner();
            handle.spawn(async move {
                let _ = async_conn.close().await;
            });
        }
    }
}

struct LogindSubscription {
    stop: Arc<AtomicBool>,
    system_conn: Arc<Mutex<Option<Connection>>>,
    session_conn: Arc<Mutex<Option<Connection>>>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for LogindSubscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let mut conns = Vec::new();
        for slot in [&self.system_conn, &self.session_conn] {
            if let Some(conn) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                conns.push(conn);
            }
        }
        close_connections_detached(conns);

        // Never block a Tokio worker thread waiting on D-Bus teardown; detach
        // listener threads when dropped inside a runtime, and bound join waits
        // outside a runtime so a wedged bus can never deadlock shutdown.
        let mut workers = std::mem::take(&mut self.threads);
        if tokio::runtime::Handle::try_current().is_ok() {
            return;
        }
        let current_id = thread::current().id();
        workers.retain(|w| w.thread().id() != current_id);
        let deadline = Instant::now() + DROP_JOIN_BUDGET;
        loop {
            let mut i = 0;
            while i < workers.len() {
                if workers[i].is_finished() {
                    let _ = workers.swap_remove(i).join();
                } else {
                    i += 1;
                }
            }
            if workers.is_empty() {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(DROP_JOIN_SLICE));
        }
    }
}

impl SystemEvents for LogindSystemEvents {
    fn subscribe(&self, on_event: Box<dyn Fn(SystemEvent) + Send + Sync>) -> Subscription {
        let callback: Callback = Arc::from(on_event);
        let stop = Arc::new(AtomicBool::new(false));
        let system_conn = Arc::new(Mutex::new(None));
        let session_conn = Arc::new(Mutex::new(None));
        let lock_state = Arc::new(Mutex::new(LockState::default()));
        let mut threads = Vec::new();

        {
            let cb = callback.clone();
            let worker_stop = stop.clone();
            let worker_conn = system_conn.clone();
            let worker_state = lock_state.clone();
            if let Ok(worker) = thread::Builder::new()
                .name("sambler-logind-events".into())
                .spawn(move || run_system_listener(cb, worker_stop, worker_conn, worker_state))
            {
                threads.push(worker);
            }
        }

        {
            let cb = callback;
            let worker_stop = stop.clone();
            let worker_conn = session_conn.clone();
            let worker_state = lock_state;
            if let Ok(worker) = thread::Builder::new()
                .name("sambler-screensaver-events".into())
                .spawn(move || run_screensaver_listener(cb, worker_stop, worker_conn, worker_state))
            {
                threads.push(worker);
            }
        }

        if threads.is_empty() {
            return Box::new(());
        }

        Box::new(LogindSubscription {
            stop,
            system_conn,
            session_conn,
            threads,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_state_dedupes_and_tracks_active_and_screensaver() {
        let mut state = LockState::default();
        assert_eq!(state.seed_initial(Some(false), Some(true)), None);

        // Logind lock + ScreenSaver lock only emit once.
        assert_eq!(
            state.set_session_properties(Some(true), None),
            Some(SystemEvent::SessionLocked)
        );
        assert_eq!(state.set_screensaver_active(true), None);
        assert_eq!(state.unlock(), None);
        assert_eq!(
            state.set_screensaver_active(false),
            Some(SystemEvent::SessionUnlocked)
        );

        // VT switch (Active == false) locks, returning (Active == true) unlocks.
        assert_eq!(
            state.set_session_properties(None, Some(false)),
            Some(SystemEvent::SessionLocked)
        );
        assert_eq!(
            state.set_session_properties(None, Some(true)),
            Some(SystemEvent::SessionUnlocked)
        );

        // Returning to a still-locked VT must not emit SessionUnlocked.
        assert_eq!(
            state.set_session_properties(Some(true), Some(false)),
            Some(SystemEvent::SessionLocked)
        );
        assert_eq!(state.set_session_properties(None, Some(true)), None);
        assert_eq!(state.unlock(), Some(SystemEvent::SessionUnlocked));
    }

    #[test]
    fn a_lock_signal_without_locked_hint_only_interrupts() {
        // swaylock started by `loginctl lock-session`: `Lock`, then nothing.
        let mut state = LockState::default();
        assert_eq!(state.seed_initial(Some(false), Some(true)), None);
        let (request, event) = state.request_lock();
        assert_eq!(event, Some(SystemEvent::SessionLocked));
        assert_eq!(
            state.expire_lock_request(request),
            Some(SystemEvent::SessionUnlocked)
        );
        assert!(!state.effective_locked());

        // A repeated signal restarts the grace period and interrupts again.
        let (first, event) = state.request_lock();
        assert_eq!(event, Some(SystemEvent::SessionLocked));
        let (second, event) = state.request_lock();
        assert_eq!(event, None);
        assert_eq!(state.expire_lock_request(first), None);
        assert!(state.effective_locked());
        assert_eq!(
            state.expire_lock_request(second),
            Some(SystemEvent::SessionUnlocked)
        );
    }

    #[test]
    fn a_confirmed_lock_signal_lasts_until_the_unlock() {
        // GNOME and KDE set `LockedHint` (or report the screen saver) in time.
        for confirm in [
            (|state| state.set_session_properties(Some(true), None))
                as fn(&mut LockState) -> Option<SystemEvent>,
            |state| state.set_screensaver_active(true),
        ] {
            let mut state = LockState::default();
            state.seed_initial(Some(false), Some(true));
            let (request, _) = state.request_lock();
            assert_eq!(confirm(&mut state), None);
            assert_eq!(state.expire_lock_request(request), None);
            assert!(state.effective_locked());
            assert_eq!(state.unlock(), {
                let screensaver = state.screensaver_active;
                (!screensaver).then_some(SystemEvent::SessionUnlocked)
            });
        }
    }

    #[test]
    fn the_grace_period_ends_by_itself() {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let callback: Callback = Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(LockState::default()));
        let (request, _) = state.lock().unwrap().request_lock();
        expire_lock_request_later(&callback, &stop, &state, request);
        assert_eq!(
            rx.recv_timeout(LOCK_SIGNAL_GRACE + Duration::from_secs(5)),
            Ok(SystemEvent::SessionUnlocked)
        );
    }

    #[test]
    fn lock_state_emits_locked_when_session_starts_locked_or_inactive() {
        let mut locked_start = LockState::default();
        assert_eq!(
            locked_start.seed_initial(Some(true), Some(true)),
            Some(SystemEvent::SessionLocked)
        );

        let mut inactive_start = LockState::default();
        assert_eq!(
            inactive_start.seed_initial(Some(false), Some(false)),
            Some(SystemEvent::SessionLocked)
        );
    }
}
