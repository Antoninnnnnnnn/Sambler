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
    CFBoolean, CFDictionary, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext,
    CFString, CFType, kCFRunLoopDefaultMode,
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
        self.lock_transition()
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
    fn apply(&self, change: impl FnOnce(&mut SessionState) -> Option<SystemEvent>) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let event = change(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(event) = event {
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
            .is_some_and(|value| {
                value
                    .downcast_ref::<CFBoolean>()
                    .is_some_and(CFBoolean::as_bool)
            }),
    )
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
            self.ivars().apply(|state| state.set_asleep(false));
        }

        #[unsafe(method(samblerSwitchedOut:))]
        fn switched_out(&self, _notification: &NSNotification) {
            self.ivars()
                .apply(|state| state.set_switched_out(true, None));
        }

        #[unsafe(method(samblerSwitchedIn:))]
        fn switched_in(&self, _notification: &NSNotification) {
            let locked = screen_is_locked();
            self.ivars()
                .apply(|state| state.set_switched_out(false, locked));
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

fn listen(listener: Arc<Listener>, stop: &CFRunLoopSource, slot: &RunLoopSlot) {
    let Some(run_loop) = CFRunLoop::current() else {
        return;
    };
    // SAFETY: a constant initialized when Core Foundation loads.
    run_loop.add_source(Some(stop), unsafe { kCFRunLoopDefaultMode });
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
