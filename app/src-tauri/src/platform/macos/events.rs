//! macOS lock/unlock, fast user switching and sleep/wake events.
//!
//! `NSWorkspace` reports sleep and user switching, the distributed notification
//! center reports the screen lock. Observers are registered from a dedicated
//! run loop thread and only ever touch thread-safe state, whichever thread
//! macOS delivers a notification on.

use crate::{
    model::SystemEvent,
    ports::{Subscription, SystemEvents},
};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{NSObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFNumberType, CFRetained, CFRunLoop, CFRunLoopSource,
    CFRunLoopSourceContext, CFRunLoopTimer, CFRunLoopTimerContext, CFString, CFType,
    kCFRunLoopDefaultMode,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationName,
    NSNotificationSuspensionBehavior, ns_string,
};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::NonNull,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Longest wait for the listener thread when a subscription is dropped.
const DROP_JOIN_BUDGET: Duration = Duration::from_millis(500);
const DROP_JOIN_SLICE: Duration = Duration::from_millis(5);
/// How often the lock state is checked, in case a notification was dropped, as
/// distributed ones may be under load.
const LOCK_RECHECK_S: f64 = 2.0;
/// Consecutive checks that must find the screen unlocked: the first one may
/// happen in the very instant it locks.
const UNLOCK_CONFIRMATIONS: u8 = 2;

#[derive(Default)]
pub struct MacSystemEvents;

impl MacSystemEvents {
    pub fn new() -> Self {
        Self
    }
}

/// Several notifications describe the same lock or the same sleep.
#[derive(Default)]
struct SessionState {
    screen_locked: bool,
    /// Another user owns the screen (fast user switching).
    switched_out: bool,
    last_locked: Option<bool>,
    last_asleep: Option<bool>,
    /// Checks in a row that found the screen unlocked, contrary to this state.
    seen_unlocked: u8,
}

impl SessionState {
    fn lock_transition(&mut self) -> Option<SystemEvent> {
        let locked = self.screen_locked || self.switched_out;
        if self.last_locked.replace(locked) == Some(locked) {
            return None;
        }
        Some(if locked {
            SystemEvent::SessionLocked
        } else {
            SystemEvent::SessionUnlocked
        })
    }

    fn set_screen_locked(&mut self, locked: bool) -> Option<SystemEvent> {
        self.screen_locked = locked;
        self.seen_unlocked = 0;
        self.lock_transition()
    }

    /// Regular check of the lock, given `None` when macOS does not say. A missed
    /// lock is reported at once: dictated text must not stay readable behind it.
    fn recheck(&mut self, screen_locked: Option<bool>) -> Option<SystemEvent> {
        match (self.screen_locked, screen_locked) {
            (false, Some(true)) => self.set_screen_locked(true),
            (true, Some(false)) => {
                self.seen_unlocked += 1;
                (self.seen_unlocked >= UNLOCK_CONFIRMATIONS)
                    .then(|| self.set_screen_locked(false))
                    .flatten()
            }
            _ => {
                self.seen_unlocked = 0;
                None
            }
        }
    }

    /// Waking up: the lock may have changed meanwhile, and is reported first so
    /// that nobody resumes behind a locked screen.
    fn wake(&mut self, screen_locked: Option<bool>) -> [Option<SystemEvent>; 2] {
        let lock = screen_locked
            .filter(|&locked| locked != self.screen_locked)
            .and_then(|locked| self.set_screen_locked(locked));
        [lock, self.set_asleep(false)]
    }

    /// `screen_locked` is the current state, when macOS tells it: coming back
    /// through the login window may skip the unlock notification.
    fn set_switched_out(
        &mut self,
        switched_out: bool,
        screen_locked: Option<bool>,
    ) -> Option<SystemEvent> {
        self.switched_out = switched_out;
        self.screen_locked = screen_locked.unwrap_or(self.screen_locked);
        self.seen_unlocked = 0;
        self.lock_transition()
    }

    /// State at subscription time: only a locked session is worth an event.
    fn seed(&mut self, screen_locked: bool) -> Option<SystemEvent> {
        // A notification received meanwhile is more recent.
        if self.last_locked.is_some() {
            return None;
        }
        self.set_screen_locked(screen_locked)
            .filter(|_| screen_locked)
    }

    fn set_asleep(&mut self, asleep: bool) -> Option<SystemEvent> {
        if self.last_asleep.replace(asleep) == Some(asleep) {
            return None;
        }
        Some(if asleep {
            SystemEvent::Suspending
        } else {
            SystemEvent::Resumed
        })
    }
}

struct Listener {
    on_event: Box<dyn Fn(SystemEvent) + Send + Sync>,
    stopped: AtomicBool,
    state: Mutex<SessionState>,
}

impl Listener {
    /// Change the state and report what follows from it. The state stays locked
    /// until the event is delivered: notifications come from several threads,
    /// and an unlock must never overtake the lock before it.
    fn apply<E: IntoIterator<Item = SystemEvent>>(
        &self,
        change: impl FnOnce(&mut SessionState) -> E,
    ) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for event in change(&mut state) {
            // A panic must not unwind into the notification center.
            let _ = catch_unwind(AssertUnwindSafe(|| (self.on_event)(event)));
        }
    }
}

/// Whether the screen of this session is locked, without waiting for an event.
/// `None` outside a graphical session.
fn screen_is_locked() -> Option<bool> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> Option<NonNull<CFDictionary>>;
    }
    // SAFETY: returns a dictionary owned by the caller, or NULL.
    let session = unsafe { CGSessionCopyCurrentDictionary().map(|d| CFRetained::from_raw(d)) }?;
    // SAFETY: the session dictionary maps strings to property list values.
    let session = unsafe { session.cast_unchecked::<CFString, CFType>() };
    // The key is only present while the screen is locked.
    Some(
        session
            .get(&CFString::from_static_str("CGSSessionScreenIsLocked"))
            .is_some_and(|value| is_true(&value)),
    )
}

/// The type of the value is not documented: a boolean or a number.
fn is_true(value: &CFType) -> bool {
    if let Some(boolean) = value.downcast_ref::<CFBoolean>() {
        return boolean.as_bool();
    }
    value.downcast_ref::<CFNumber>().is_some_and(|number| {
        let mut integer = 0_i64;
        // SAFETY: `integer` is what this type fills in.
        let known = unsafe { number.value(CFNumberType::SInt64Type, (&raw mut integer).cast()) };
        known && integer != 0
    })
}

define_class!(
    // SAFETY:
    // - `NSObject` has no subclassing requirements.
    // - `Observer` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "SamblerSystemEventsObserver"]
    #[ivars = Arc<Listener>]
    struct Observer;

    impl Observer {
        #[unsafe(method(samblerWillSleep:))]
        fn will_sleep(&self, _notification: &NSNotification) {
            self.ivars().apply(|state| state.set_asleep(true));
        }

        #[unsafe(method(samblerDidWake:))]
        fn did_wake(&self, _notification: &NSNotification) {
            self.ivars()
                .apply(|state| state.wake(screen_is_locked()).into_iter().flatten());
        }

        #[unsafe(method(samblerSwitchedOut:))]
        fn switched_out(&self, _notification: &NSNotification) {
            self.ivars()
                .apply(|state| state.set_switched_out(true, None));
        }

        #[unsafe(method(samblerSwitchedIn:))]
        fn switched_in(&self, _notification: &NSNotification) {
            self.ivars()
                .apply(|state| state.set_switched_out(false, screen_is_locked()));
        }

        #[unsafe(method(samblerScreenLocked:))]
        fn screen_locked(&self, _notification: &NSNotification) {
            self.ivars().apply(|state| state.set_screen_locked(true));
        }

        #[unsafe(method(samblerScreenUnlocked:))]
        fn screen_unlocked(&self, _notification: &NSNotification) {
            self.ivars().apply(|state| state.set_screen_locked(false));
        }
    }
);

impl Observer {
    fn new(listener: Arc<Listener>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(listener);
        // SAFETY: `NSObject`'s `init` has no requirement.
        unsafe { msg_send![super(this), init] }
    }
}

/// Core Foundation run loops and sources may be used from any thread for the
/// only calls made here: signal, wake up, retain and release.
struct CrossThread<T>(T);

// SAFETY: see above; "CFRunLoop is thread-safe" (Threading Programming Guide).
unsafe impl Send for CrossThread<CFRetained<CFRunLoop>> {}
// SAFETY: as above.
unsafe impl Send for CrossThread<CFRetained<CFRunLoopSource>> {}

type RunLoopSlot = Arc<Mutex<Option<CrossThread<CFRetained<CFRunLoop>>>>>;

/// Runs on the listener thread once the subscription is dropped.
unsafe extern "C-unwind" fn stop_current_run_loop(_info: *mut c_void) {
    if let Some(run_loop) = CFRunLoop::current() {
        run_loop.stop();
    }
}

/// A source that ends the run loop it is added to. Signaled before the loop
/// starts, it still ends it: nothing is lost if the subscription drops early.
fn stop_source() -> Option<CFRetained<CFRunLoopSource>> {
    let mut context = CFRunLoopSourceContext {
        version: 0,
        info: std::ptr::null_mut(),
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

/// `info` is the `Listener` given to [`recheck_timer`].
unsafe extern "C-unwind" fn recheck_lock(_timer: *mut CFRunLoopTimer, info: *mut c_void) {
    // SAFETY: `listen` keeps the listener alive until its timer is invalidated.
    let listener = unsafe { &*info.cast::<Listener>() };
    listener.apply(|state| autoreleasepool(|_| state.recheck(screen_is_locked())));
}

/// A timer that notices a missed lock or unlock. It must be invalidated before
/// `listener` goes away.
fn recheck_timer(listener: &Arc<Listener>) -> Option<CFRetained<CFRunLoopTimer>> {
    let mut context = CFRunLoopTimerContext {
        version: 0,
        info: Arc::as_ptr(listener).cast_mut().cast(),
        retain: None,
        release: None,
        copyDescription: None,
    };
    // SAFETY: Core Foundation copies the context, valid for this call. A first
    // date in the past means at once.
    let timer = unsafe {
        CFRunLoopTimer::new(
            None,
            0.0,
            LOCK_RECHECK_S,
            0,
            0,
            Some(recheck_lock),
            &raw mut context,
        )
    }?;
    // Lets macOS group its wakeups with others.
    // SAFETY: a valid timer and a duration.
    unsafe { timer.set_tolerance(LOCK_RECHECK_S / 4.0) };
    Some(timer)
}

fn listen(listener: Arc<Listener>, stop: &CFRunLoopSource, slot: &RunLoopSlot) {
    let Some(run_loop) = CFRunLoop::current() else {
        return;
    };
    // SAFETY: a constant initialized when Core Foundation loads.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(stop), mode);
    let recheck = recheck_timer(&listener);
    run_loop.add_timer(recheck.as_deref(), mode);
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(CrossThread(run_loop));

    let observer = Observer::new(listener.clone());
    let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
    let distributed = NSDistributedNotificationCenter::defaultCenter();
    // SAFETY: constants initialized when AppKit loads.
    let workspace_events: [(&NSNotificationName, Sel); 4] = unsafe {
        [
            (NSWorkspaceWillSleepNotification, sel!(samblerWillSleep:)),
            (NSWorkspaceDidWakeNotification, sel!(samblerDidWake:)),
            (
                NSWorkspaceSessionDidResignActiveNotification,
                sel!(samblerSwitchedOut:),
            ),
            (
                NSWorkspaceSessionDidBecomeActiveNotification,
                sel!(samblerSwitchedIn:),
            ),
        ]
    };
    for (name, selector) in workspace_events {
        // SAFETY: `Observer` implements every selector with one notification.
        unsafe {
            workspace.addObserver_selector_name_object(&observer, selector, Some(name), None);
        }
    }
    for (name, selector) in [
        (
            ns_string!("com.apple.screenIsLocked"),
            sel!(samblerScreenLocked:),
        ),
        (
            ns_string!("com.apple.screenIsUnlocked"),
            sel!(samblerScreenUnlocked:),
        ),
    ] {
        // Immediately: AppKit otherwise holds distributed notifications back
        // while Sambler is in the background, its normal state.
        // SAFETY: as above.
        unsafe {
            distributed.addObserver_selector_name_object_suspensionBehavior(
                &observer,
                selector,
                Some(name),
                None,
                NSNotificationSuspensionBehavior::DeliverImmediately,
            );
        }
    }
    if let Some(locked) = screen_is_locked() {
        listener.apply(|state| state.seed(locked));
    }

    CFRunLoop::run();

    if let Some(recheck) = recheck {
        recheck.invalidate();
    }
    // SAFETY: `observer` is the object registered above.
    unsafe {
        workspace.removeObserver(&observer);
        distributed.removeObserver(&observer);
    }
}

struct MacSubscription {
    listener: Arc<Listener>,
    stop: CrossThread<CFRetained<CFRunLoopSource>>,
    run_loop: RunLoopSlot,
    worker: Option<JoinHandle<()>>,
}

impl Drop for MacSubscription {
    fn drop(&mut self) {
        self.listener.stopped.store(true, Ordering::Release);
        self.stop.0.signal();
        if let Some(run_loop) = &*self.run_loop.lock().unwrap_or_else(|e| e.into_inner()) {
            run_loop.0.wake_up();
        }
        let Some(worker) = self.worker.take() else {
            return;
        };
        // Dropped from an event: the thread ends right after it.
        if worker.thread().id() == thread::current().id() {
            return;
        }
        // Bounded, in case an event is running on that thread and waits for us.
        let deadline = Instant::now() + DROP_JOIN_BUDGET;
        while !worker.is_finished() {
            if Instant::now() >= deadline {
                return;
            }
            thread::sleep(DROP_JOIN_SLICE);
        }
        let _ = worker.join();
    }
}

impl SystemEvents for MacSystemEvents {
    fn subscribe(&self, on_event: Box<dyn Fn(SystemEvent) + Send + Sync>) -> Subscription {
        let Some(stop) = stop_source() else {
            return Box::new(());
        };
        let listener = Arc::new(Listener {
            on_event,
            stopped: AtomicBool::new(false),
            state: Mutex::default(),
        });
        let run_loop = RunLoopSlot::default();
        let worker = {
            let listener = listener.clone();
            let run_loop = run_loop.clone();
            let stop = CrossThread(stop.clone());
            thread::Builder::new()
                .name("sambler-system-events".into())
                .spawn(move || {
                    // Capture the wrapper, not its field.
                    let stop = stop;
                    autoreleasepool(|_| listen(listener, &stop.0, &run_loop));
                })
        };
        Box::new(MacSubscription {
            listener,
            stop: CrossThread(stop),
            run_loop,
            worker: worker.ok(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn overlapping_lock_notifications_are_reported_once() {
        let mut state = SessionState::default();
        assert_eq!(state.seed(false), None);

        // Lock, then switch to another user, and back.
        assert_eq!(
            state.set_screen_locked(true),
            Some(SystemEvent::SessionLocked)
        );
        assert_eq!(state.set_screen_locked(true), None);
        assert_eq!(state.set_switched_out(true, None), None);
        assert_eq!(state.set_switched_out(false, Some(true)), None);
        assert_eq!(
            state.set_screen_locked(false),
            Some(SystemEvent::SessionUnlocked)
        );
        assert_eq!(state.set_screen_locked(false), None);

        // Unlocked while another user still owns the screen.
        assert_eq!(
            state.set_switched_out(true, None),
            Some(SystemEvent::SessionLocked)
        );
        assert_eq!(state.set_screen_locked(true), None);
        assert_eq!(state.set_screen_locked(false), None);
        assert_eq!(
            state.set_switched_out(false, None),
            Some(SystemEvent::SessionUnlocked)
        );
    }

    #[test]
    fn coming_back_never_stays_locked_without_an_unlock_notification() {
        let mut state = SessionState::default();
        state.set_screen_locked(true);
        state.set_switched_out(true, None);
        assert_eq!(
            state.set_switched_out(false, Some(false)),
            Some(SystemEvent::SessionUnlocked)
        );
    }

    #[test]
    fn sambler_started_behind_a_locked_screen_knows_it() {
        let mut state = SessionState::default();
        assert_eq!(state.seed(true), Some(SystemEvent::SessionLocked));
        // A notification that came first wins over the initial state.
        let mut state = SessionState::default();
        state.set_screen_locked(false);
        assert_eq!(state.seed(true), None);
    }

    #[test]
    fn a_missed_lock_is_reported_by_the_first_check() {
        let mut state = SessionState::default();
        state.seed(false);
        for unchanged in [Some(false), None] {
            assert_eq!(state.recheck(unchanged), None);
        }
        assert_eq!(state.recheck(Some(true)), Some(SystemEvent::SessionLocked));
        // Once, whichever comes first of the check and the notification.
        assert_eq!(state.recheck(Some(true)), None);
        assert_eq!(state.set_screen_locked(true), None);
        assert_eq!(state.recheck(Some(false)), None);
        assert_eq!(
            state.recheck(Some(false)),
            Some(SystemEvent::SessionUnlocked)
        );
    }

    #[test]
    fn a_missed_unlock_is_noticed_but_a_fresh_lock_is_trusted() {
        let mut state = SessionState::default();
        assert_eq!(state.recheck(None), None);
        state.set_screen_locked(true);
        for answer in [Some(true), None] {
            // One early answer is not enough, nor two apart.
            assert_eq!(state.recheck(Some(false)), None);
            assert_eq!(state.recheck(answer), None);
        }
        assert_eq!(state.recheck(Some(false)), None);
        assert_eq!(state.set_screen_locked(true), None);
        assert_eq!(state.recheck(Some(false)), None);
        assert_eq!(
            state.recheck(Some(false)),
            Some(SystemEvent::SessionUnlocked)
        );
        assert_eq!(state.recheck(Some(false)), None);
    }

    #[test]
    fn waking_up_reports_the_lock_first() {
        use SystemEvent::{Resumed, SessionLocked, SessionUnlocked};
        let mut state = SessionState::default();
        state.seed(false);
        state.set_asleep(true);
        assert_eq!(state.wake(Some(true)), [Some(SessionLocked), Some(Resumed)]);
        state.set_asleep(true);
        assert_eq!(state.wake(Some(true)), [None, Some(Resumed)]);
        state.set_asleep(true);
        assert_eq!(state.wake(None), [None, Some(Resumed)]);
        state.set_asleep(true);
        assert_eq!(
            state.wake(Some(false)),
            [Some(SessionUnlocked), Some(Resumed)]
        );
        assert_eq!(state.wake(Some(false)), [None, None]);
    }

    #[test]
    fn the_lock_state_may_be_a_boolean_or_a_number() {
        assert!(is_true(CFBoolean::new(true).as_ref()));
        assert!(!is_true(CFBoolean::new(false).as_ref()));
        for (value, expected) in [(0, false), (1, true), (2, true)] {
            assert_eq!(is_true((*CFNumber::new_i32(value)).as_ref()), expected);
        }
        assert!(!is_true((*CFString::from_static_str("1")).as_ref()));
    }

    #[test]
    fn events_are_delivered_in_the_order_of_the_changes() {
        let (tx, rx) = mpsc::sync_channel(8);
        let (entered, locking) = mpsc::sync_channel(1);
        let listener = Listener {
            on_event: Box::new(move |event| {
                if event == SystemEvent::SessionLocked {
                    entered.send(()).unwrap();
                    // The unlock comes while this one is being handled.
                    thread::sleep(Duration::from_millis(50));
                }
                tx.send(event).unwrap();
            }),
            stopped: AtomicBool::new(false),
            state: Mutex::default(),
        };
        thread::scope(|scope| {
            scope.spawn(|| listener.apply(|state| state.set_screen_locked(true)));
            locking.recv().unwrap();
            listener.apply(|state| state.set_screen_locked(false));
        });
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [SystemEvent::SessionLocked, SystemEvent::SessionUnlocked]
        );
    }

    #[test]
    fn sleep_and_wake_are_deduplicated() {
        let mut state = SessionState::default();
        assert_eq!(state.set_asleep(true), Some(SystemEvent::Suspending));
        assert_eq!(state.set_asleep(true), None);
        assert_eq!(state.set_asleep(false), Some(SystemEvent::Resumed));
        assert_eq!(state.set_asleep(false), None);
    }

    #[test]
    fn a_subscription_receives_events_until_it_is_dropped() {
        let (tx, rx) = mpsc::channel();
        let subscription = MacSystemEvents::new().subscribe(Box::new(move |event| {
            let _ = tx.send(event);
        }));
        // Posted inside this process only: the Mac does not go to sleep.
        let post = |name: &NSNotificationName| {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: no object.
            unsafe { center.postNotificationName_object(name, None) };
        };
        // SAFETY: constants initialized when AppKit loads.
        let (sleep, wake) = unsafe {
            (
                NSWorkspaceWillSleepNotification,
                NSWorkspaceDidWakeNotification,
            )
        };
        // Registration happens on the listener thread.
        let deadline = Instant::now() + Duration::from_secs(20);
        let received = loop {
            post(sleep);
            match rx.recv_timeout(Duration::from_millis(50)) {
                // The initial state of a locked CI machine.
                Ok(SystemEvent::SessionLocked) => {}
                Ok(event) => break Some(event),
                Err(_) if Instant::now() >= deadline => break None,
                Err(_) => {}
            }
        };
        assert_eq!(received, Some(SystemEvent::Suspending));

        drop(subscription);
        // Another event, which only the dropped subscription would report.
        post(wake);
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(1)) {
            assert_ne!(event, SystemEvent::Resumed);
        }
    }

    #[test]
    fn dropping_a_subscription_at_once_does_not_hang() {
        let started = Instant::now();
        for _ in 0..20 {
            drop(MacSystemEvents::new().subscribe(Box::new(|_| {})));
        }
        assert!(started.elapsed() < Duration::from_secs(15));
    }
}
