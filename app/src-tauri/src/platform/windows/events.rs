use crate::{
    model::SystemEvent,
    ports::{Subscription, SystemEvents},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows::Win32::{
    Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Power::{RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification},
        RemoteDesktop::{
            NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
            WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSINFOEXW,
            WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx,
            WTSUnRegisterSessionNotification,
        },
        Threading::GetCurrentThreadId,
    },
    UI::WindowsAndMessaging::*,
};
use windows::core::{PCWSTR, PWSTR, w};

#[derive(Default)]
pub struct WtsSystemEvents;
impl WtsSystemEvents {
    pub fn new() -> Self {
        Self
    }
}

type Callback = Box<dyn Fn(SystemEvent) + Send + Sync>;
const CLASS: PCWSTR = w!("SamblerPlatformSystemEventsV1");
const WM_APP_STOP: u32 = WM_APP + 1;
const WTS_RETRY_DELAYS_MS: [u64; 4] = [150, 300, 600, 1000];
/// Runs while the lock state is unknown: registration failed, or Windows could
/// not tell the state of a session that was just connected.
const SESSION_TIMER: usize = 1;
const SESSION_TIMER_PERIOD_MS: u32 = 5_000;

/// Whether this session is locked, `None` when Windows cannot tell.
fn query_session_locked() -> Option<bool> {
    let mut buffer = PWSTR::null();
    let mut size = 0;
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut size,
        )
    }
    .ok()?;
    if buffer.is_null() {
        return None;
    }
    let flags = (size as usize >= size_of::<WTSINFOEXW>())
        .then(|| {
            // SAFETY: Windows returned a whole WTSINFOEXW, whose only union
            // member is level 1.
            let info = unsafe { &*buffer.0.cast::<WTSINFOEXW>() };
            (info.Level == 1).then_some(unsafe { info.Data.WTSInfoExLevel1.SessionFlags })
        })
        .flatten();
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    locked_from_flags(flags?)
}

/// `SessionFlags` since Windows 8; Windows 7 had the two values swapped.
fn locked_from_flags(flags: i32) -> Option<bool> {
    match flags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None, // WTS_SESSIONSTATE_UNKNOWN
    }
}

fn lock_event(locked: bool) -> SystemEvent {
    if locked {
        SystemEvent::SessionLocked
    } else {
        SystemEvent::SessionUnlocked
    }
}

fn start_session_timer(hwnd: HWND) {
    let _ = unsafe { SetTimer(Some(hwnd), SESSION_TIMER, SESSION_TIMER_PERIOD_MS, None) };
}

/// A connected session may still show its lock screen: Windows has to be asked.
fn is_session_connect(message: u32, code: u32) -> bool {
    message == WM_WTSSESSION_CHANGE && matches!(code, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT)
}

fn notification(message: u32, code: u32) -> Option<SystemEvent> {
    match (message, code) {
        (
            WM_WTSSESSION_CHANGE,
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT,
        ) => Some(SystemEvent::SessionLocked),
        (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK) => Some(SystemEvent::SessionUnlocked),
        (WM_POWERBROADCAST, PBT_APMSUSPEND) => Some(SystemEvent::Suspending),
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => {
            Some(SystemEvent::Resumed)
        }
        (WM_QUERYENDSESSION, _) => Some(SystemEvent::Suspending),
        (WM_ENDSESSION, 1..) => Some(SystemEvent::Suspending),
        // The shutdown announced by WM_QUERYENDSESSION was cancelled.
        (WM_ENDSESSION, 0) => Some(SystemEvent::Resumed),
        _ => None,
    }
}

fn notify(callback: &Callback, event: SystemEvent) {
    // Keep an unwinding callback from crossing the Win32 ABI.
    let _ = catch_unwind(AssertUnwindSafe(|| callback(event)));
}

unsafe extern "system" fn wndproc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_APP_STOP {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    let code = w.0 as u32;
    let event = if is_session_connect(message, code) {
        let locked = query_session_locked();
        if locked.is_none() {
            // Stay as we are, normally locked by the disconnection, until known.
            start_session_timer(hwnd);
        }
        locked.map(lock_event)
    } else {
        notification(message, code)
    };
    if let Some(event) = event {
        let callback = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Callback;
        if let Some(callback) = unsafe { callback.as_ref() } {
            notify(callback, event);
        }
        return if message == WM_ENDSESSION {
            LRESULT(0)
        } else {
            LRESULT(1)
        };
    }
    if message == WM_CLOSE {
        // The owner thread must unregister WTS/power notifications before destroying the window.
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

fn register_wts_with_retry(hwnd: HWND, stop: &AtomicBool) -> bool {
    if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok() {
        return true;
    }
    // At Windows boot, TermService may still be starting; retry with bounded backoff.
    for delay_ms in WTS_RETRY_DELAYS_MS {
        let mut remaining = delay_ms;
        while remaining > 0 {
            if stop.load(Ordering::Acquire) {
                return false;
            }
            let step = remaining.min(50);
            thread::sleep(Duration::from_millis(step));
            remaining -= step;
        }
        if stop.load(Ordering::Acquire) {
            return false;
        }
        if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok() {
            return true;
        }
    }
    false
}

struct WindowReady {
    hwnd: usize,
    thread_id: u32,
}

fn run(callback: &Callback, stop: &AtomicBool, ready: mpsc::Sender<WindowReady>) -> Option<()> {
    let instance = unsafe { GetModuleHandleW(None) }.ok()?.into();
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    if !REGISTERED.get_or_init(|| unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        }) != 0
    }) {
        return None;
    }
    // A hidden, ordinary top-level window receives power broadcasts; an
    // HWND_MESSAGE window does not.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            CLASS,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .ok()?;
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, callback as *const Callback as isize) };

    // Register for Windows 11 Modern Standby (S0ix) suspend/resume broadcasts.
    let power_notify =
        unsafe { RegisterSuspendResumeNotification(HANDLE(hwnd.0), DEVICE_NOTIFY_WINDOW_HANDLE) }
            .ok();

    let thread_id = unsafe { GetCurrentThreadId() };
    let mut wts_registered = false;
    if ready
        .send(WindowReady {
            hwnd: hwnd.0 as usize,
            thread_id,
        })
        .is_ok()
    {
        wts_registered = register_wts_with_retry(hwnd, stop);
        if !stop.load(Ordering::Acquire) {
            if !wts_registered {
                // The port has no error return; fail closed so capture cannot arm
                // safely, and keep trying.
                notify(callback, SystemEvent::SessionLocked);
                start_session_timer(hwnd);
            } else if query_session_locked() == Some(true) {
                // Started behind the lock screen: no notification will tell.
                notify(callback, SystemEvent::SessionLocked);
            }
        }
        let mut message = MSG::default();
        while !stop.load(Ordering::Acquire)
            && unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0
        {
            if stop.load(Ordering::Acquire) {
                break;
            }
            if message.message == WM_TIMER && message.wParam.0 == SESSION_TIMER {
                wts_registered = wts_registered
                    || unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }
                        .is_ok();
                if wts_registered && let Some(locked) = query_session_locked() {
                    let _ = unsafe { KillTimer(Some(hwnd), SESSION_TIMER) };
                    notify(callback, lock_event(locked));
                }
                continue;
            }
            unsafe { DispatchMessageW(&message) };
        }
    }
    unsafe {
        if wts_registered {
            let _ = WTSUnRegisterSessionNotification(hwnd);
        }
        if let Some(power) = power_notify {
            let _ = UnregisterSuspendResumeNotification(power);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
    Some(())
}

struct Active {
    hwnd: usize,
    id: u32,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Active {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            if !worker.is_finished() {
                let hwnd = HWND(self.hwnd as _);
                if unsafe { PostMessageW(Some(hwnd), WM_APP_STOP, WPARAM(0), LPARAM(0)) }.is_err() {
                    let _ = unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) };
                }
            }
            // A callback may release the subscription from the window thread itself.
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

impl SystemEvents for WtsSystemEvents {
    fn subscribe(&self, callback: Callback) -> Subscription {
        let (ready, started) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        // Keep the callback available for a fail-closed notification if spawn fails.
        let callback = Arc::new(callback);
        let worker_callback = callback.clone();
        let Ok(thread) = thread::Builder::new()
            .name("sambler-windows-events".into())
            .spawn(move || {
                if run(&worker_callback, &worker_stop, ready).is_none() {
                    notify(&worker_callback, SystemEvent::SessionLocked);
                }
            })
        else {
            notify(&callback, SystemEvent::SessionLocked);
            return Box::new(());
        };
        match started.recv() {
            Ok(info) => Box::new(Active {
                hwnd: info.hwnd,
                id: info.thread_id,
                stop,
                thread: Some(thread),
            }),
            Err(_) => {
                let _ = thread.join();
                Box::new(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_top_level_window_dispatches_and_is_destroyed_on_drop() {
        unsafe extern "system" fn find_own(hwnd: HWND, out: LPARAM) -> windows::core::BOOL {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            let mut class = [0u16; 64];
            let len = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
            if pid == std::process::id()
                && String::from_utf16_lossy(&class[..len]) == "SamblerPlatformSystemEventsV1"
            {
                unsafe { *(out.0 as *mut HWND) = hwnd };
            }
            windows::core::BOOL(1)
        }
        let (tx, rx) = mpsc::channel();
        let subscription = WtsSystemEvents::new().subscribe(Box::new(move |e| {
            let _ = tx.send(e);
        }));
        // Tests may run behind the lock screen, or where Windows cannot tell.
        let locked = query_session_locked();
        if locked == Some(true) {
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)),
                Ok(SystemEvent::SessionLocked)
            );
        }
        let mut window = HWND::default();
        unsafe { EnumWindows(Some(find_own), LPARAM(&mut window as *mut HWND as isize)) }.unwrap();
        assert!(!window.0.is_null());
        assert!(!unsafe { IsWindowVisible(window) }.as_bool());
        assert_eq!(unsafe { GetAncestor(window, GA_ROOT) }, window);
        // Target only our test window; no actual suspend, lock or broadcast.
        for (msg, w, event) in [
            (
                WM_WTSSESSION_CHANGE,
                WTS_SESSION_LOCK,
                SystemEvent::SessionLocked,
            ),
            (
                WM_WTSSESSION_CHANGE,
                WTS_SESSION_UNLOCK,
                SystemEvent::SessionUnlocked,
            ),
            (WM_POWERBROADCAST, PBT_APMSUSPEND, SystemEvent::Suspending),
            (
                WM_POWERBROADCAST,
                PBT_APMRESUMEAUTOMATIC,
                SystemEvent::Resumed,
            ),
            (
                WM_POWERBROADCAST,
                PBT_APMRESUMESUSPEND,
                SystemEvent::Resumed,
            ),
            (WM_QUERYENDSESSION, 0, SystemEvent::Suspending),
            (WM_ENDSESSION, 1, SystemEvent::Suspending),
            (WM_QUERYENDSESSION, 0, SystemEvent::Suspending),
            (WM_ENDSESSION, 0, SystemEvent::Resumed),
        ] {
            unsafe { PostMessageW(Some(window), msg, WPARAM(w as usize), LPARAM(0)) }.unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(event));
        }
        // A connection reports the real state, never "unlocked" by default; a
        // timer tick reports it again.
        if let Some(locked) = locked {
            for (msg, w) in [
                (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT as usize),
                (WM_WTSSESSION_CHANGE, WTS_REMOTE_CONNECT as usize),
                (WM_TIMER, SESSION_TIMER),
            ] {
                unsafe { PostMessageW(Some(window), msg, WPARAM(w), LPARAM(0)) }.unwrap();
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(1)),
                    Ok(lock_event(locked))
                );
            }
        }
        drop(subscription);
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn maps_session_and_power_notifications() {
        for code in [
            WTS_SESSION_LOCK,
            WTS_CONSOLE_DISCONNECT,
            WTS_REMOTE_DISCONNECT,
        ] {
            assert_eq!(
                notification(WM_WTSSESSION_CHANGE, code),
                Some(SystemEvent::SessionLocked)
            );
        }
        assert_eq!(
            notification(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK),
            Some(SystemEvent::SessionUnlocked)
        );
        // Connecting is not unlocking.
        for code in [WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT] {
            assert!(is_session_connect(WM_WTSSESSION_CHANGE, code));
            assert_eq!(notification(WM_WTSSESSION_CHANGE, code), None);
        }
        assert!(!is_session_connect(
            WM_WTSSESSION_CHANGE,
            WTS_SESSION_UNLOCK
        ));
        assert!(!is_session_connect(WM_POWERBROADCAST, WTS_CONSOLE_CONNECT));
        assert_eq!(locked_from_flags(0), Some(true));
        assert_eq!(locked_from_flags(1), Some(false));
        assert_eq!(locked_from_flags(-1), None);
        assert_eq!(
            notification(WM_POWERBROADCAST, PBT_APMSUSPEND),
            Some(SystemEvent::Suspending)
        );
        for code in [PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND] {
            assert_eq!(
                notification(WM_POWERBROADCAST, code),
                Some(SystemEvent::Resumed)
            );
        }
        assert_eq!(
            notification(WM_QUERYENDSESSION, 0),
            Some(SystemEvent::Suspending)
        );
        assert_eq!(
            notification(WM_ENDSESSION, 1),
            Some(SystemEvent::Suspending)
        );
        // Cancelled shutdown: never leave Sambler suspended.
        assert_eq!(notification(WM_ENDSESSION, 0), Some(SystemEvent::Resumed));
        assert_eq!(notification(WM_WTSSESSION_CHANGE, WTS_SESSION_LOGON), None);
    }
}
