#[path = "app_identity.rs"]
mod app_identity;

use super::{
    insertion_method,
    office::{self, OfficeKind},
};
use crate::{
    ports::{
        AppKind, InsertOutcome, NotWrittenReason, TargetChange, TargetInfo, TargetProbe,
        TargetToken, TargetVerdict, UncertainReason, WatchGuard,
    },
    settings::InsertionMethod,
};
use std::{
    cell::Cell,
    collections::HashMap,
    ffi::OsString,
    hash::{Hash, Hasher},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LPARAM,
        SetLastError, WPARAM,
    },
    Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TokenIntegrityLevel,
    },
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayUnaccessData},
        StationsAndDesktops::{
            CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop,
            UOI_NAME,
        },
        Threading::{
            CreateEventW, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
            PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            SetEvent,
        },
        Variant::{VARIANT, VT_BOOL, VariantClear},
    },
    UI::{
        Accessibility::*,
        Controls::{EM_GETPASSWORDCHAR, EM_GETSEL},
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::*,
    },
};
use windows::core::{BOOL, Interface, PWSTR};
use zeroize::Zeroizing;

const REQUEST_BUDGET: Duration = Duration::from_millis(300);
const FAST_PROTECTION_BUDGET: Duration = Duration::from_millis(40);
const OFFICE_INSERT_BUDGET: Duration = Duration::from_millis(1000);
const CHROMIUM_CAPTURE_BUDGET: Duration = Duration::from_millis(1450);
const CHROMIUM_RECHECK_BUDGET: Duration = Duration::from_millis(500);
/// The text is ready and the page still says nothing about its field: a heavy
/// page takes seconds to describe itself, and waiting beats losing the field.
const LATE_QUALIFY_BUDGET: Duration = Duration::from_millis(3000);
/// Longer than any request the worker may be busy with.
const FAST_STUCK_AFTER: Duration = Duration::from_millis(3500);
const CHROMIUM_RETRY: Duration = Duration::from_millis(30);
const WATCH_FAST_PERIOD: Duration = Duration::from_millis(50);
/// Between takes nothing is sent anywhere: look less often.
const WATCH_IDLE_PERIOD: Duration = Duration::from_millis(200);
const WATCH_UIA_PERIOD: Duration = Duration::from_millis(100);
const WATCH_HEAVY_COM_PERIOD: Duration = Duration::from_millis(200);
const LATE_PREWARM_DELAY: Duration = Duration::from_millis(250);
const BELONGS_MAX_DEPTH: usize = 80;

/// Result of a fast (~40 ms) protection-only check before opening the microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastProtection {
    /// Confirmed default desktop and non-password focused field.
    Clear,
    /// Confirmed password field or non-default (secure) desktop.
    Protected,
    /// Could not prove non-password within the fast budget; fall back to full capture.
    Uncertain,
}

static PROCESS_ORIGIN: OnceLock<Instant> = OnceLock::new();

fn mono_ms() -> u64 {
    PROCESS_ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

pub struct UiaTargetProbe {
    worker: Arc<Mutex<Option<Arc<Worker>>>>,
    warmup: Option<ForegroundWarmup>,
}

impl Default for UiaTargetProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl UiaTargetProbe {
    pub fn new() -> Self {
        Self::with_warmup(ForegroundWarmup::start(None))
    }

    /// Isolate desktop qualification from all windows except the fixture.
    #[doc(hidden)]
    pub fn for_fixture(pid: u32, warmup: bool) -> Self {
        Self::with_warmup(warmup.then(|| ForegroundWarmup::start(Some(pid))).flatten())
    }

    fn with_warmup(warmup: Option<ForegroundWarmup>) -> Self {
        Self {
            worker: Arc::new(Mutex::new(None)),
            warmup,
        }
    }

    fn worker(&self) -> Option<Arc<Worker>> {
        get_or_spawn_worker(&self.worker)
    }

    fn warmup_thread_id(&self) -> Option<Arc<AtomicU32>> {
        self.warmup.as_ref().map(|w| w.0.clone())
    }

    /// Fast protection-only gate (budget ~40 ms): verifies default desktop,
    /// Win32 `ES_PASSWORD`/`EM_GETPASSWORDCHAR`, and a single cached
    /// `UIA_IsPasswordPropertyId` check so streaming audio can begin once
    /// confirmed clear while full target qualification runs in parallel.
    pub fn probe_protection_fast(&self) -> FastProtection {
        if !on_default_desktop() {
            return FastProtection::Protected;
        }
        let Some(window) = Window::foreground() else {
            return FastProtection::Uncertain;
        };
        if window.pid == std::process::id() {
            return FastProtection::Clear;
        }
        let focused_hwnd = focus_hwnd(window);
        if let Some(hwnd) = focused_hwnd {
            let class = class_name(hwnd);
            let plain_edit = class.eq_ignore_ascii_case("Edit");
            let rich_edit = class.to_ascii_lowercase().starts_with("richedit");
            if (plain_edit || rich_edit)
                && let Ok(style) = window_style(hwnd)
            {
                if style & ES_PASSWORD as u32 != 0 {
                    return FastProtection::Protected;
                }
                if let Ok(mask) =
                    edit_message_timeout(hwnd, EM_GETPASSWORDCHAR, WPARAM(0), LPARAM(0), 25)
                {
                    if mask != 0 {
                        return FastProtection::Protected;
                    }
                    if plain_edit {
                        return if on_default_desktop() {
                            FastProtection::Clear
                        } else {
                            FastProtection::Protected
                        };
                    }
                }
            }
        }
        let is_chromium = window.chromium_widget();
        let focus_child_pid = focused_hwnd.and_then(Window::new).map(|w| w.pid);
        let Some(worker) = self.worker() else {
            return FastProtection::Uncertain;
        };
        let deadline = Instant::now() + FAST_PROTECTION_BUDGET;
        let result = worker
            .request_fast(deadline, move |state| {
                let Ok(focus) = (unsafe {
                    state
                        .automation
                        .GetFocusedElementBuildCache(&state.password_cache)
                }) else {
                    return FastProtection::Uncertain;
                };
                match unsafe { focus.GetCachedPropertyValueEx(UIA_IsPasswordPropertyId, true) }
                    .ok()
                    .and_then(exact_bool)
                {
                    Some(true) => FastProtection::Protected,
                    Some(false) => {
                        if !is_chromium {
                            return FastProtection::Clear;
                        }
                        if fast_chromium_element_clear(&focus, window, focus_child_pid) {
                            FastProtection::Clear
                        } else {
                            FastProtection::Uncertain
                        }
                    }
                    None => FastProtection::Uncertain,
                }
            })
            .unwrap_or(FastProtection::Uncertain);
        if result == FastProtection::Clear && !on_default_desktop() {
            return FastProtection::Protected;
        }
        result
    }

    /// Watch for secure desktop or password-field focus even when no eligible
    /// external target token was captured (e.g. `Uncertain` or `Sambler` takes).
    /// Calls `on_protected` at most once when protection is detected.
    pub fn watch_protection_only(&self, on_protected: Box<dyn FnOnce() + Send>) -> WatchGuard {
        self.watch_protection(WATCH_FAST_PERIOD, on_protected)
    }

    fn watch_protection(
        &self,
        period: Duration,
        on_protected: Box<dyn FnOnce() + Send>,
    ) -> WatchGuard {
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stop = stopped.clone();
        let worker_slot = self.worker.clone();
        let callback = Arc::new(Mutex::new(Some(on_protected)));
        let worker_callback = callback.clone();
        let handle = thread::Builder::new()
            .name("sambler-protect-watch".into())
            .spawn(move || {
                let mut tick = 0u32;
                while !worker_stop.load(Ordering::Acquire) {
                    thread::park_timeout(period);
                    if worker_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let fast_protected = fast_win32_protected();
                    let uia_protected = !fast_protected
                        && tick.is_multiple_of(3)
                        && get_or_spawn_worker(&worker_slot)
                            .is_some_and(|w| protected_focus_uia(&w));
                    tick = tick.wrapping_add(1);
                    if fast_protected || uia_protected {
                        let cb = worker_callback.lock().ok().and_then(|mut slot| slot.take());
                        if !worker_stop.load(Ordering::Acquire)
                            && let Some(cb) = cb
                        {
                            cb();
                        }
                        break;
                    }
                }
            });
        match handle {
            Ok(thread) => Box::new(Watch {
                stopped,
                wake_event: None,
                thread: thread.thread().clone(),
            }),
            Err(_) => Box::new(()),
        }
    }
}

fn get_or_spawn_worker(slot: &Mutex<Option<Arc<Worker>>>) -> Option<Arc<Worker>> {
    // No Windows calls or waits while holding this lock.
    let mut guard = slot.lock().ok()?;
    if let Some(worker) = guard.as_ref().filter(|worker| !worker.expired()) {
        return Some(worker.clone());
    }
    let worker = Worker::spawn()?;
    *guard = Some(worker.clone());
    Some(worker)
}

type Job = Box<dyn FnOnce(&mut State) + Send>;

struct Worker {
    jobs: mpsc::SyncSender<Job>,
    expired: Arc<AtomicBool>,
    /// When the fast request still in the queue was made, 0 without one.
    fast_since_ms: Arc<AtomicU64>,
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn automation_client() -> Option<IUIAutomation> {
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }.ok()?;
    if let Ok(settings) = automation.cast::<IUIAutomation2>() {
        unsafe {
            let _ = settings.SetConnectionTimeout(250);
            let _ = settings.SetTransactionTimeout(250);
        }
    }
    Some(automation)
}

fn build_cache_request(
    automation: &IUIAutomation,
    properties: &[UIA_PROPERTY_ID],
) -> Option<IUIAutomationCacheRequest> {
    let request = unsafe { automation.CreateCacheRequest() }.ok()?;
    for &prop in properties {
        unsafe { request.AddProperty(prop) }.ok()?;
    }
    Some(request)
}

// Keep provider traffic for speculative work off the capture/recheck queue.
// This MTA pumps foreground and Chromium tab-switch events; it never captures
// a token or reads document text.
struct ForegroundWarmup(Arc<AtomicU32>);
const STOP_WARMUP: u32 = u32::MAX;
const WM_WARM_FOREGROUND: u32 = WM_APP + 1;
const WM_WARM_FORCE: u32 = WM_APP + 2;
const WM_WARM_TAB_CHANGE: u32 = WM_APP + 3;
const TAB_WARM_THROTTLE: Duration = Duration::from_millis(300);

impl ForegroundWarmup {
    fn start(only_pid: Option<u32>) -> Option<Self> {
        let id = Arc::new(AtomicU32::new(0));
        let state = id.clone();
        thread::Builder::new()
            .name("sambler-uia-foreground".into())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return;
                }
                let _apartment = Apartment;
                let Some(automation) = automation_client() else {
                    return;
                };
                let mut msg = MSG::default();
                let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
                let thread_id = unsafe { GetCurrentThreadId() };
                if state
                    .compare_exchange(0, thread_id, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                unsafe extern "system" fn foreground_event(
                    _: HWINEVENTHOOK,
                    _: u32,
                    hwnd: HWND,
                    _: i32,
                    _: i32,
                    _: u32,
                    _: u32,
                ) {
                    // Never enter COM from the WinEvent callback; COM can pump messages.
                    let _ = unsafe {
                        PostThreadMessageW(
                            GetCurrentThreadId(),
                            WM_WARM_FOREGROUND,
                            WPARAM(hwnd.0 as usize),
                            LPARAM(0),
                        )
                    };
                }
                unsafe extern "system" fn namechange_event(
                    _: HWINEVENTHOOK,
                    _: u32,
                    hwnd: HWND,
                    id_object: i32,
                    _: i32,
                    _: u32,
                    _: u32,
                ) {
                    // Top-level window title changes in Chromium signal a browser tab switch.
                    if id_object == OBJID_WINDOW.0
                        && !hwnd.0.is_null()
                        && hwnd == unsafe { GetForegroundWindow() }
                    {
                        let _ = unsafe {
                            PostThreadMessageW(
                                GetCurrentThreadId(),
                                WM_WARM_TAB_CHANGE,
                                WPARAM(hwnd.0 as usize),
                                LPARAM(0),
                            )
                        };
                    }
                }
                let fg_hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(foreground_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                let name_hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_NAMECHANGE,
                        EVENT_OBJECT_NAMECHANGE,
                        None,
                        Some(namechange_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                if !fg_hook.0.is_null() {
                    let mut last: Option<Window> = None;
                    let mut last_tab_warm: Option<(Window, Instant)> = None;
                    let mut warm = |hwnd: HWND, force: bool, tab_switch: bool| {
                        let window = Window::new(hwnd);
                        if !force && !tab_switch && window == last {
                            return;
                        }
                        if tab_switch
                            && let (Some(win), Some((prev_win, prev_at))) = (window, last_tab_warm)
                            && win == prev_win
                            && prev_at.elapsed() < TAB_WARM_THROTTLE
                        {
                            return;
                        }
                        last = window;
                        if let Some(window) = window
                            && window.pid != std::process::id()
                            && only_pid.is_none_or(|pid| window.pid == pid)
                            && window.chromium_widget()
                            && Window::foreground() == Some(window)
                            && on_default_desktop()
                        {
                            if tab_switch {
                                last_tab_warm = Some((window, Instant::now()));
                            }
                            wake_chromium_pages(window.handle());
                            let _ = unsafe { automation.GetFocusedElement() };
                        }
                    };
                    warm(unsafe { GetForegroundWindow() }, false, false);
                    while state.load(Ordering::Acquire) != STOP_WARMUP
                        && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0
                    {
                        if state.load(Ordering::Acquire) == STOP_WARMUP {
                            break;
                        }
                        match msg.message {
                            WM_WARM_FOREGROUND => warm(HWND(msg.wParam.0 as _), false, false),
                            WM_WARM_FORCE => warm(HWND(msg.wParam.0 as _), true, false),
                            WM_WARM_TAB_CHANGE => warm(HWND(msg.wParam.0 as _), false, true),
                            _ => unsafe {
                                DispatchMessageW(&msg);
                            },
                        }
                    }
                    let _ = unsafe { UnhookWinEvent(fg_hook) };
                }
                if !name_hook.0.is_null() {
                    let _ = unsafe { UnhookWinEvent(name_hook) };
                }
                let _ = state.compare_exchange(thread_id, 0, Ordering::AcqRel, Ordering::Acquire);
            })
            .ok()?;
        Some(Self(id))
    }
}

fn post_late_prewarm(warmup_tid: &Option<Arc<AtomicU32>>, hwnd: HWND) {
    if let Some(id_arc) = warmup_tid {
        let tid = id_arc.load(Ordering::Acquire);
        if tid != 0 && tid != STOP_WARMUP {
            let _ = unsafe {
                PostThreadMessageW(tid, WM_WARM_FORCE, WPARAM(hwnd.0 as usize), LPARAM(0))
            };
        }
    }
}

impl Drop for ForegroundWarmup {
    fn drop(&mut self) {
        let id = self.0.swap(STOP_WARMUP, Ordering::AcqRel);
        if id != 0 && id != STOP_WARMUP {
            let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    }
}

fn init_state() -> Option<State> {
    // UIAutomationCore.dll maintains an internal process-wide singleton that can
    // transiently reject CoCreateInstance(&CUIAutomation8) when another MTA thread
    // is simultaneously dropping its last IUIAutomation instance. A short bounded
    // retry heals that race cleanly.
    for attempt in 0..5 {
        if let Some(state) = try_init_state() {
            return Some(state);
        }
        if attempt < 4 {
            thread::sleep(Duration::from_millis(15));
        }
    }
    None
}

fn try_init_state() -> Option<State> {
    let automation = automation_client()?;
    let inspect_cache = build_cache_request(
        &automation,
        &[
            UIA_IsPasswordPropertyId,
            UIA_ProcessIdPropertyId,
            UIA_NativeWindowHandlePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
            UIA_ControlTypePropertyId,
            UIA_AriaPropertiesPropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
        ],
    )?;
    // Best-effort pattern properties: never fail worker startup if a
    // Windows build rejects caching pattern-specific properties.
    unsafe {
        let _ = inspect_cache.AddProperty(UIA_IsValuePatternAvailablePropertyId);
        let _ = inspect_cache.AddProperty(UIA_ValueIsReadOnlyPropertyId);
    }
    let walk_cache = build_cache_request(
        &automation,
        &[
            UIA_NativeWindowHandlePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
        ],
    )?;
    let focus_cache = build_cache_request(
        &automation,
        &[UIA_IsPasswordPropertyId, UIA_IsEnabledPropertyId],
    )?;
    let password_cache = build_cache_request(
        &automation,
        &[
            UIA_IsPasswordPropertyId,
            UIA_ControlTypePropertyId,
            UIA_ProcessIdPropertyId,
            UIA_NativeWindowHandlePropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsEnabledPropertyId,
        ],
    )?;
    unsafe {
        let _ = password_cache.AddProperty(UIA_IsValuePatternAvailablePropertyId);
        let _ = password_cache.AddProperty(UIA_ValueIsReadOnlyPropertyId);
    }
    Some(State {
        automation,
        inspect_cache,
        walk_cache,
        focus_cache,
        password_cache,
        records: HashMap::new(),
    })
}

impl Worker {
    fn spawn() -> Option<Arc<Self>> {
        let (jobs, requests) = mpsc::sync_channel::<Job>(4);
        let expired = Arc::new(AtomicBool::new(false));
        let worker_expired = expired.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        thread::Builder::new()
            .name("sambler-uia-mta".into())
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    let _ = ready_tx.send(false);
                    return;
                }
                let _apartment = Apartment;
                let Some(mut state) = init_state() else {
                    let _ = ready_tx.send(false);
                    return;
                };
                let _ = ready_tx.send(true);
                while !worker_expired.load(Ordering::Acquire) {
                    let Ok(job) = requests.recv() else {
                        break;
                    };
                    if worker_expired.load(Ordering::Acquire) {
                        break;
                    }
                    job(&mut state);
                    state
                        .records
                        .retain(|_, (lifetime, _)| lifetime.strong_count() != 0);
                }
            })
            .ok()?;
        if !matches!(ready_rx.recv_timeout(Duration::from_secs(2)), Ok(true)) {
            expired.store(true, Ordering::Release);
            return None;
        }
        Some(Arc::new(Self {
            jobs,
            expired,
            fast_since_ms: Arc::default(),
        }))
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::Acquire)
    }

    fn request<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut State) -> T + Send + 'static,
    ) -> Option<T> {
        self.request_until(Instant::now() + REQUEST_BUDGET, work)
    }

    /// Bounded fast request that does NOT retire the worker generation on a
    /// tight deadline timeout. One at a time: polls made during a long
    /// qualification would fill the queue and retire a worker that is fine. It
    /// is only retired when one stayed unanswered longer than any qualification.
    fn request_fast<T: Send + 'static>(
        &self,
        deadline: Instant,
        work: impl FnOnce(&mut State) -> T + Send + 'static,
    ) -> Option<T> {
        if self.expired() || Instant::now() >= deadline {
            return None;
        }
        let now = mono_ms().max(1);
        if let Err(since) =
            self.fast_since_ms
                .compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire)
        {
            if now.saturating_sub(since) > FAST_STUCK_AFTER.as_millis() as u64 {
                self.expired.store(true, Ordering::Release);
            }
            return None;
        }
        let (reply, answer) = mpsc::sync_channel(1);
        let expired = self.expired.clone();
        let pending = self.fast_since_ms.clone();
        let job = Box::new(move |state: &mut State| {
            let result = (Instant::now() < deadline && !expired.load(Ordering::Acquire))
                .then(|| work(state));
            pending.store(0, Ordering::Release);
            if let Some(result) = result {
                let _ = reply.send(result);
            }
        });
        if self.jobs.try_send(job).is_ok() {
            if let Ok(answer) =
                answer.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                && !self.expired()
            {
                return Some(answer);
            }
            return None;
        }
        self.expired.store(true, Ordering::Release);
        None
    }

    fn request_until<T: Send + 'static>(
        &self,
        deadline: Instant,
        work: impl FnOnce(&mut State) -> T + Send + 'static,
    ) -> Option<T> {
        if self.expired() || Instant::now() >= deadline {
            return None;
        }
        let (reply, answer) = mpsc::sync_channel(1);
        let expired = self.expired.clone();
        let job = Box::new(move |state: &mut State| {
            if Instant::now() < deadline && !expired.load(Ordering::Acquire) {
                let _ = reply.send(work(state));
            }
        });
        if self.jobs.try_send(job).is_ok()
            && let Ok(answer) =
                answer.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            && !self.expired()
        {
            return Some(answer);
        }
        // A stuck COM call cannot be killed safely. Retire this generation and
        // all its tokens immediately. Its apartment exits if the provider returns.
        self.expired.store(true, Ordering::Release);
        None
    }
}

/// Class of the window Chromium creates for a page, inside the browser window.
const CHROMIUM_PAGE_CLASS: &str = "Chrome_RenderWidgetHostHWND";
/// Pages shown at once in one window: the tab, a side panel, the developer tools.
const MAX_PAGES: usize = 4;

/// Makes Chromium (Brave, Chrome, Edge, Electron) describe its pages.
///
/// It only does so once someone reads a property of the page itself. Asking for
/// the focused element is not enough: it stops at the browser window, and the
/// field stayed invisible for seconds, or for good. The default action is the
/// property to read: a page has none, so no title nor text ever comes back.
/// Blocks on the browser: never call it on the capture thread.
fn wake_chromium_pages(root: HWND) {
    for page in shown_pages(root) {
        let mut object = std::ptr::null_mut();
        if unsafe {
            AccessibleObjectFromWindow(page, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut object)
        }
        .is_ok()
            && !object.is_null()
        {
            let page = unsafe { IAccessible::from_raw(object) };
            let _ = unsafe { page.get_accDefaultAction(&VARIANT::from(CHILDID_SELF as i32)) };
        }
    }
}

fn shown_pages(root: HWND) -> Vec<HWND> {
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        let pages = unsafe { &mut *(param.0 as *mut Vec<HWND>) };
        if class_name(hwnd).eq_ignore_ascii_case(CHROMIUM_PAGE_CLASS)
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            pages.push(hwnd);
        }
        BOOL::from(pages.len() < MAX_PAGES)
    }
    let mut pages: Vec<HWND> = Vec::new();
    let _ = unsafe {
        EnumChildWindows(
            Some(root),
            Some(visit),
            LPARAM((&mut pages as *mut Vec<HWND>) as isize),
        )
    };
    pages
}

/// The pages a Chromium window showed when the take started. Every tab has a
/// window of its own, hidden with the tab and destroyed when it closes: this
/// tells two tabs apart, even with the same site and the same field in both.
#[derive(Clone, Copy, Default)]
struct Pages([usize; MAX_PAGES]);

impl Pages {
    fn shown_in(root: HWND) -> Self {
        let mut pages = Self::default();
        for (slot, page) in pages.0.iter_mut().zip(shown_pages(root)) {
            *slot = page.0 as usize;
        }
        pages
    }

    /// Whether they all still are. A window that was covered shows its page
    /// again a moment after it comes back: hence the short wait.
    fn still_shown_in(self, root: HWND) -> bool {
        const LOOKS: usize = 10;
        const LOOK_AGAIN: Duration = Duration::from_millis(30);
        for look in 0..LOOKS {
            if look > 0 {
                thread::sleep(LOOK_AGAIN);
            }
            if self.0.iter().filter(|&&page| page != 0).all(|&page| {
                let page = HWND(page as _);
                unsafe { IsWindowVisible(page) }.as_bool()
                    && unsafe { GetAncestor(page, GA_ROOT) } == root
            }) {
                return true;
            }
        }
        false
    }
}

fn is_chromium_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("Chrome_WidgetWin_1")
        || class.eq_ignore_ascii_case("Chrome_WidgetWin_0")
        || class.eq_ignore_ascii_case(CHROMIUM_PAGE_CLASS)
}

fn has_chromium_child(root: HWND) -> bool {
    struct Search {
        found: bool,
        remaining: u32,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        let search = unsafe { &mut *(param.0 as *mut Search) };
        if search.remaining == 0 {
            return BOOL(0);
        }
        search.remaining -= 1;
        if is_chromium_class(&class_name(hwnd)) {
            search.found = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search {
        found: false,
        remaining: 64,
    };
    let _ = unsafe {
        EnumChildWindows(
            Some(root),
            Some(visit),
            LPARAM((&mut search as *mut Search) as isize),
        )
    };
    search.found
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    hwnd: usize,
    thread: u32,
    pid: u32,
}
impl Window {
    fn new(hwnd: HWND) -> Option<Self> {
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (thread != 0 && pid != 0).then_some(Self {
            hwnd: hwnd.0 as usize,
            thread,
            pid,
        })
    }
    fn foreground() -> Option<Self> {
        Self::new(unsafe { GetForegroundWindow() })
    }
    fn handle(self) -> HWND {
        HWND(self.hwnd as _)
    }

    fn chromium_widget(self) -> bool {
        if is_chromium_class(&class_name(self.handle())) {
            return true;
        }
        if focus_hwnd(self).is_some_and(|hwnd| is_chromium_class(&class_name(hwnd))) {
            return true;
        }
        has_chromium_child(self.handle())
    }
}

/// Cheap HWND snapshot captured at the shortcut edge, before any queue or COM wait.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct TriggerFocus {
    window: Option<Window>,
    focused: Option<usize>,
}

impl TriggerFocus {
    pub(crate) fn capture() -> Self {
        let window = Window::foreground();
        Self {
            window,
            focused: window.and_then(focus_hwnd).map(|hwnd| hwnd.0 as usize),
        }
    }

    pub(crate) fn still_focused(self) -> bool {
        self.window.is_some() && self == Self::capture()
    }

    pub(crate) fn identifies(self, token: &TargetToken) -> bool {
        identity(token).is_some_and(|id| {
            self.window == Some(id.window) && (id.late.is_some() || self.focused == id.native_focus)
        })
    }

    /// The window alone, to find its field again at the end of the take when it
    /// could not be qualified now.
    pub(crate) fn home(self) -> Option<TargetToken> {
        self.window
            .filter(|window| window.pid != std::process::id())
            .map(|window| TargetToken(Arc::new(window)))
    }

    /// Cheap, UIA-free executable stem for the foreground window captured at
    /// the shortcut edge (used to resolve per-app Rambler instructions before
    /// full UIA qualification completes).
    pub(crate) fn app_id(self) -> Option<String> {
        let window = self.window?;
        if window.pid == std::process::id() {
            return None;
        }
        let process = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, window.pid) }.ok()?,
        );
        let image = process_image(process.0)?;
        Some(image.file_stem()?.to_string_lossy().to_lowercase())
    }
}

#[derive(Clone, Copy)]
struct LateWindow {
    root: Window,
    pages: Pages,
    integrity: u32,
    app: AppKind,
}

#[derive(Clone, Copy)]
struct LateField {
    native_focus: Option<usize>,
    multiline: Option<bool>,
}

impl LateWindow {
    fn capture(root: Window) -> Option<(Self, Option<PathBuf>)> {
        if root.pid == std::process::id() || !on_default_desktop() {
            return None;
        }
        // Late Paste intentionally remembers only the foreground root: Chromium
        // can give its root HWND focus for both the page and the omnibox. A field
        // change inside this root cannot disarm an as-yet unidentified field, but
        // another tab does. End-of-take UIA must fully qualify and freeze the
        // actual editor first.
        let process = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, root.pid) }.ok()?,
        );
        let image = process_image(process.0);
        let app = app_kind(image.as_deref());
        // Do not relax targeting for terminals embedded in Chromium shells.
        if app == AppKind::VsCode {
            return None;
        }
        let integrity = integrity(process.0).filter(|&level| {
            integrity(unsafe { GetCurrentProcess() }).is_some_and(|ours| level <= ours)
        })?;
        let late = Self {
            root,
            pages: Pages::shown_in(root.handle()),
            integrity,
            app,
        };
        late.check().ok()?;
        Some((late, image))
    }

    fn check(self) -> Result<(), TargetChange> {
        if !on_default_desktop() {
            return Err(TargetChange::Protected);
        }
        if Window::new(self.root.handle()) != Some(self.root) {
            return Err(TargetChange::WindowGone);
        }
        if Window::foreground() != Some(self.root) || !self.pages.still_shown_in(self.root.handle())
        {
            return Err(TargetChange::FocusMoved);
        }
        Ok(())
    }
}

/// What tells one field of a window from another when the application rebuilt
/// its elements. Only digests are kept: the words themselves are never stored.
#[derive(Clone, PartialEq, Eq)]
struct FieldLabel {
    control: i32,
    named: Option<u64>,
}

impl FieldLabel {
    /// `element` was accepted as an editable field.
    fn read(element: &IUIAutomationElement) -> Self {
        let text = |value: windows::core::Result<windows::core::BSTR>| {
            Zeroizing::new(value.map(|value| value.to_string()).unwrap_or_default())
        };
        let control = unsafe { element.CachedControlType() }.unwrap_or_default();
        let id = text(unsafe { element.CachedAutomationId() });
        // The name of a document would be its title.
        let name = if control == UIA_EditControlTypeId {
            text(unsafe { element.CurrentName() })
        } else {
            Zeroizing::default()
        };
        let mut digest = std::hash::DefaultHasher::new();
        (id.as_str(), name.as_str()).hash(&mut digest);
        Self {
            control: control.0,
            named: (!id.is_empty() || !name.is_empty()).then(|| digest.finish()),
        }
    }

    /// Nothing in it recognises a field: only the element itself can.
    fn is_blank(&self) -> bool {
        self.named.is_none()
    }
}

/// The window a token belongs to: a qualified field, or [`TriggerFocus::home`].
fn window_of(token: &TargetToken) -> Option<Window> {
    identity(token)
        .map(|id| id.window)
        .or_else(|| token.0.downcast_ref::<Window>().copied())
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Identity {
    worker: Arc<Worker>,
    id: u64,
    window: Window,
    pages: Pages,
    chromium: bool,
    native_focus: Option<usize>,
    label: Option<FieldLabel>,
    /// Identifier Windows gives to the element, still known when the worker
    /// that holds the element had to be given up.
    runtime_id: Option<Vec<i32>>,
    native_edit: Mutex<Option<NativeEdit>>,
    office: bool,
    info: TargetInfo,
    late: Option<LateWindow>,
    qualified_late: OnceLock<LateField>,
    last_validated_ms: AtomicU64,
    attempted: AtomicBool,
    write_permission: OnceLock<Arc<AtomicBool>>,
    protection: OnceLock<Protection>,
    changed: OnceLock<TargetChange>,
    lifetime: Arc<()>,
}

impl Identity {
    fn new(
        worker: Arc<Worker>,
        window: Window,
        chromium: bool,
        native_focus: Option<usize>,
        info: TargetInfo,
    ) -> Self {
        Self {
            worker,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            window,
            pages: if chromium {
                Pages::shown_in(window.handle())
            } else {
                Pages::default()
            },
            chromium,
            native_focus,
            label: None,
            runtime_id: None,
            info,
            native_edit: Mutex::new(None),
            office: false,
            late: None,
            qualified_late: OnceLock::new(),
            last_validated_ms: AtomicU64::new(mono_ms()),
            attempted: AtomicBool::new(false),
            write_permission: OnceLock::new(),
            protection: OnceLock::new(),
            changed: OnceLock::new(),
            lifetime: Arc::new(()),
        }
    }

    fn mark_validated(&self) {
        self.last_validated_ms.store(mono_ms(), Ordering::Release);
    }

    fn latch_protection(&self) {
        let _ = self.changed.set(TargetChange::Protected);
        if let Some(protection) = self.protection.get() {
            protection.live.store(false, Ordering::Release);
            protection.detected.store(true, Ordering::Release);
        }
    }

    fn verdict(self, image: Option<&Path>) -> TargetVerdict {
        let mut info = self.info.clone();
        info.app_identity = image.and_then(app_identity::identify);
        TargetVerdict::Eligible {
            token: TargetToken(Arc::new(self)),
            info,
        }
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        // Release COM references on their owning apartment, without waiting.
        let id = self.id;
        let _ = self.worker.jobs.try_send(Box::new(move |state| {
            state.records.remove(&id);
        }));
    }
}

struct State {
    automation: IUIAutomation,
    inspect_cache: IUIAutomationCacheRequest,
    walk_cache: IUIAutomationCacheRequest,
    focus_cache: IUIAutomationCacheRequest,
    password_cache: IUIAutomationCacheRequest,
    records: HashMap<u64, (Weak<()>, Snapshot)>,
}

struct Snapshot {
    window: Window,
    chromium: bool,
    native_focus: Option<usize>,
    native_edit: Option<NativeEdit>,
    element: IUIAutomationElement,
    caret: Caret,
    info: TargetInfo,
    image: Option<PathBuf>,
}

enum Caret {
    Text(IUIAutomationTextRange),
    Edit { hwnd: HWND, selection: [u32; 2] },
    Office(office::BodyCaret),
}

#[derive(Clone, Copy)]
enum Reject {
    Protected,
    OwnProcess,
    Uncertain(UncertainReason),
}
impl From<UncertainReason> for Reject {
    fn from(reason: UncertainReason) -> Self {
        Self::Uncertain(reason)
    }
}
impl From<Reject> for TargetVerdict {
    fn from(value: Reject) -> Self {
        match value {
            Reject::Protected => Self::Protected,
            Reject::OwnProcess => Self::Sambler,
            Reject::Uncertain(reason) => Self::Uncertain { reason },
        }
    }
}

use UncertainReason::{
    Elevated, NoFocusedField, ReadOnly, RemoteDesktop, Selection, Terminal, Unresponsive,
    Unsupported,
};

impl State {
    fn capture(
        &mut self,
        worker: Arc<Worker>,
        expected: Option<Window>,
        try_late: bool,
        deadline: Instant,
    ) -> Result<(Identity, Option<PathBuf>), Reject> {
        let mut snapshot = loop {
            if expected.is_some() && Window::foreground() != expected {
                return Err(NoFocusedField.into());
            }
            match inspect(self, false) {
                Ok(snapshot) if expected.is_none_or(|window| window == snapshot.window) => {
                    break snapshot;
                }
                Ok(_) => return Err(NoFocusedField.into()),
                Err(Reject::Uncertain(NoFocusedField | Unresponsive)) if try_late => {
                    return Err(NoFocusedField.into());
                }
                Err(Reject::Uncertain(NoFocusedField | Unresponsive | Unsupported))
                    if expected.is_some() && Instant::now() + CHROMIUM_RETRY < deadline =>
                {
                    // Chromium may not have attached its accessibility tree
                    // yet. Requery only in the original foreground window.
                    thread::sleep(CHROMIUM_RETRY);
                }
                Err(reject) => return Err(reject),
            }
        };
        let image = snapshot.image.take();
        let mut identity = Identity::new(
            worker,
            snapshot.window,
            snapshot.chromium,
            snapshot.native_focus,
            snapshot.info.clone(),
        );
        identity.native_edit = Mutex::new(snapshot.native_edit);
        identity.label = Some(FieldLabel::read(&snapshot.element));
        identity.runtime_id = runtime_id(&snapshot.element);
        identity.office = matches!(snapshot.caret, Caret::Office(_));
        self.records
            .insert(identity.id, (Arc::downgrade(&identity.lifetime), snapshot));
        Ok((identity, image))
    }

    fn qualify_late(
        &mut self,
        id: &Identity,
        late: LateWindow,
        deadline: Instant,
    ) -> Result<LateField, TargetChange> {
        late.check()?;
        let process = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, late.root.pid) }
                .map_err(|_| TargetChange::WindowGone)?,
        );
        if integrity(process.0) != Some(late.integrity) {
            return Err(TargetChange::Unknown);
        }
        if let Some((_, known)) = self.records.get(&id.id) {
            recheck_chromium(&self.automation, &self.focus_cache, known)?;
            return Ok(LateField {
                native_focus: known.native_focus,
                multiline: known.info.multiline,
            });
        }
        loop {
            late.check()?;
            match inspect(self, true) {
                Ok(snapshot) => {
                    if snapshot.window != late.root
                        || !matches!(snapshot.caret, Caret::Text(_))
                        || snapshot.native_edit.is_some()
                    {
                        return Err(TargetChange::FocusMoved);
                    }
                    late.check()?;
                    if Instant::now() >= deadline {
                        return Err(TargetChange::Unknown);
                    }
                    let field = LateField {
                        native_focus: snapshot.native_focus,
                        multiline: snapshot.info.multiline,
                    };
                    self.records
                        .insert(id.id, (Arc::downgrade(&id.lifetime), snapshot));
                    return Ok(field);
                }
                Err(Reject::Protected) => return Err(TargetChange::Protected),
                Err(Reject::Uncertain(NoFocusedField | Unresponsive | Unsupported))
                    if Instant::now() + CHROMIUM_RETRY < deadline =>
                {
                    thread::sleep(CHROMIUM_RETRY)
                }
                Err(Reject::Uncertain(Selection)) => return Err(TargetChange::SelectionChanged),
                Err(_) => return Err(TargetChange::Unknown),
            }
        }
    }

    fn revalidate(&self, id: u64) -> Result<(), TargetChange> {
        use TargetChange::*;
        let is_fast_chromium = self.records.get(&id).is_some_and(|(_, old)| {
            old.chromium
                && Window::foreground() == Some(old.window)
                && matches!(old.caret, Caret::Text(_))
        });
        if is_fast_chromium {
            let old = &self.records.get(&id).ok_or(Unknown)?.1;
            return recheck_chromium(&self.automation, &self.focus_cache, old);
        }
        let now = inspect(self, false);
        // Protection takes precedence even when the password field is in a different window.
        if matches!(now, Err(Reject::Protected)) {
            return Err(Protected);
        }
        let old = &self.records.get(&id).ok_or(Unknown)?.1;
        if Window::new(old.window.handle()) != Some(old.window) {
            return Err(WindowGone);
        }
        if Window::foreground() != Some(old.window) {
            return Err(FocusMoved);
        }
        let now = now.map_err(|reject| match reject {
            Reject::Uncertain(Selection) => SelectionChanged,
            Reject::OwnProcess | Reject::Uncertain(NoFocusedField) => FocusMoved,
            _ => Unknown,
        })?;
        if now.window != old.window
            || now.native_focus != old.native_focus
            || !unsafe { self.automation.CompareElements(&old.element, &now.element) }
                .map_err(|_| Unknown)?
                .as_bool()
        {
            return Err(FocusMoved);
        }
        if old.native_edit.map(NativeEdit::shape) != now.native_edit.map(NativeEdit::shape)
            || old.info.multiline != now.info.multiline
        {
            return Err(Unknown);
        }
        match (&old.caret, &now.caret) {
            (Caret::Office(a), Caret::Office(b)) if !a.same_document(b) => return Err(FocusMoved),
            (Caret::Office(a), Caret::Office(b)) if !a.same(b) => return Err(SelectionChanged),
            (Caret::Office(_), Caret::Office(_)) => {}
            (Caret::Text(a), Caret::Text(b)) => compare_carets(a, b)?,
            (
                Caret::Edit {
                    hwnd: a,
                    selection: i,
                },
                Caret::Edit {
                    hwnd: b,
                    selection: j,
                },
            ) if a == b => {
                if i != j {
                    return Err(SelectionChanged);
                }
            }
            _ => return Err(Unknown),
        }
        Ok(())
    }
}

fn identity(token: &TargetToken) -> Option<&Identity> {
    token.0.downcast_ref()
}

pub(super) fn revalidate_token(token: &TargetToken) -> Result<(), TargetChange> {
    revalidate(token, false)
}

/// Returns `true` if `token` has not been validated within `max_age`, has an
/// unqualified late field, or fails a fast Win32 focus/permission check.
pub(super) fn needs_revalidation(token: &TargetToken, max_age: Duration) -> bool {
    let Some(id) = identity(token) else {
        return true;
    };
    if id.changed.get().is_some() || !write_permitted(token) || write_focus(token).is_none() {
        return true;
    }
    if id.late.is_some() && id.qualified_late.get().is_none() {
        return true;
    }
    let last = id.last_validated_ms.load(Ordering::Acquire);
    mono_ms().saturating_sub(last) >= max_age.as_millis() as u64
}

pub(crate) fn revalidate_after_install(
    probe: &dyn TargetProbe,
    token: &TargetToken,
) -> Result<(), TargetChange> {
    if is_late(token) {
        revalidate(token, true)
    } else {
        probe.revalidate(token)
    }
}

#[doc(hidden)]
pub fn is_late(token: &TargetToken) -> bool {
    identity(token).is_some_and(|target| target.late.is_some())
}

fn consumed(token: &TargetToken) -> bool {
    identity(token).is_some_and(|id| id.attempted.load(Ordering::Acquire))
}

fn revalidate(token: &TargetToken, watching: bool) -> Result<(), TargetChange> {
    let target = identity(token).ok_or(TargetChange::Unknown)?;
    if watching && consumed(token) {
        return Ok(());
    }
    if let Some(&change) = target.changed.get() {
        return Err(change);
    }
    if let Some(late) = target.late {
        let result = if watching {
            late.check()
        } else if insertion_method() != InsertionMethod::Paste {
            Err(TargetChange::Unknown)
        } else {
            let budget = if target.qualified_late.get().is_some() {
                CHROMIUM_RECHECK_BUDGET
            } else {
                LATE_QUALIFY_BUDGET
            };
            let deadline = Instant::now() + budget;
            let token = token.clone();
            target
                .worker
                .request_until(deadline, move |state| {
                    let id = identity(&token).ok_or(TargetChange::Unknown)?;
                    state.qualify_late(id, late, deadline)
                })
                .unwrap_or(Err(TargetChange::Unknown))
                .map(|field| {
                    let _ = target.qualified_late.set(field);
                })
        };
        if watching && consumed(token) {
            return Ok(());
        }
        if result == Err(TargetChange::Protected) {
            target.latch_protection();
        } else if result.is_ok() && !watching {
            target.mark_validated();
        }
        return target.changed.get().copied().map_or(result, Err);
    }
    let id = target.id;
    let budget = if target.chromium {
        CHROMIUM_RECHECK_BUDGET
    } else {
        REQUEST_BUDGET
    };
    let result = target
        .worker
        .request_until(Instant::now() + budget, move |state| state.revalidate(id))
        .unwrap_or(Err(TargetChange::Unknown));
    // The insertion path owns focus checks after committing to an attempt.
    // An in-flight poll may observe the caret moving from our own first packet.
    if watching && consumed(token) {
        return Ok(());
    }
    if result == Err(TargetChange::Protected) {
        target.latch_protection();
    } else if result.is_ok() {
        target.mark_validated();
    }
    target.changed.get().copied().map_or(result, Err)
}

struct Protection {
    live: Arc<AtomicBool>,
    detected: Arc<AtomicBool>,
}

pub(crate) fn bind_protection(
    token: &TargetToken,
    live: &Arc<AtomicBool>,
    detected: &Arc<AtomicBool>,
) {
    if let Some(id) = identity(token) {
        let _ = id.protection.set(Protection {
            live: live.clone(),
            detected: detected.clone(),
        });
    }
}

pub(crate) fn bind_write_permission(token: &TargetToken, allowed: &Arc<AtomicBool>) {
    if let Some(target) = identity(token) {
        let _ = target.write_permission.set(allowed.clone());
    }
}

pub(super) fn write_permitted(token: &TargetToken) -> bool {
    identity(token).is_some_and(|id| {
        id.changed.get().is_none()
            && id
                .write_permission
                .get()
                .is_none_or(|allowed| allowed.load(Ordering::Acquire))
    })
}

pub(super) fn write_focus(token: &TargetToken) -> Option<HWND> {
    let id = identity(token)?;
    if !write_permitted(token)
        || !on_default_desktop()
        || Window::foreground() != Some(id.window)
        || id.worker.expired()
    {
        return None;
    }
    let expected_focus = if id.late.is_some() {
        id.qualified_late.get()?.native_focus
    } else {
        id.native_focus
    };
    let focus = focus_hwnd(id.window);
    (focus.map(|hwnd| hwnd.0 as usize) == expected_focus)
        .then(|| focus.unwrap_or_else(|| id.window.handle()))
}

/// Processes that may read the pasted text: the window's own, and the one that
/// owns the focused child (WebView2 and UWP hosts).
pub(super) fn reader_pids(token: &TargetToken) -> [u32; 2] {
    let root = identity(token).map_or(0, |id| id.window.pid);
    let child = write_focus(token)
        .and_then(Window::new)
        .map_or(root, |window| window.pid);
    [root, child]
}

pub(super) fn arm_single_write(token: &TargetToken) -> bool {
    write_focus(token).is_some()
        && identity(token).is_some_and(|id| !id.attempted.swap(true, Ordering::AcqRel))
}

pub(super) fn native_edit(token: &TargetToken) -> Option<NativeEdit> {
    *identity(token)?.native_edit.lock().ok()?
}

pub(super) fn office_body(token: &TargetToken) -> bool {
    identity(token).is_some_and(|id| id.office)
}

pub(super) fn known_multiline(token: &TargetToken) -> bool {
    identity(token).is_some_and(|id| {
        id.qualified_late
            .get()
            .map_or(id.info.multiline, |field| field.multiline)
            == Some(true)
    })
}

pub(super) fn outlook_paste_only(token: &TargetToken) -> bool {
    identity(token).is_some_and(|id| {
        id.info.app == AppKind::Outlook
            && !id.office
            && id.native_edit.lock().ok().is_none_or(|e| e.is_none())
    })
}

pub(super) fn insert_office(token: &TargetToken, text: Zeroizing<Vec<u16>>) -> InsertOutcome {
    let not_started = InsertOutcome::NotWritten {
        reason: NotWrittenReason::TargetChanged,
    };
    let Some(id) = identity(token) else {
        return not_started;
    };
    let key = id.id;
    let root = id.window.hwnd;
    let Some(body) = id.native_focus else {
        return not_started;
    };
    let token = token.clone();
    let phase = Arc::new(std::sync::atomic::AtomicU8::new(0)); // ready, started, or cancelled
    let worker_phase = phase.clone();
    let deadline = Instant::now() + OFFICE_INSERT_BUDGET;
    let answer = id.worker.request_until(deadline, move |state| {
        let Some((_, saved)) = state.records.get(&key) else {
            return office::Write::NotStarted;
        };
        let Caret::Office(caret) = &saved.caret else {
            return office::Write::NotStarted;
        };
        let still_focused =
            || Instant::now() < deadline && write_focus(&token) == Some(HWND(body as _));
        office::write(
            caret,
            HWND(root as _),
            HWND(body as _),
            &text,
            || {
                still_focused()
                    && write_permitted(&token)
                    && worker_phase
                        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
            },
            still_focused,
        )
    });
    match answer {
        Some(office::Write::Delivered) => InsertOutcome::Delivered,
        Some(office::Write::NotStarted) => not_started,
        Some(office::Write::Uncertain) => InsertOutcome::Partial,
        None if phase.swap(2, Ordering::AcqRel) == 1 => InsertOutcome::Partial,
        None => not_started,
    }
}

fn checked_chromium_focus(
    automation: &IUIAutomation,
    focus_cache: &IUIAutomationCacheRequest,
    old: &Snapshot,
) -> Result<IUIAutomationElement, TargetChange> {
    use TargetChange::*;
    if !on_default_desktop() {
        return Err(Protected);
    }
    let focus =
        unsafe { automation.GetFocusedElementBuildCache(focus_cache) }.map_err(|_| Unknown)?;
    let password = unsafe { focus.GetCachedPropertyValueEx(UIA_IsPasswordPropertyId, true) }
        .map_err(|_| Unknown)
        .map(exact_bool)?;
    if password == Some(true) {
        return Err(Protected);
    }
    if Window::foreground() != Some(old.window)
        || focus_hwnd(old.window).map(|hwnd| hwnd.0 as usize) != old.native_focus
        || !unsafe { automation.CompareElements(&old.element, &focus) }
            .map_err(|_| Unknown)?
            .as_bool()
    {
        return Err(FocusMoved);
    }
    if password != Some(false)
        || !unsafe { focus.CachedIsEnabled() }
            .map_err(|_| Unknown)?
            .as_bool()
    {
        return Err(Unknown);
    }
    Ok(focus)
}

fn compare_carets(
    saved: &IUIAutomationTextRange,
    current: &IUIAutomationTextRange,
) -> Result<(), TargetChange> {
    for endpoint in [TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End] {
        if unsafe { saved.CompareEndpoints(endpoint, current, endpoint) }
            .map_err(|_| TargetChange::Unknown)?
            != 0
        {
            return Err(TargetChange::SelectionChanged);
        }
    }
    Ok(())
}

fn recheck_chromium(
    automation: &IUIAutomation,
    focus_cache: &IUIAutomationCacheRequest,
    old: &Snapshot,
) -> Result<(), TargetChange> {
    use TargetChange::*;
    let focus = checked_chromium_focus(automation, focus_cache, old)?;
    let Caret::Text(saved) = &old.caret else {
        return Err(Unknown);
    };
    let text: IUIAutomationTextPattern =
        unsafe { focus.GetCurrentPatternAs(UIA_TextPatternId) }.map_err(|_| Unknown)?;
    let selected = unsafe { text.GetSelection() }.map_err(|_| Unknown)?;
    let len = unsafe { selected.Length() }.map_err(|_| Unknown)?;
    if len == 0 {
        return Err(Unknown);
    }
    if len != 1 {
        return Err(SelectionChanged);
    }
    let range = unsafe { selected.GetElement(0) }.map_err(|_| Unknown)?;
    let start = TextPatternRangeEndpoint_Start;
    let end = TextPatternRangeEndpoint_End;
    if old.info.multiline != Some(false)
        && unsafe { range.CompareEndpoints(start, &range, end) }.map_err(|_| Unknown)? != 0
    {
        return Err(SelectionChanged);
    }
    compare_carets(saved, &range)?;
    if unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }
        .ok()
        .and_then(exact_bool)
        == Some(true)
    {
        return Err(Unknown);
    }
    if let Ok(value) =
        unsafe { focus.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
        && !unsafe { value.CurrentIsReadOnly() }.is_ok_and(|readonly| !readonly.as_bool())
    {
        return Err(Unknown);
    }
    Ok(())
}

/// Whether the caret of `token` is at the very start of its field, or may be.
/// A browser moves the saved caret along when the field is emptied, so that it
/// still looks unmoved after a click on "Send".
fn at_field_start(token: &TargetToken) -> bool {
    let Some(id) = identity(token) else {
        return true;
    };
    let key = id.id;
    id.worker
        .request(move |state| {
            let Some((_, old)) = state.records.get(&key) else {
                return true;
            };
            match &old.caret {
                Caret::Text(caret) => {
                    let start = TextPatternRangeEndpoint_Start;
                    unsafe {
                        old.element
                            .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                            .and_then(|text| text.DocumentRange())
                            .and_then(|field| caret.CompareEndpoints(start, &field, start))
                    }
                    .map_or(true, |position| position <= 0)
                }
                Caret::Edit { selection, .. } => selection[0] == 0,
                Caret::Office(_) => false,
            }
        })
        .unwrap_or(true)
}

pub(super) fn same_uia_focus(token: &TargetToken) -> bool {
    let Some(id) = identity(token) else {
        return false;
    };
    let key = id.id;
    id.worker
        .request(move |state| {
            let Some((_, old)) = state.records.get(&key) else {
                return false;
            };
            if old.chromium {
                return checked_chromium_focus(&state.automation, &state.focus_cache, old).is_ok();
            }
            // No caret comparison here: successful earlier packets move it.
            let Ok(focus) = (unsafe {
                state
                    .automation
                    .GetFocusedElementBuildCache(&state.focus_cache)
            }) else {
                return false;
            };
            unsafe { state.automation.CompareElements(&old.element, &focus) }
                .is_ok_and(|same| same.as_bool())
                && unsafe { focus.CachedIsEnabled() }.is_ok_and(|enabled| enabled.as_bool())
                && unsafe { focus.GetCachedPropertyValueEx(UIA_IsPasswordPropertyId, true) }
                    .is_ok_and(|value| exact_bool(value) == Some(false))
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct NativeEdit {
    hwnd: usize,
    selection: [u32; 2],
    pub(super) rich: bool,
    pub(super) multiline: bool,
    style_multiline: bool,
}

impl NativeEdit {
    fn shape(self) -> (usize, bool, bool, bool) {
        (self.hwnd, self.rich, self.multiline, self.style_multiline)
    }

    pub(super) fn hwnd(self) -> HWND {
        HWND(self.hwnd as _)
    }

    pub(super) fn writable_now(self, hwnd: HWND) -> bool {
        hwnd == self.hwnd()
            && unsafe { IsWindowEnabled(hwnd) }.as_bool()
            && literal_class(&class_name(hwnd)) == Some(self.rich)
            && window_style(hwnd).is_ok_and(|style| {
                style & (ES_PASSWORD | ES_READONLY) as u32 == 0
                    && (style & ES_MULTILINE as u32 != 0) == self.style_multiline
            })
            && edit_message(hwnd, EM_GETPASSWORDCHAR, WPARAM(0), LPARAM(0))
                .is_ok_and(|mask| mask == 0)
    }

    pub(super) fn caret_unchanged(self) -> bool {
        edit_selection(self.hwnd()).is_ok_and(|selection| selection == self.selection)
    }

    /// Characters between the saved caret and the current one; `None` when the
    /// control does not answer or the caret moved back.
    pub(super) fn caret_advance(self) -> Option<u32> {
        let [_, end] = edit_selection(self.hwnd()).ok()?;
        end.checked_sub(self.selection[0])
    }

    pub(super) fn caret_advanced(self, units: u32) -> bool {
        self.selection[0]
            .checked_add(units)
            .is_some_and(|expected| {
                edit_selection(self.hwnd()).is_ok_and(|selection| selection == [expected, expected])
            })
    }
}

fn literal_class(class: &str) -> Option<bool> {
    if class.eq_ignore_ascii_case("Edit") {
        return Some(false);
    }
    ["RichEdit20W", "RICHEDIT50W", "RichEditD2DPT"]
        .iter()
        .any(|name| class.eq_ignore_ascii_case(name))
        .then_some(true)
}

fn edit_selection(hwnd: HWND) -> Result<[u32; 2], Reject> {
    // Unlike EM_EXGETSEL (>= WM_USER), EM_GETSEL marshals DWORD pointers
    // across processes. Both Unicode Edit and RichEdit implement it.
    let mut start = u32::MAX;
    let mut end = u32::MAX;
    edit_message(
        hwnd,
        EM_GETSEL,
        WPARAM((&mut start as *mut u32) as usize),
        LPARAM((&mut end as *mut u32) as isize),
    )?;
    if start > end || end == u32::MAX {
        return Err(Selection.into());
    }
    Ok([start, end])
}

thread_local! {
    static LATE_FOREGROUND: Cell<Option<(Window, bool)>> = const { Cell::new(None) };
}

// Foreground events preserve a switch away and back between cheap HWND polls.
// Use a per-watch hook because a late take must also work if prewarm failed.
struct LateWatchHook(HWINEVENTHOOK);
impl LateWatchHook {
    fn new(root: Window) -> Option<Self> {
        unsafe extern "system" fn moved(
            _: HWINEVENTHOOK,
            _: u32,
            hwnd: HWND,
            _: i32,
            _: i32,
            _: u32,
            _: u32,
        ) {
            let _ = LATE_FOREGROUND.try_with(|state| {
                if let Some((root, false)) = state.get()
                    && hwnd != root.handle()
                {
                    state.set(Some((root, true)));
                }
            });
        }
        LATE_FOREGROUND.set(Some((root, false)));
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(moved),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        (!hook.0.is_null()).then_some(Self(hook))
    }

    fn drain_messages(&self) {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
    }

    fn displaced(&self) -> bool {
        self.drain_messages();
        LATE_FOREGROUND.get().is_some_and(|(_, moved)| moved)
    }
}
impl Drop for LateWatchHook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWinEvent(self.0) };
        LATE_FOREGROUND.set(None);
    }
}

/// Owned Win32 manual-reset event used to wake `MsgWaitForMultipleObjects` on Watch drop.
struct WakeEvent(HANDLE);
unsafe impl Send for WakeEvent {}
unsafe impl Sync for WakeEvent {}
impl WakeEvent {
    fn new() -> Option<Arc<Self>> {
        unsafe { CreateEventW(None, true, false, None) }
            .ok()
            .map(|h| Arc::new(Self(h)))
    }
    fn signal(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }
}
impl Drop for WakeEvent {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Watch {
    stopped: Arc<AtomicBool>,
    wake_event: Option<Arc<WakeEvent>>,
    thread: thread::Thread,
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(event) = &self.wake_event {
            event.signal();
        }
        self.thread.unpark();
    }
}

/// Fast Win32-only check on the watch thread (0 COM calls) to detect focus loss,
/// window destruction, secure desktop, or Win32 password/caret changes every 50 ms.
fn fast_watch_check(token: &TargetToken) -> Result<(), TargetChange> {
    if !on_default_desktop() {
        return Err(TargetChange::Protected);
    }
    let Some(id) = identity(token) else {
        return Err(TargetChange::Unknown);
    };
    if let Some(&change) = id.changed.get() {
        return Err(change);
    }
    if Window::new(id.window.handle()) != Some(id.window) {
        return Err(TargetChange::WindowGone);
    }
    if Window::foreground() != Some(id.window) {
        // Check if focus moved to a Win32 password field before reporting FocusMoved.
        if fast_win32_protected() {
            return Err(TargetChange::Protected);
        }
        return Err(TargetChange::FocusMoved);
    }
    if let Some(late) = id.late {
        return late.check();
    }
    if focus_hwnd(id.window).map(|hwnd| hwnd.0 as usize) != id.native_focus {
        if fast_win32_protected() {
            return Err(TargetChange::Protected);
        }
        return Err(TargetChange::FocusMoved);
    }
    if let Ok(guard) = id.native_edit.lock()
        && let Some(edit) = *guard
    {
        if !edit.writable_now(edit.hwnd()) {
            if fast_win32_protected() {
                return Err(TargetChange::Protected);
            }
            return Err(TargetChange::Unknown);
        }
        if !edit.caret_unchanged() {
            return Err(TargetChange::SelectionChanged);
        }
    }
    Ok(())
}

impl TargetProbe for UiaTargetProbe {
    fn capture(&self) -> TargetVerdict {
        let expected = Window::foreground().filter(|window| window.chromium_widget());
        let late = if insertion_method() == InsertionMethod::Paste {
            expected.and_then(LateWindow::capture)
        } else {
            None
        };
        let try_late = late.is_some();
        let deadline = Instant::now()
            + if expected.is_some() && !try_late {
                CHROMIUM_CAPTURE_BUDGET
            } else {
                REQUEST_BUDGET
            };
        let rejected = match self.worker().and_then(|worker| {
            let owner = worker.clone();
            worker.request_until(deadline, move |state| {
                state.capture(owner, expected, try_late, deadline)
            })
        }) {
            Some(Ok((id, image))) => return id.verdict(image.as_deref()),
            Some(Err(reject)) => reject,
            None => Unresponsive.into(),
        };
        if matches!(rejected, Reject::Uncertain(NoFocusedField | Unresponsive))
            && let Some((late, image)) = late
        {
            if let Err(change) = late.check() {
                return if change == TargetChange::Protected {
                    TargetVerdict::Protected
                } else {
                    rejected.into()
                };
            }
            // The person is speaking: the page has that long to describe itself.
            post_late_prewarm(&self.warmup_thread_id(), late.root.handle());
            // A hung press-time apartment may have been retired; give the
            // late token a usable generation for end-of-take qualification.
            if let Some(worker) = self.worker() {
                let mut id = Identity::new(
                    worker,
                    late.root,
                    true,
                    None,
                    TargetInfo {
                        app: late.app,
                        app_identity: None,
                        multiline: None,
                    },
                );
                id.late = Some(late);
                id.pages = late.pages;
                return id.verdict(image.as_deref());
            }
        }
        rejected.into()
    }

    fn watch(
        &self,
        token: &TargetToken,
        on_change: Box<dyn FnOnce(TargetChange) + Send>,
    ) -> WatchGuard {
        // Providers can omit UIA events, including for native Edit. Run fast
        // Win32 checks every 50 ms and COM/UIA revalidation at a reduced cadence
        // (100 ms UIA/Chromium, 200 ms heavy Office/NativeEdit), sleeping BEFORE
        // the first check so we never contend with capture()/revalidate_after_install().
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stop = stopped.clone();
        let wake_event = WakeEvent::new();
        let worker_wake = wake_event.clone();
        let worker_token = token.clone();
        let worker_slot = self.worker.clone();
        let warmup_tid = self.warmup_thread_id();
        let callback = Arc::new(Mutex::new(Some(on_change)));
        let worker_callback = callback.clone();
        let worker = thread::Builder::new()
            .name("sambler-target-watch".into())
            .spawn(move || {
                let is_late_token = is_late(&worker_token);
                // The token's own worker is retired by its first timeout: always
                // ask the current one, or password fields would go unnoticed for
                // the rest of the take.
                let password_focused =
                    || get_or_spawn_worker(&worker_slot).is_some_and(|w| protected_focus_uia(&w));
                let late_hook = identity(&worker_token)
                    .and_then(|id| id.late)
                    .and_then(|late| LateWatchHook::new(late.root));
                let com_period = identity(&worker_token).map_or(WATCH_UIA_PERIOD, |id| {
                    if id.office || id.native_edit.lock().ok().is_some_and(|e| e.is_some()) {
                        WATCH_HEAVY_COM_PERIOD
                    } else {
                        WATCH_UIA_PERIOD
                    }
                });
                let started = Instant::now();
                let mut last_com_check = started;
                let mut late_prewarmed = false;
                let mut displaced = false;

                let wait_slice = |dur: Duration| {
                    if let Some(hook) = &late_hook {
                        let handles = worker_wake.as_ref().map(|e| [e.0]);
                        let _ = unsafe {
                            MsgWaitForMultipleObjects(
                                handles.as_ref().map(|h| h.as_slice()),
                                false,
                                dur.as_millis().min(u32::MAX as u128) as u32,
                                QS_ALLINPUT,
                            )
                        };
                        hook.drain_messages();
                    } else {
                        thread::park_timeout(dur);
                    }
                };

                while !worker_stop.load(Ordering::Acquire) && !consumed(&worker_token) {
                    // Sleep BEFORE the first check so watch() never collides
                    // with capture() or revalidate_after_install() on sambler-uia-mta.
                    wait_slice(WATCH_FAST_PERIOD);
                    if worker_stop.load(Ordering::Acquire) || consumed(&worker_token) {
                        break;
                    }

                    if displaced {
                        // Keep checking for protected focus after the one-shot
                        // displacement callback has already been delivered.
                        let Some(id) = identity(&worker_token) else {
                            break;
                        };
                        let Some(protection) = id.protection.get() else {
                            break;
                        };
                        if !protection.live.load(Ordering::Acquire) {
                            break;
                        }
                        if fast_win32_protected()
                            || (last_com_check.elapsed() >= WATCH_HEAVY_COM_PERIOD && {
                                last_com_check = Instant::now();
                                password_focused()
                            })
                        {
                            id.latch_protection();
                            break;
                        }
                        continue;
                    }

                    // For LateWindow (Chromium in Paste mode), trigger one non-blocking
                    // background AXTree warm-up after ~250 ms so end-of-take qualify_late
                    // completes in ~10 ms instead of waiting 1450 ms.
                    if is_late_token && !late_prewarmed && started.elapsed() >= LATE_PREWARM_DELAY {
                        late_prewarmed = true;
                        if let Some(id) = identity(&worker_token)
                            && let Some(late) = id.late
                            && late.check().is_ok()
                        {
                            post_late_prewarm(&warmup_tid, late.root.handle());
                        }
                    }

                    // Fast Win32 check every 50 ms (zero COM traffic).
                    let check = fast_watch_check(&worker_token)
                        .and_then(|()| {
                            if late_hook.as_ref().is_some_and(LateWatchHook::displaced) {
                                Err(TargetChange::FocusMoved)
                            } else {
                                Ok(())
                            }
                        })
                        .and_then(|()| {
                            if !is_late_token && last_com_check.elapsed() >= com_period {
                                last_com_check = Instant::now();
                                revalidate(&worker_token, true)
                            } else if is_late_token
                                && last_com_check.elapsed() >= WATCH_HEAVY_COM_PERIOD
                            {
                                last_com_check = Instant::now();
                                if password_focused() {
                                    Err(TargetChange::Protected)
                                } else {
                                    Ok(())
                                }
                            } else {
                                Ok(())
                            }
                        });

                    if let Err(mut change) = check {
                        if consumed(&worker_token) {
                            break;
                        }
                        // If focus moved to another window/field, check UIA IsPassword
                        // immediately so browser password fields revoke capture right away
                        // instead of waiting for the next displaced-state poll.
                        if change == TargetChange::FocusMoved && password_focused() {
                            change = TargetChange::Protected;
                        }
                        if change == TargetChange::Protected
                            && let Some(id) = identity(&worker_token)
                        {
                            id.latch_protection();
                        }
                        let callback = worker_callback.lock().ok().and_then(|mut slot| slot.take());
                        if worker_stop.load(Ordering::Acquire) {
                            break;
                        }
                        if let Some(callback) = callback {
                            callback(change);
                        }
                        if change == TargetChange::Protected {
                            break;
                        }
                        displaced = true;
                    }
                }
            });
        match worker {
            Ok(worker) => Box::new(Watch {
                stopped,
                wake_event,
                thread: worker.thread().clone(),
            }),
            Err(_) => {
                if let Some(target) = identity(token) {
                    let _ = target.changed.set(TargetChange::Unknown);
                }
                if let Ok(mut slot) = callback.lock()
                    && let Some(callback) = slot.take()
                {
                    callback(TargetChange::Unknown);
                }
                Box::new(())
            }
        }
    }

    fn revalidate(&self, token: &TargetToken) -> Result<(), TargetChange> {
        revalidate_token(token)
    }

    fn recapture(&self, original: &TargetToken) -> Result<(TargetToken, TargetInfo), TargetChange> {
        let home = window_of(original).ok_or(TargetChange::Unknown)?;
        if !on_default_desktop() {
            return Err(TargetChange::Protected);
        }
        if Window::new(home.handle()) != Some(home) {
            return Err(TargetChange::WindowGone);
        }
        if Window::foreground() != Some(home) {
            return Err(TargetChange::FocusMoved);
        }
        let known = identity(original);
        // A late token was just given its time, in vain: look afresh instead.
        let before = match known {
            Some(id) if id.late.is_none() => revalidate_token(original),
            _ => Err(TargetChange::Unknown),
        };
        match self.capture() {
            TargetVerdict::Eligible { token, info } => {
                let found = identity(&token).ok_or(TargetChange::Unknown)?;
                if found.window != home {
                    return Err(TargetChange::FocusMoved);
                }
                // No field has the focus, or not yet: whichever gets it next
                // would receive the text.
                if found.late.is_some()
                    && let Some(known) = known
                {
                    return Err(if known.label.is_some() {
                        TargetChange::FocusMoved
                    } else {
                        TargetChange::Unknown
                    });
                }
                // Another field of the same window (address bar, search, tab…),
                // even one of the same name: a field the application rebuilt no
                // longer exists, one the person left does.
                let same_field = matches!(before, Ok(()) | Err(TargetChange::SelectionChanged))
                    || known.is_some_and(|id| {
                        id.runtime_id.is_some() && id.runtime_id == found.runtime_id
                    });
                // The same field in another tab is another field.
                if !same_field
                    && known.is_some_and(|id| !id.pages.still_shown_in(id.window.handle()))
                {
                    return Err(TargetChange::FocusMoved);
                }
                if let (Some(before), Some(now)) =
                    (known.and_then(|id| id.label.as_ref()), &found.label)
                    && !same_field
                    && (before != now || before.is_blank() || !element_gone(original))
                {
                    return Err(TargetChange::FocusMoved);
                }
                Ok((token, info))
            }
            TargetVerdict::Protected => Err(TargetChange::Protected),
            // In the window, but on a button or a page: the field may come back.
            TargetVerdict::Uncertain {
                reason: UncertainReason::NoFocusedField,
            } if known.is_some() => Err(TargetChange::FocusMoved),
            TargetVerdict::Sambler => Err(TargetChange::FocusMoved),
            TargetVerdict::Uncertain { .. } => Err(TargetChange::Unknown),
        }
    }

    fn knows_field(&self, original: &TargetToken) -> bool {
        identity(original).is_some_and(|id| {
            !id.worker.expired() && (id.late.is_none() || id.qualified_late.get().is_some())
        })
    }

    fn resume(&self, original: &TargetToken) -> Result<(), TargetChange> {
        // Its element went with the worker: it can never be recognised again.
        if !self.knows_field(original) {
            return Err(TargetChange::WindowGone);
        }
        revalidate_token(original)
    }

    fn landed(&self, written: &TargetToken, _: usize) -> Option<TargetToken> {
        let TargetVerdict::Eligible { token, .. } = self.capture() else {
            return None;
        };
        let (was, now) = (identity(written)?, identity(&token)?);
        (now.late.is_none() && was.window == now.window && same_element(was, now)).then_some(token)
    }

    fn follows(&self, landed: &TargetToken) -> bool {
        self.resume(landed).is_ok() && !at_field_start(landed)
    }

    fn keys_typed(&self) -> u32 {
        super::keyboard::keys_typed()
    }

    fn watch_idle(&self, on_protected: Box<dyn FnOnce() + Send>) -> WatchGuard {
        self.watch_protection(WATCH_IDLE_PERIOD, on_protected)
    }

    fn is_back(&self, original: &TargetToken) -> bool {
        window_of(original).is_some_and(|home| Window::foreground() == Some(home))
    }
}

fn runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    let array = unsafe { element.GetRuntimeId() }.ok()?;
    if array.is_null() {
        return None;
    }
    let mut data = std::ptr::null_mut();
    let id = unsafe { SafeArrayAccessData(array, &mut data) }
        .is_ok()
        .then(|| {
            let len = unsafe { (*array).rgsabound[0].cElements } as usize;
            let id = unsafe { std::slice::from_raw_parts(data.cast::<i32>(), len) }.to_vec();
            let _ = unsafe { SafeArrayUnaccessData(array) };
            id
        });
    let _ = unsafe { SafeArrayDestroy(array) };
    id.filter(|id| !id.is_empty())
}

fn same_element(a: &Identity, b: &Identity) -> bool {
    if a.runtime_id.is_some() && a.runtime_id == b.runtime_id {
        return true;
    }
    let (first, second) = (a.id, b.id);
    Arc::ptr_eq(&a.worker, &b.worker)
        && a.worker
            .request(move |state| {
                let (Some((_, first)), Some((_, second))) =
                    (state.records.get(&first), state.records.get(&second))
                else {
                    return false;
                };
                unsafe {
                    state
                        .automation
                        .CompareElements(&first.element, &second.element)
                }
                .is_ok_and(|same| same.as_bool())
            })
            .unwrap_or(false)
}

/// Whether the element of `token` no longer exists in its application. Anything
/// else, silence included, counts as still there.
fn element_gone(token: &TargetToken) -> bool {
    let Some(id) = identity(token) else {
        return false;
    };
    let key = id.id;
    id.worker
        .request(move |state| {
            state.records.get(&key).is_some_and(|(_, old)| {
                unsafe { old.element.CurrentIsEnabled() }
                    .is_err_and(|err| err.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE)
            })
        })
        .unwrap_or(false)
}

fn fast_win32_protected() -> bool {
    if !on_default_desktop() {
        return true;
    }
    if let Some(hwnd) = Window::foreground().and_then(focus_hwnd)
        && literal_class(&class_name(hwnd)).is_some()
        && (window_style(hwnd).is_ok_and(|style| style & ES_PASSWORD as u32 != 0)
            || edit_message(hwnd, EM_GETPASSWORDCHAR, WPARAM(0), LPARAM(0))
                .is_ok_and(|mask| mask != 0))
    {
        return true;
    }
    false
}

/// Verifies that a Chromium UIA focused element with `IsPassword == false` is a
/// genuine focused editable control belonging to `window` (never a cold root
/// `Pane`/`Window` or read-only page `Document` masking an unattached password field).
fn fast_chromium_element_clear(
    focus: &IUIAutomationElement,
    window: Window,
    focus_child_pid: Option<u32>,
) -> bool {
    let Ok(el_pid) = (unsafe { focus.CachedProcessId() }) else {
        return false;
    };
    let el_pid = el_pid as u32;
    let el_hwnd = unsafe { focus.CachedNativeWindowHandle() }.ok();
    let belongs_to_window = el_pid == window.pid
        || focus_child_pid.is_some_and(|pid| pid == el_pid)
        || el_hwnd.is_some_and(|hwnd| {
            !hwnd.0.is_null() && unsafe { GetAncestor(hwnd, GA_ROOT) } == window.handle()
        });
    if !belongs_to_window {
        return false;
    }
    if !unsafe { focus.CachedIsEnabled() }.is_ok_and(|b| b.as_bool())
        || !unsafe { focus.CachedHasKeyboardFocus() }.is_ok_and(|b| b.as_bool())
    {
        return false;
    }
    let Ok(control) = (unsafe { focus.CachedControlType() }) else {
        return false;
    };
    if control == UIA_EditControlTypeId {
        return true;
    }
    if control == UIA_DocumentControlTypeId {
        // Only treat a Document node as Clear when proven editable (e.g.
        // contenteditable), never a cold top-level webpage Document root.
        let value_avail =
            unsafe { focus.GetCachedPropertyValueEx(UIA_IsValuePatternAvailablePropertyId, true) }
                .ok()
                .and_then(exact_bool);
        if value_avail == Some(true) {
            match unsafe { focus.GetCachedPropertyValueEx(UIA_ValueIsReadOnlyPropertyId, true) }
                .ok()
                .and_then(exact_bool)
            {
                Some(false) => return true,
                Some(true) => return false,
                None => {}
            }
        }
        if let Ok(text) =
            unsafe { focus.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
            && let Ok(selection) = unsafe { text.GetSelection() }
            && unsafe { selection.Length() }.ok() == Some(1)
            && let Ok(range) = unsafe { selection.GetElement(0) }
        {
            return unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }
                .ok()
                .and_then(exact_bool)
                == Some(false);
        }
    }
    false
}

fn protected_focus_uia(worker: &Worker) -> bool {
    worker
        .request_fast(Instant::now() + REQUEST_BUDGET, |state| {
            unsafe {
                state
                    .automation
                    .GetFocusedElementBuildCache(&state.password_cache)
            }
            .ok()
            .is_some_and(|focus| {
                unsafe { focus.GetCachedPropertyValueEx(UIA_IsPasswordPropertyId, true) }
                    .is_ok_and(|value| exact_bool(value) == Some(true))
            })
        })
        .unwrap_or(false)
}

fn on_default_desktop() -> bool {
    let Ok(desktop) = (unsafe { OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS) })
    else {
        return false;
    };
    let mut name = [0u16; 64];
    let read = unsafe {
        let result = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            std::mem::size_of_val(&name) as u32,
            None,
        );
        let _ = CloseDesktop(desktop);
        result
    };
    // Fail closed on Winlogon and any other non-default desktop.
    read.is_ok()
        && name.iter().position(|&unit| unit == 0).is_some_and(|end| {
            String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
        })
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn integrity(process: HANDLE) -> Option<u32> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let token = Handle(token);
    // A mandatory label consists of a TOKEN_MANDATORY_LABEL followed by a SID.
    // Aligned storage exceeds both the label and SECURITY_MAX_SID_SIZE.
    let mut buffer = [0usize; 32];
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            &mut size,
        )
        .ok()?;
        let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        Some(*GetSidSubAuthority(
            label.Label.Sid,
            u32::from(count.checked_sub(1)?),
        ))
    }
}

/// Whether `hwnd` runs at a higher integrity level than Sambler, or one it may
/// not read: Windows then hides the keyboard from Sambler's low-level hook.
pub(super) fn outranks_us(hwnd: HWND) -> bool {
    let Some(window) = Window::new(hwnd) else {
        return false;
    };
    if window.pid == std::process::id() {
        return false;
    }
    let theirs = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, window.pid) }
        .ok()
        .and_then(|process| integrity(Handle(process).0));
    let ours = integrity(unsafe { GetCurrentProcess() });
    match (theirs, ours) {
        (Some(theirs), Some(ours)) => theirs > ours,
        (None, _) => true,
        (_, None) => false,
    }
}

fn process_image(process: HANDLE) -> Option<PathBuf> {
    let image = |buffer: &mut [u16]| {
        let mut len = buffer.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )?;
        }
        Ok::<_, windows::core::Error>(PathBuf::from(OsString::from_wide(&buffer[..len as usize])))
    };
    match image(&mut [0; 1024]) {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
            image(&mut vec![0; 32_768]).ok()
        }
        result => result.ok(),
    }
}

fn app_kind(image: Option<&Path>) -> AppKind {
    let name = image.and_then(Path::file_name).unwrap_or_default();
    match name.to_string_lossy().to_ascii_lowercase().as_str() {
        "notepad.exe" => AppKind::Notepad,
        "winword.exe" => AppKind::Word,
        "outlook.exe" | "olk.exe" => AppKind::Outlook,
        "msedge.exe" => AppKind::Edge,
        "chrome.exe" => AppKind::Chrome,
        // VS Code and its forks share the DOM that `code_area` recognizes.
        "code.exe"
        | "code - insiders.exe"
        | "cursor.exe"
        | "windsurf.exe"
        | "vscodium.exe"
        | "kiro.exe"
        | "trae.exe"
        | "trae cn.exe"
        | "antigravity.exe" => AppKind::VsCode,
        _ => AppKind::Other,
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut name = [0u16; 256];
    let size = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..size.max(0) as usize])
}

/// Returns the focused child HWND belonging to `window`, including cross-process
/// child HWNDs hosted inside UWP `ApplicationFrameWindow` or WebView2 hosts
/// (`olk.exe`, `ms-teams.exe`, Tauri, WinUI3).
fn focus_hwnd(window: Window) -> Option<HWND> {
    let valid_descendant = |hwnd: HWND| -> Option<Window> {
        let actual = Window::new(hwnd)?;
        if actual.pid == std::process::id() {
            return None;
        }
        (unsafe { GetAncestor(hwnd, GA_ROOT) } == window.handle()).then_some(actual)
    };

    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(window.thread, &mut info) }.is_ok()
        && let Some(actual) = valid_descendant(info.hwndFocus)
    {
        return Some(actual.handle());
    }

    // Cross-process focus (UWP CoreWindow inside ApplicationFrameHost, or
    // msedgewebview2.exe inside olk.exe / ms-teams.exe) lives on the foreground
    // input thread (thread 0), still parented under `window.handle()`.
    let mut fg = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(0, &mut fg) }.is_ok()
        && let Some(actual) = valid_descendant(fg.hwndFocus)
    {
        return Some(actual.handle());
    }
    None
}

fn edit_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Result<usize, Reject> {
    edit_message_timeout(hwnd, message, wparam, lparam, 50)
}

fn edit_message_timeout(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    timeout_ms: u32,
) -> Result<usize, Reject> {
    let mut result = 0;
    if unsafe {
        SendMessageTimeoutW(
            hwnd,
            message,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            timeout_ms,
            Some(&mut result),
        )
    }
    .0 == 0
    {
        return Err(Unresponsive.into());
    }
    Ok(result)
}

fn window_style(hwnd: HWND) -> Result<u32, Reject> {
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        if style == 0 && GetLastError() != ERROR_SUCCESS {
            return Err(NoFocusedField.into());
        }
        Ok(style as u32)
    }
}

fn exact_bool(mut value: VARIANT) -> Option<bool> {
    unsafe {
        let scalar = &value.Anonymous.Anonymous;
        let answer = (scalar.vt == VT_BOOL).then(|| scalar.Anonymous.boolVal.0 != 0);
        // Missing-property sentinels can contain an owned IUnknown.
        let _ = VariantClear(&mut value);
        answer
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodeArea {
    Terminal,
    Chat,
    Unspecified,
}

fn code_area(metadata: &str) -> CodeArea {
    let metadata = metadata.to_ascii_lowercase();
    if [
        "xterm",
        "integrated-terminal",
        "terminal-input",
        "terminal-instance",
        "terminal-editor",
    ]
    .iter()
    .any(|id| metadata.contains(id))
    {
        CodeArea::Terminal
    } else if ["chat-input", "chatinput", "interactive-input-part"]
        .iter()
        .any(|id| metadata.contains(id))
    {
        CodeArea::Chat
    } else {
        CodeArea::Unspecified
    }
}

fn aria_multiline(properties: &str) -> Option<bool> {
    properties.split(';').find_map(|property| {
        let (key, value) = property.trim().split_once('=')?;
        if key != "multiline" {
            return None;
        }
        match value {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    })
}

fn resolve_multiline(
    app: AppKind,
    control: UIA_CONTROLTYPE_ID,
    native_style_multiline: Option<bool>,
    is_code_chat: bool,
    aria: Option<&str>,
) -> Option<bool> {
    // Win11 Notepad (RichEditD2DPT) exposes Document control type and accepts
    // multiline even when Win32 ES_MULTILINE style bit is absent.
    if app == AppKind::Notepad && control == UIA_DocumentControlTypeId {
        return Some(true);
    }
    if let Some(ml) = native_style_multiline {
        return Some(ml);
    }
    if is_code_chat {
        return Some(true);
    }
    if let Some(ml) = aria.and_then(aria_multiline) {
        return Some(ml);
    }
    // Treat UIA_DocumentControlTypeId (contenteditable, rich editors, Word
    // fallback, Firefox/Chromium documents) as multiline unless aria-multiline=false
    // was explicitly declared (handled above).
    if control == UIA_DocumentControlTypeId {
        return Some(true);
    }
    None
}

fn belongs(
    state: &State,
    element: &IUIAutomationElement,
    mut hwnd: HWND,
    window: Window,
    element_pid: u32,
    app: AppKind,
) -> Result<bool, Reject> {
    let mut walk = None;
    let mut current = element.clone();
    let mut matches_window = false;
    let mut is_chat = false;
    for _ in 0..BELONGS_MAX_DEPTH {
        if app == AppKind::VsCode {
            for metadata in [unsafe { current.CachedAutomationId() }, unsafe {
                current.CachedClassName()
            }]
            .into_iter()
            .flatten()
            {
                match code_area(&metadata.to_string()) {
                    CodeArea::Terminal => return Err(Terminal.into()),
                    CodeArea::Chat => is_chat = true,
                    CodeArea::Unspecified => {}
                }
            }
        }
        if let Some(native) = Window::new(hwnd) {
            let allowed_pid = native.pid == window.pid || native.pid == element_pid;
            if !allowed_pid || unsafe { GetAncestor(hwnd, GA_ROOT) } != window.handle() {
                return if matches_window {
                    Ok(is_chat)
                } else {
                    Err(NoFocusedField.into())
                };
            }
            matches_window = true;
            if hwnd == window.handle() || app != AppKind::VsCode {
                return Ok(is_chat);
            }
        }
        let walker = match &walk {
            Some(walker) => walker,
            None => {
                walk.insert(unsafe { state.automation.RawViewWalker() }.map_err(|_| Unsupported)?)
            }
        };
        match unsafe { walker.GetParentElementBuildCache(&current, &state.walk_cache) } {
            Ok(parent) => current = parent,
            Err(_) => break,
        }
        hwnd = unsafe { current.CachedNativeWindowHandle() }.map_err(|_| NoFocusedField)?;
    }
    if matches_window {
        Ok(is_chat)
    } else {
        Err(NoFocusedField.into())
    }
}

fn inspect(state: &State, require_explicit_password_false: bool) -> Result<Snapshot, Reject> {
    if !on_default_desktop() {
        return Err(Reject::Protected);
    }
    let window = Window::foreground().ok_or(NoFocusedField)?;
    if window.pid == std::process::id() {
        return Err(Reject::OwnProcess);
    }
    let root_class = class_name(window.handle());
    match root_class.to_ascii_lowercase().as_str() {
        "consolewindowclass" | "cascadia_hosting_window_class" => return Err(Terminal.into()),
        "tscshellcontainerclass" => return Err(RemoteDesktop.into()),
        _ => {}
    }

    let native_focus = focus_hwnd(window);
    let native_class = native_focus.map(class_name);
    let plain_edit = native_class
        .as_deref()
        .is_some_and(|class| class.eq_ignore_ascii_case("Edit"));
    let rich_edit = native_class
        .as_deref()
        .is_some_and(|class| class.to_ascii_lowercase().starts_with("richedit"));
    let native_editor = native_focus.filter(|_| plain_edit || rich_edit);
    let native_style = native_editor.map(window_style).transpose()?;
    if native_style.is_some_and(|style| style & ES_PASSWORD as u32 != 0) {
        return Err(Reject::Protected);
    }
    if plain_edit
        && edit_message(
            native_editor.ok_or(NoFocusedField)?,
            EM_GETPASSWORDCHAR,
            WPARAM(0),
            LPARAM(0),
        )? != 0
    {
        return Err(Reject::Protected);
    }

    // Fetch all element properties in a single COM roundtrip via IUIAutomationCacheRequest.
    let element = unsafe {
        state
            .automation
            .GetFocusedElementBuildCache(&state.inspect_cache)
    }
    .map_err(|_| NoFocusedField)?;
    let password = unsafe { element.GetCachedPropertyValueEx(UIA_IsPasswordPropertyId, true) }
        .map(exact_bool)
        .map_err(|_| Unsupported)?;
    if password == Some(true) {
        return Err(Reject::Protected);
    }

    let process = Handle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, window.pid) }
            .map_err(|_| Elevated)?,
    );
    let our_integrity = integrity(unsafe { GetCurrentProcess() }).ok_or(Elevated)?;
    if integrity(process.0).ok_or(Elevated)? > our_integrity {
        return Err(Elevated.into());
    }

    let element_pid = unsafe { element.CachedProcessId() }.map_err(|_| NoFocusedField)? as u32;
    let mut element_image = None;
    if element_pid != window.pid {
        if element_pid == std::process::id() {
            return Err(Reject::OwnProcess);
        }
        // Cross-process UWP (ApplicationFrameHost.exe) or WebView2 child
        // (olk.exe / ms-teams.exe / Tauri / WinUI3): verify UIPI integrity on
        // the element's own process as well!
        let el_proc = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, element_pid) }
                .map_err(|_| Elevated)?,
        );
        if integrity(el_proc.0).ok_or(Elevated)? > our_integrity {
            return Err(Elevated.into());
        }
        if root_class.eq_ignore_ascii_case("ApplicationFrameWindow") {
            element_image = process_image(el_proc.0);
        }
    }
    if let Some(focus_win) = native_focus.and_then(Window::new)
        && focus_win.pid != window.pid
        && focus_win.pid != element_pid
    {
        if focus_win.pid == std::process::id() {
            return Err(Reject::OwnProcess);
        }
        let focus_proc = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, focus_win.pid) }
                .map_err(|_| Elevated)?,
        );
        if integrity(focus_proc.0).ok_or(Elevated)? > our_integrity {
            return Err(Elevated.into());
        }
    }

    let image = element_image.or_else(|| process_image(process.0));
    let app = app_kind(image.as_deref());
    let element_hwnd = unsafe { element.CachedNativeWindowHandle() }.map_err(|_| NoFocusedField)?;
    let is_code_chat = belongs(state, &element, element_hwnd, window, element_pid, app)?;
    let chromium = is_chromium_class(&root_class)
        || native_class.as_deref().is_some_and(is_chromium_class)
        || (!element_hwnd.0.is_null() && is_chromium_class(&class_name(element_hwnd)))
        || has_chromium_child(window.handle());

    // Only trust Win32 styles or messages for the exact native element with focus.
    let styles = native_style.filter(|_| native_editor == Some(element_hwnd));
    let office_body = match (app, native_class.as_deref()) {
        (AppKind::Word, Some(class)) if class.eq_ignore_ascii_case("_WwG") => {
            Some(OfficeKind::Word)
        }
        (AppKind::Outlook, Some(class))
            if class.eq_ignore_ascii_case("_WwG")
                && root_class.eq_ignore_ascii_case("rctrl_renwnd32") =>
        {
            Some(OfficeKind::Outlook)
        }
        _ => None,
    };
    if password != Some(false)
        && (require_explicit_password_false
            || (!(plain_edit && styles.is_some()) && office_body.is_none()))
    {
        return Err(Unsupported.into());
    }
    if !unsafe { element.CachedIsEnabled() }
        .map_err(|_| NoFocusedField)?
        .as_bool()
        || !unsafe { element.CachedHasKeyboardFocus() }
            .map_err(|_| NoFocusedField)?
            .as_bool()
        || !unsafe { element.CachedIsKeyboardFocusable() }
            .map_err(|_| NoFocusedField)?
            .as_bool()
    {
        return Err(NoFocusedField.into());
    }
    let control = unsafe { element.CachedControlType() }.map_err(|_| Unsupported)?;
    if control != UIA_EditControlTypeId && control != UIA_DocumentControlTypeId {
        return Err(NoFocusedField.into());
    }

    // Track whether Office COM already proved the document is writable when
    // falling back from a non-main story (comment, header, footer, text box).
    let mut office_readonly: Option<bool> = None;
    if let Some(kind) = office_body {
        let body = native_focus.ok_or(NoFocusedField)?;
        match office::caret(kind, window.handle(), body) {
            office::CaretResult::Ready(caret, _, _) => {
                if Window::foreground() != Some(window)
                    || focus_hwnd(window) != Some(body)
                    || !on_default_desktop()
                {
                    return Err(NoFocusedField.into());
                }
                return Ok(Snapshot {
                    window,
                    chromium: false,
                    native_focus: Some(body.0 as usize),
                    native_edit: None,
                    element,
                    caret: Caret::Office(caret),
                    info: TargetInfo {
                        app,
                        app_identity: None,
                        multiline: Some(true),
                    },
                    image,
                });
            }
            office::CaretResult::ReadOnly => return Err(ReadOnly.into()),
            office::CaretResult::Selection => return Err(Selection.into()),
            office::CaretResult::Fallback { verified_writable } => {
                // Fall back cleanly to UIA/Paste (Word comments, headers, footers,
                // or Outlook non-WordEditor surfaces).
                if verified_writable {
                    office_readonly = Some(false);
                }
            }
        }
    }

    let native_readonly = styles.map(|style| style & ES_READONLY as u32 != 0);
    let value_readonly = match unsafe {
        element.GetCachedPropertyValueEx(UIA_IsValuePatternAvailablePropertyId, true)
    }
    .ok()
    .and_then(exact_bool)
    {
        Some(false) => None,
        Some(true) => {
            match unsafe { element.GetCachedPropertyValueEx(UIA_ValueIsReadOnlyPropertyId, true) }
                .ok()
                .and_then(exact_bool)
            {
                Some(ro) => Some(ro),
                None => unsafe {
                    element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                }
                .ok()
                .map(|value| unsafe { value.CurrentIsReadOnly() }.map(|b| b.as_bool()))
                .transpose()
                .map_err(|_| Unsupported)?,
            }
        }
        None => {
            unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .ok()
                .map(|value| unsafe { value.CurrentIsReadOnly() }.map(|b| b.as_bool()))
                .transpose()
                .map_err(|_| Unsupported)?
        }
    };
    if native_readonly == Some(true) || value_readonly == Some(true) {
        return Err(ReadOnly.into());
    }

    let aria_owned = unsafe { element.CachedAriaProperties() }
        .ok()
        .map(|properties| properties.to_string());
    let style_multiline = styles.map(|style| style & ES_MULTILINE as u32 != 0);
    let multiline = resolve_multiline(
        app,
        control,
        style_multiline,
        is_code_chat,
        aria_owned.as_deref(),
    );

    // Without WordEditor, allow Outlook verified multiline bodies AND single-line
    // fields (such as the subject line), requiring Paste unless it's a native Edit.
    if app == AppKind::Outlook
        && styles.is_none()
        && (multiline.is_none() || insertion_method() != InsertionMethod::Paste)
    {
        return Err(Unsupported.into());
    }

    let allow_selection = multiline == Some(false);
    let native_selection = |hwnd| -> Result<[u32; 2], Reject> {
        let [start, end] = edit_selection(hwnd)?;
        if start != end && !allow_selection {
            return Err(Selection.into());
        }
        Ok([start, end])
    };
    let caret =
        match unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        {
            Ok(text) => {
                let selection = unsafe { text.GetSelection() }.map_err(|_| Unsupported)?;
                let len = unsafe { selection.Length() }.map_err(|_| Unsupported)?;
                if len == 0 {
                    return Err(Unsupported.into());
                }
                if len != 1 {
                    return Err(Selection.into());
                }
                let range = unsafe { selection.GetElement(0) }.map_err(|_| Selection)?;
                if !allow_selection
                    && unsafe {
                        range.CompareEndpoints(
                            TextPatternRangeEndpoint_Start,
                            &range,
                            TextPatternRangeEndpoint_End,
                        )
                    }
                    .map_err(|_| Selection)?
                        != 0
                {
                    return Err(Selection.into());
                }
                let text_readonly = unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId) }
                    .ok()
                    .and_then(exact_bool);
                if text_readonly == Some(true) {
                    return Err(ReadOnly.into());
                }
                if [
                    native_readonly,
                    value_readonly,
                    text_readonly,
                    office_readonly,
                ]
                .iter()
                .all(Option::is_none)
                {
                    return Err(Unsupported.into());
                }
                Caret::Text(unsafe { range.Clone() }.map_err(|_| Selection)?)
            }
            Err(_) if (plain_edit || rich_edit) && native_readonly == Some(false) => Caret::Edit {
                hwnd: element_hwnd,
                selection: native_selection(element_hwnd)?,
            },
            Err(_) => return Err(Unsupported.into()),
        };
    let native_edit = match (styles, native_class.as_deref().and_then(literal_class)) {
        (Some(style), Some(rich)) if unsafe { IsWindowUnicode(element_hwnd) }.as_bool() => {
            let style_ml = style & ES_MULTILINE as u32 != 0;
            Some(NativeEdit {
                hwnd: element_hwnd.0 as usize,
                selection: native_selection(element_hwnd)?,
                rich,
                multiline: multiline.unwrap_or(style_ml),
                style_multiline: style_ml,
            })
        }
        _ => None,
    };
    if Window::foreground() != Some(window) || focus_hwnd(window) != native_focus {
        return Err(NoFocusedField.into());
    }
    if !on_default_desktop() {
        return Err(Reject::Protected);
    }
    Ok(Snapshot {
        window,
        chromium,
        native_focus: native_focus.map(|hwnd| hwnd.0 as usize),
        native_edit,
        element,
        caret,
        info: TargetInfo {
            app,
            app_identity: None,
            multiline,
        },
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_tab_or_a_closed_one_is_not_the_page_of_the_take() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWNA, ShowWindow, WINDOW_STYLE, WS_CHILD,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        };
        let window = |style: WINDOW_STYLE, parent: Option<HWND>| unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                windows::core::w!("STATIC"),
                None,
                style | WS_VISIBLE,
                -32_000,
                -32_000,
                1,
                1,
                parent,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let root = window(WS_POPUP, None);
        let (tab, panel) = (window(WS_CHILD, Some(root)), window(WS_CHILD, Some(root)));
        let mut pages = Pages::default();
        pages.0[0] = tab.0 as usize;
        assert!(pages.still_shown_in(root));
        assert!(Pages::default().still_shown_in(root));
        pages.0[1] = panel.0 as usize;
        assert!(pages.still_shown_in(root));
        // Another tab in front, while the side panel stays.
        let _ = unsafe { ShowWindow(tab, SW_HIDE) };
        assert!(!pages.still_shown_in(root));
        let _ = unsafe { ShowWindow(tab, SW_SHOWNA) };
        assert!(pages.still_shown_in(root));
        unsafe { DestroyWindow(tab) }.unwrap();
        assert!(!pages.still_shown_in(root));
        unsafe { DestroyWindow(root) }.unwrap();
    }

    #[test]
    fn polls_during_a_long_qualification_do_not_retire_the_worker() {
        let worker = Worker::spawn().unwrap();
        let busy = worker.clone();
        let long = thread::spawn(move || {
            busy.request_until(Instant::now() + Duration::from_secs(3), |_| {
                thread::sleep(Duration::from_millis(1200));
            })
        });
        thread::sleep(Duration::from_millis(100));
        for _ in 0..8 {
            let deadline = Instant::now() + Duration::from_millis(60);
            assert_eq!(worker.request_fast(deadline, |_| ()), None);
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!worker.expired());
        assert_eq!(long.join().unwrap(), Some(()));
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(worker.request_fast(deadline, |_| 7), Some(7));
    }

    #[test]
    fn metadata_separates_terminal_and_chat_and_resolves_multiline() {
        assert_eq!(code_area("xterm-helper-textarea"), CodeArea::Terminal);
        assert_eq!(code_area("chat-input-container"), CodeArea::Chat);
        assert_eq!(
            code_area("chat-input integrated-terminal"),
            CodeArea::Terminal
        );
        assert_eq!(code_area("monaco-editor"), CodeArea::Unspecified);
        assert_eq!(aria_multiline("required=false;multiline=true"), Some(true));
        assert_eq!(aria_multiline("multiline=false"), Some(false));
        assert_eq!(aria_multiline("readonly=false"), None);

        // Notepad Win11 RichEditD2DPT resolves Some(true) even if ES_MULTILINE bit is absent.
        assert_eq!(
            resolve_multiline(
                AppKind::Notepad,
                UIA_DocumentControlTypeId,
                Some(false),
                false,
                None
            ),
            Some(true)
        );
        // Firefox/Web contenteditable Document resolves Some(true) unless aria-multiline=false.
        assert_eq!(
            resolve_multiline(AppKind::Other, UIA_DocumentControlTypeId, None, false, None),
            Some(true)
        );
        assert_eq!(
            resolve_multiline(
                AppKind::Other,
                UIA_DocumentControlTypeId,
                None,
                false,
                Some("multiline=false")
            ),
            Some(false)
        );
        // Firefox <textarea> (Edit + aria multiline=true) resolves Some(true).
        assert_eq!(
            resolve_multiline(
                AppKind::Other,
                UIA_EditControlTypeId,
                None,
                false,
                Some("multiline=true")
            ),
            Some(true)
        );
        // Plain Edit without aria-multiline stays None.
        assert_eq!(
            resolve_multiline(AppKind::Other, UIA_EditControlTypeId, None, false, None),
            None
        );
    }

    /// Opens a browser off screen with a profile of its own, as nothing else
    /// starts with a page that was never described:
    /// `SAMBLER_BROWSER=<brave.exe> cargo test --lib -- --ignored cold_browser`.
    #[test]
    #[ignore = "opens the browser named by SAMBLER_BROWSER"]
    fn a_cold_browser_shows_its_field_once_woken() {
        let browser = std::env::var_os("SAMBLER_BROWSER").expect("SAMBLER_BROWSER");
        let field_ready = |wake: bool| {
            let dir =
                std::env::temp_dir().join(format!("sambler-cold-{}-{wake}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let page = dir.join("page.html");
            std::fs::write(&page, "<textarea aria-label=ProbeField></textarea>").unwrap();
            let mut child = std::process::Command::new(&browser)
                .arg(format!("--user-data-dir={}", dir.display()))
                .args(["--no-first-run", "--no-default-browser-check"])
                .args(["--window-position=-3000,-3000", "--window-size=700,500"])
                .arg("--disable-features=CalculateNativeWinOcclusion")
                .arg(&page)
                .spawn()
                .unwrap();
            thread::sleep(Duration::from_millis(3500));
            struct Search(u32, Option<HWND>);
            unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
                let search = unsafe { &mut *(param.0 as *mut Search) };
                if Window::new(hwnd).is_some_and(|window| window.pid == search.0)
                    && unsafe { IsWindowVisible(hwnd) }.as_bool()
                    && has_chromium_child(hwnd)
                {
                    search.1 = Some(hwnd);
                }
                BOOL::from(search.1.is_none())
            }
            let mut search = Search(child.id(), None);
            let _ =
                unsafe { EnumWindows(Some(visit), LPARAM((&mut search as *mut Search) as isize)) };
            let found = search.1.map(|root| {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if wake {
                    wake_chromium_pages(root);
                }
                thread::sleep(Duration::from_millis(400));
                let automation = automation_client().unwrap();
                unsafe {
                    let name = VARIANT::from("ProbeField");
                    let field = automation
                        .CreatePropertyCondition(UIA_NamePropertyId, &name)
                        .unwrap();
                    let page = automation.ElementFromHandle(root).unwrap();
                    let find = || page.FindFirst(TreeScope_Descendants, &field).ok();
                    let found = find();
                    if let Some(found) = &found {
                        let id = runtime_id(found);
                        assert!(id.is_some());
                        assert_eq!(id, runtime_id(&find().unwrap()));
                        assert_ne!(id, runtime_id(&page));
                    }
                    found.is_some()
                }
            });
            let _ = child.kill();
            let _ = child.wait();
            thread::sleep(Duration::from_millis(500));
            let _ = std::fs::remove_dir_all(&dir);
            found.expect("browser window")
        };
        assert!(
            !field_ready(false),
            "already described: this proves nothing"
        );
        assert!(field_ready(true));
    }

    #[test]
    fn app_kind_recognizes_vscode_forks_and_chromium_classes() {
        for exe in [
            "C:\\Apps\\code.exe",
            "C:\\Apps\\Code - Insiders.exe",
            "C:\\Apps\\Cursor.exe",
            "C:\\Apps\\Windsurf.exe",
            "C:\\Apps\\VSCodium.exe",
            "C:\\Apps\\Kiro.exe",
            "C:\\Apps\\Trae.exe",
            "C:\\Apps\\Trae CN.exe",
            "C:\\Apps\\Antigravity.exe",
        ] {
            assert_eq!(app_kind(Some(Path::new(exe))), AppKind::VsCode);
        }
        assert!(is_chromium_class("Chrome_WidgetWin_1"));
        assert!(is_chromium_class("Chrome_WidgetWin_0"));
        assert!(is_chromium_class("Chrome_RenderWidgetHostHWND"));
        assert!(!is_chromium_class("Notepad"));
    }

    #[test]
    fn native_write_gate_stays_revocable_after_attempt_is_consumed() {
        let (jobs, _unused) = mpsc::sync_channel(1);
        let token = TargetToken(Arc::new(Identity {
            worker: Arc::new(Worker {
                jobs,
                expired: Arc::new(AtomicBool::new(false)),
                fast_since_ms: Arc::default(),
            }),
            id: 1,
            window: Window {
                hwnd: 1,
                thread: 1,
                pid: 1,
            },
            pages: Pages::default(),
            chromium: false,
            native_focus: None,
            label: None,
            runtime_id: None,
            native_edit: Mutex::new(None),
            office: false,
            info: TargetInfo {
                app: AppKind::Other,
                app_identity: None,
                multiline: None,
            },
            late: None,
            qualified_late: OnceLock::new(),
            last_validated_ms: AtomicU64::new(mono_ms()),
            attempted: AtomicBool::new(true),
            write_permission: OnceLock::new(),
            protection: OnceLock::new(),
            changed: OnceLock::new(),
            lifetime: Arc::new(()),
        }));
        let allowed = Arc::new(AtomicBool::new(true));
        bind_write_permission(&token, &allowed);
        assert!(write_permitted(&token));
        allowed.store(false, Ordering::Release);
        assert!(!write_permitted(&token));
    }

    #[test]
    fn hung_request_retires_its_apartment_without_waiting() {
        let probe = UiaTargetProbe::for_fixture(0, false);
        let first = probe.worker().unwrap();
        assert_eq!(first.request(|_| 7), Some(7));
        let (resume, unblock) = mpsc::channel::<()>();
        let started = Instant::now();
        assert_eq!(first.request(move |_| unblock.recv().ok()), None);
        assert!(first.expired());
        assert!(started.elapsed() < Duration::from_secs(1));

        // The first apartment is still blocked when the second one answers.
        let second = probe.worker().unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second.request(|_| 8), Some(8));
        let _ = resume.send(());
    }

    #[test]
    fn fast_protection_and_protection_only_watch_do_not_panic_or_hang() {
        let probe = UiaTargetProbe::for_fixture(0, false);
        // Pre-initialize the worker so we measure the fast-gate budget itself
        // rather than cold UIAutomationCore.dll loading under parallel test load.
        assert!(probe.worker().is_some());
        let started = Instant::now();
        let _verdict = probe.probe_protection_fast();
        assert!(started.elapsed() < Duration::from_millis(250));
        let guard = probe.watch_protection_only(Box::new(|| {}));
        drop(guard);
    }
}
