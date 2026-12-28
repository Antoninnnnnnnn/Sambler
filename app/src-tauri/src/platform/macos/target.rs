//! macOS target field probe (secure event input, Accessibility, frontmost app).
//!
//! Password fields are detected twice:
//! - `IsSecureEventInputEnabled`, which needs no permission at all;
//! - the Accessibility role and subrole of the focused element.
//!
//! Privacy rule: never reads document text (`AXValue`), clipboard contents or
//! window titles. Only inspects the role, subrole, owning window identity and
//! caret geometry of the focused element, and the bundle identifier, name and
//! pid of the application that owns it.

use crate::{
    ports::{
        AppKind, TargetChange, TargetInfo, TargetProbe, TargetToken, TargetVerdict,
        UncertainReason, WatchGuard,
    },
    settings::AppIdentity,
};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::{CFRange, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{self, NonNull},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Longest wait for one Accessibility answer, in seconds.
const AX_MESSAGE_TIMEOUT_S: f32 = 0.2;
/// Longest wait for a whole Accessibility query.
const AX_QUERY_TIMEOUT: Duration = Duration::from_millis(250);
const WATCH_PERIOD: Duration = Duration::from_millis(120);
/// Between takes nothing is sent anywhere: look less often.
const WATCH_IDLE_PERIOD: Duration = Duration::from_millis(500);
/// Sambler's own overlay may hold the focus for a moment while it appears.
const OWN_FOCUS_RECHECKS: usize = 4;
const OWN_FOCUS_RECHECK_DELAY: Duration = Duration::from_millis(50);

const AX_SECURE_TEXT_FIELD: &str = "AXSecureTextField";

// ---------------------------------------------------------------- system calls

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    safe fn IsSecureEventInputEnabled() -> u8;
}

const AX_SUCCESS: i32 = 0;
/// `kAXErrorCannotComplete`: the application did not answer in time.
const AX_CANNOT_COMPLETE: i32 = -25204;
/// `kAXErrorInvalidUIElement`: the element does not exist anymore.
const AX_INVALID_ELEMENT: i32 = -25202;
/// `kAXValueCGRectType`.
const AX_VALUE_CG_RECT: u32 = 3;
/// `kAXValueCFRangeType`.
const AX_VALUE_CF_RANGE: u32 = 4;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    safe fn AXIsProcessTrusted() -> u8;
    safe fn AXUIElementCreateSystemWide() -> Option<NonNull<CFType>>;
    safe fn AXUIElementCreateApplication(pid: i32) -> Option<NonNull<CFType>>;
    fn AXUIElementSetMessagingTimeout(element: &CFType, seconds: f32) -> i32;
    fn AXUIElementGetPid(element: &CFType, pid: *mut i32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: &CFType,
        attribute: &CFString,
        value: *mut *const CFType,
    ) -> i32;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: &CFType,
        attribute: &CFString,
        parameter: &CFType,
        value: *mut *const CFType,
    ) -> i32;
    safe fn AXUIElementGetTypeID() -> usize;
    safe fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: &CFType, kind: u32, out: *mut c_void) -> u8;
    safe fn CFGetTypeID(value: &CFType) -> usize;
}

/// Whether the user granted Sambler the Accessibility permission.
pub(crate) fn accessibility_trusted() -> bool {
    AXIsProcessTrusted() != 0
}

/// Whether some application asked macOS to hide keystrokes from others, as
/// every password field does. Works without the Accessibility permission.
pub(crate) fn secure_input_enabled() -> bool {
    IsSecureEventInputEnabled() != 0
}

// ---------------------------------------------------------------- target token

/// Internal metadata stored inside [`TargetToken`].
pub(crate) struct MacTarget {
    /// Application receiving the keys, see [`focus_owner`].
    pid: i32,
    /// Frontmost application at that time. Another one when the focus is in a
    /// panel that does not activate its own (Spotlight, Raycast).
    front: i32,
    /// Window holding the focused element, when Accessibility reports it.
    window: Option<AxElement>,
    /// The text field itself, when Accessibility reports one.
    field: Option<AxElement>,
    /// Its caret or selection, as an opaque `AXValue`.
    caret: Option<AxElement>,
    /// Set once the person came back for a waiting text: from then on only this
    /// very field will do, up to the last check before writing.
    resumed: AtomicBool,
    /// Set by the first keystroke, which moves the caret.
    writing: AtomicBool,
    write_allowed: OnceLock<Arc<AtomicBool>>,
}

/// Bind the controller's revocable cancel/lock gate to a captured macOS target
/// token so native insertion stops immediately when the take is cancelled or
/// the session locks.
pub(crate) fn bind_write_permission(token: &TargetToken, gate: &Arc<AtomicBool>) {
    if let Some(target) = token.0.downcast_ref::<MacTarget>() {
        let _ = target.write_allowed.set(gate.clone());
    }
}

/// Returns `true` if no write gate has been bound yet, or if the bound gate
/// still permits writing.
pub(crate) fn is_write_allowed(token: &TargetToken) -> bool {
    token
        .0
        .downcast_ref::<MacTarget>()
        .and_then(|target| target.write_allowed.get())
        .is_none_or(|gate| gate.load(Ordering::Acquire))
}

/// Call it right before the first keystroke of a typed text: from then on, a
/// caret that moved is no longer the person's doing.
pub(crate) fn mark_writing(token: &TargetToken) {
    if let Some(target) = token.0.downcast_ref::<MacTarget>() {
        target.writing.store(true, Ordering::Release);
    }
}

/// Cheap check between two batches of typed text: same application in front,
/// and no password field.
pub(crate) fn is_still_in_front(token: &TargetToken) -> bool {
    !secure_input_enabled()
        && token
            .0
            .downcast_ref::<MacTarget>()
            .is_some_and(|target| frontmost_pid() == Some(target.front))
}

// ---------------------------------------------------------------- probe

pub struct MacTargetProbe {
    ax: Arc<AxWorker>,
}

impl MacTargetProbe {
    pub fn new() -> Self {
        Self {
            ax: Arc::new(AxWorker::spawn("sambler-ax-worker")),
        }
    }

    /// Watch for password-field focus when no eligible external target was
    /// captured (`Uncertain` or `Sambler` takes). Calls `on_protected` at most
    /// once; dropping the guard stops the watch.
    pub fn watch_protection_only(&self, on_protected: Box<dyn FnOnce() + Send>) -> WatchGuard {
        let ax = self.ax.clone();
        spawn_protection_watch(WATCH_PERIOD, move || protected_focus(&ax), on_protected)
    }
}

impl MacTargetProbe {
    /// Whether the application says that this element no longer exists. Silence
    /// counts as still there.
    fn is_gone(&self, element: Option<&AxElement>) -> bool {
        element
            .cloned()
            .and_then(|element| self.ax.run(move || element.is_gone()))
            .unwrap_or(false)
    }
}

impl Default for MacTargetProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl TargetProbe for MacTargetProbe {
    fn capture(&self) -> TargetVerdict {
        if secure_input_enabled() {
            return TargetVerdict::Protected;
        }
        let front = frontmost_app();
        if front
            .as_ref()
            .is_some_and(|app| is_own_process(Some(app.pid)))
        {
            return TargetVerdict::Sambler;
        }
        let focus = self.ax.query_focus();
        if focus.protected {
            return TargetVerdict::Protected;
        }
        let Some(front) = front else {
            return TargetVerdict::Uncertain {
                reason: UncertainReason::NoFocusedField,
            };
        };

        // Any other element is accepted: browsers and Electron applications
        // often report no text role at all for perfectly editable fields.
        let owner = focus.owner(front.pid);
        let (app, app_identity) = if owner == front.pid {
            front.identity()
        } else {
            running_app(owner).map_or((AppKind::Other, None), |app| app.identity())
        };
        TargetVerdict::Eligible {
            token: TargetToken(Arc::new(MacTarget {
                pid: owner,
                front: front.pid,
                window: focus.window,
                field: focus.field,
                caret: focus.caret,
                resumed: AtomicBool::new(false),
                writing: AtomicBool::new(false),
                write_allowed: OnceLock::new(),
            })),
            info: TargetInfo {
                app,
                app_identity,
                multiline: Some(true),
            },
        }
    }

    /// Reports [`TargetChange::Protected`] only. Ordinary focus moves are
    /// harmless during a take (`revalidate` decides where text may go) and must
    /// not end the watch: the next field may well be a password.
    fn watch(
        &self,
        _token: &TargetToken,
        on_change: Box<dyn FnOnce(TargetChange) + Send>,
    ) -> WatchGuard {
        self.watch_protection_only(Box::new(move || on_change(TargetChange::Protected)))
    }

    fn revalidate(&self, token: &TargetToken) -> Result<(), TargetChange> {
        let Some(target) = token.0.downcast_ref::<MacTarget>() else {
            return Err(TargetChange::Unknown);
        };
        if secure_input_enabled() {
            return Err(TargetChange::Protected);
        }
        let front = settled_frontmost_pid(frontmost_pid, || {
            thread::sleep(OWN_FOCUS_RECHECK_DELAY);
        });
        let focus = self.ax.query_focus();
        if focus.protected || secure_input_enabled() {
            return Err(TargetChange::Protected);
        }
        match front {
            None => Err(TargetChange::WindowGone),
            // A panel opened over the application, or closed since the capture.
            Some(pid) if focus.owner(pid) != target.pid => Err(TargetChange::FocusMoved),
            Some(_) if window_changed(target.window.as_ref(), focus.window.as_ref()) => {
                Err(TargetChange::FocusMoved)
            }
            Some(_) if target.resumed.load(Ordering::Acquire) => {
                if target.field != focus.field {
                    Err(TargetChange::FocusMoved)
                } else if !target.writing.load(Ordering::Acquire)
                    && (focus.caret.is_none() || target.caret != focus.caret)
                {
                    // The person typed, or pasted the text already.
                    Err(TargetChange::SelectionChanged)
                } else {
                    Ok(())
                }
            }
            // Another field of the same window, unless the application rebuilt
            // the first one. A focus without any known field says nothing.
            Some(_)
                if window_changed(target.field.as_ref(), focus.field.as_ref())
                    && !self.is_gone(target.field.as_ref()) =>
            {
                Err(TargetChange::FocusMoved)
            }
            Some(_) => Ok(()),
        }
    }

    fn landed(&self, written: &TargetToken, chars: usize) -> Option<TargetToken> {
        let TargetVerdict::Eligible { token, .. } = self.capture() else {
            return None;
        };
        let was = written.0.downcast_ref::<MacTarget>()?;
        let now = token.0.downcast_ref::<MacTarget>()?;
        // Counted in UTF-16 units: never fewer than the characters.
        let after = now.caret.as_ref().and_then(caret_position)? >= chars;
        (after && now.field.is_some() && now.field == was.field).then_some(token)
    }

    fn watch_idle(&self, on_protected: Box<dyn FnOnce() + Send>) -> WatchGuard {
        let ax = self.ax.clone();
        spawn_protection_watch(
            WATCH_IDLE_PERIOD,
            move || protected_focus(&ax),
            on_protected,
        )
    }

    fn is_back(&self, original: &TargetToken) -> bool {
        is_still_in_front(original)
    }

    fn resume(&self, original: &TargetToken) -> Result<(), TargetChange> {
        self.revalidate(original)?;
        let Some(target) = original.0.downcast_ref::<MacTarget>() else {
            return Err(TargetChange::Unknown);
        };
        let focus = self.ax.query_focus();
        if focus.protected {
            return Err(TargetChange::Protected);
        }
        if target.field.is_none() || target.field != focus.field {
            return Err(TargetChange::FocusMoved);
        }
        if focus.caret.is_none() || target.caret != focus.caret {
            return Err(TargetChange::SelectionChanged);
        }
        target.resumed.store(true, Ordering::Release);
        Ok(())
    }

    fn knows_field(&self, original: &TargetToken) -> bool {
        original
            .0
            .downcast_ref::<MacTarget>()
            // Without a caret, nothing could tell that the person pasted the
            // text already.
            .is_some_and(|target| target.field.is_some() && target.caret.is_some())
    }
}

/// Only two known and different windows count as a move.
fn window_changed<T: PartialEq>(captured: Option<&T>, current: Option<&T>) -> bool {
    matches!((captured, current), (Some(a), Some(b)) if a != b)
}

/// Whether the focus is on a password field, wherever it is.
fn protected_focus(ax: &AxWorker) -> bool {
    secure_input_enabled() || ax.query_focus().protected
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
        .name("sambler-mac-watch".into())
        .spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                if protected() {
                    if !worker_stop.load(Ordering::Acquire) {
                        on_protected();
                    }
                    return;
                }
                thread::park_timeout(period);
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

// ---------------------------------------------------------------- frontmost application

struct FrontApp {
    pid: i32,
    bundle_id: Option<String>,
    name: Option<String>,
}

impl FrontApp {
    fn identity(&self) -> (AppKind, Option<AppIdentity>) {
        let (bundle_id, name) = (self.bundle_id.as_deref(), self.name.as_deref());
        if bundle_id.is_none() && name.is_none() {
            return (AppKind::Other, None);
        }
        let (kind, identity) = classify_macos_app(bundle_id, name);
        (kind, Some(identity))
    }
}

fn describe(app: &NSRunningApplication) -> Option<FrontApp> {
    let text = |value: String| Some(value.trim().to_owned()).filter(|v| !v.is_empty());
    Some(FrontApp {
        pid: Some(app.processIdentifier()).filter(|&pid| pid > 0)?,
        bundle_id: app.bundleIdentifier().and_then(|id| text(id.to_string())),
        name: app.localizedName().and_then(|name| text(name.to_string())),
    })
}

fn frontmost_app() -> Option<FrontApp> {
    autoreleasepool(|_| describe(&*NSWorkspace::sharedWorkspace().frontmostApplication()?))
}

/// The application with this pid, if it is one that shows windows: the helpers
/// rendering web pages for a browser are not.
fn running_app(pid: i32) -> Option<FrontApp> {
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
        if app.activationPolicy() == NSApplicationActivationPolicy::Prohibited {
            return None;
        }
        describe(&app)
    })
}

/// Pid of the application that receives the keys. It is the frontmost one unless
/// the focused element belongs to another real application: a panel such as
/// Spotlight takes the focus without activating its application. Sambler's own
/// bar does not count, it may hold the focus for a moment.
fn focus_owner(front: i32, focused: Option<i32>, is_app: impl FnOnce(i32) -> bool) -> i32 {
    focused
        .filter(|&pid| pid > 0 && pid != front && !is_own_process(Some(pid)))
        .filter(|&pid| is_app(pid))
        .unwrap_or(front)
}

fn frontmost_pid() -> Option<i32> {
    autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        Some(app.processIdentifier()).filter(|&pid| pid > 0)
    })
}

fn is_own_process(pid: Option<i32>) -> bool {
    pid.and_then(|pid| u32::try_from(pid).ok()) == Some(std::process::id())
}

/// Frontmost application, giving Sambler's own windows time to step back.
fn settled_frontmost_pid(
    mut front: impl FnMut() -> Option<i32>,
    mut pause: impl FnMut(),
) -> Option<i32> {
    let mut pid = front();
    for _ in 0..OWN_FOCUS_RECHECKS {
        if !is_own_process(pid) {
            break;
        }
        pause();
        pid = front();
    }
    pid
}

// ---------------------------------------------------------------- Accessibility

/// An `AXUIElement`, or an `AXValue` only compared. Equality is identity of the
/// on-screen element, or equality of the value.
#[derive(Clone, PartialEq)]
struct AxElement(CFRetained<CFType>);

// SAFETY: an `AXUIElement` is an immutable (pid, identifier) pair; retaining,
// comparing and messaging it is allowed from any thread.
unsafe impl Send for AxElement {}
// SAFETY: see above.
unsafe impl Sync for AxElement {}

/// The application did not answer in time: asking more would only wait more.
struct Unresponsive;

impl AxElement {
    /// Wrap a `Create`d element and bound its answers.
    fn created(raw: Option<NonNull<CFType>>) -> Option<Self> {
        // SAFETY: the caller passes the +1 result of an `AXUIElementCreate*`.
        let element = unsafe { CFRetained::from_raw(raw?) };
        // SAFETY: `element` is a valid `AXUIElement`.
        unsafe { AXUIElementSetMessagingTimeout(&element, AX_MESSAGE_TIMEOUT_S) };
        Some(Self(element))
    }

    fn attribute(&self, name: &'static str) -> Result<Option<CFRetained<CFType>>, Unresponsive> {
        let name = CFString::from_static_str(name);
        let mut value = ptr::null();
        // SAFETY: valid element and name; `value` receives a +1 reference.
        let status = unsafe { AXUIElementCopyAttributeValue(&self.0, &name, &mut value) };
        copied_value(status, value)
    }

    fn is_gone(&self) -> bool {
        let name = CFString::from_static_str("AXRole");
        let mut value = ptr::null();
        // SAFETY: valid element and name; `value` receives a +1 reference.
        let status = unsafe { AXUIElementCopyAttributeValue(&self.0, &name, &mut value) };
        // Takes ownership of the value, if any, to release it.
        let _ = copied_value(status, value);
        status == AX_INVALID_ELEMENT
    }

    fn element(&self, name: &'static str) -> Result<Option<Self>, Unresponsive> {
        Ok(self
            .attribute(name)?
            .filter(|value| CFGetTypeID(value) == AXUIElementGetTypeID())
            .map(|value| {
                // SAFETY: just checked to be an `AXUIElement`. The timeout of
                // the element it came from is not inherited.
                unsafe { AXUIElementSetMessagingTimeout(&value, AX_MESSAGE_TIMEOUT_S) };
                Self(value)
            }))
    }

    fn string(&self, name: &'static str) -> Result<Option<String>, Unresponsive> {
        Ok(self
            .attribute(name)?
            .and_then(|value| value.downcast_ref::<CFString>().map(CFString::to_string)))
    }

    /// Process this element belongs to. Known locally: asks nobody.
    fn pid(&self) -> Option<i32> {
        let mut pid = 0;
        // SAFETY: a valid `AXUIElement`; `pid` receives a `pid_t`.
        let status = unsafe { AXUIElementGetPid(&self.0, &raw mut pid) };
        (status == AX_SUCCESS && pid > 0).then_some(pid)
    }

    /// The element with the keyboard focus.
    fn focused() -> Result<Option<Self>, Unresponsive> {
        const FOCUSED: &str = "AXFocusedUIElement";
        // The system-wide element also sees panels of background applications
        // (Spotlight); some applications only answer when asked directly.
        if let Some(system) = Self::created(AXUIElementCreateSystemWide())
            && let Ok(Some(element)) = system.element(FOCUSED)
        {
            return Ok(Some(element));
        }
        match frontmost_pid().filter(|&pid| !is_own_process(Some(pid))) {
            Some(pid) => match Self::created(AXUIElementCreateApplication(pid)) {
                Some(app) => app.element(FOCUSED),
                None => Ok(None),
            },
            None => Ok(None),
        }
    }
}

fn copied_value(
    status: i32,
    value: *const CFType,
) -> Result<Option<CFRetained<CFType>>, Unresponsive> {
    match status {
        AX_SUCCESS => Ok(NonNull::new(value.cast_mut())
            // SAFETY: on success the caller owns the returned reference.
            .map(|value| unsafe { CFRetained::from_raw(value) })),
        AX_CANNOT_COMPLETE => Err(Unresponsive),
        _ => Ok(None),
    }
}

/// What Accessibility knows about the focus; everything unknown by default.
#[derive(Default)]
struct AxFocus {
    protected: bool,
    /// Process of the focused element.
    pid: Option<i32>,
    window: Option<AxElement>,
    field: Option<AxElement>,
    caret: Option<AxElement>,
}

impl AxFocus {
    fn owner(&self, front: i32) -> i32 {
        focus_owner(front, self.pid, |pid| running_app(pid).is_some())
    }

    fn query() -> Self {
        let mut focus = Self::default();
        if accessibility_trusted() {
            // An unresponsive application keeps what was learned so far.
            let _ = focus.fill();
        }
        focus
    }

    fn fill(&mut self) -> Result<(), Unresponsive> {
        let Some(element) = AxElement::focused()? else {
            return Ok(());
        };
        self.pid = element.pid();
        let subrole = element.string("AXSubrole")?;
        self.protected = is_secure_role(subrole.as_deref());
        if self.protected {
            return Ok(());
        }
        let role = element.string("AXRole")?;
        self.protected = is_secure_role(role.as_deref());
        if !self.protected {
            self.window = element.element("AXWindow")?;
            // A page or a group may hold several fields: it identifies none.
            if is_text_role(role.as_deref()) {
                // A position, never the text around it.
                let caret = element.attribute("AXSelectedTextRange");
                self.field = Some(element);
                self.caret = caret?.map(AxElement);
            }
        }
        Ok(())
    }
}

fn is_secure_role(role: Option<&str>) -> bool {
    role == Some(AX_SECURE_TEXT_FIELD)
}

fn is_text_role(role: Option<&str>) -> bool {
    matches!(role, Some("AXTextField" | "AXTextArea" | "AXComboBox"))
}

type AxJob = Box<dyn FnOnce() + Send>;

/// Dedicated thread for Accessibility calls, so that an application that does
/// not answer never blocks the caller for long.
struct AxWorker {
    jobs: Option<mpsc::SyncSender<AxJob>>,
}

impl AxWorker {
    fn spawn(name: &str) -> Self {
        let (jobs, received) = mpsc::sync_channel::<AxJob>(4);
        let spawned = thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(job) = received.recv() {
                autoreleasepool(|_| {
                    let _ = catch_unwind(AssertUnwindSafe(job));
                });
            }
        });
        Self {
            jobs: spawned.is_ok().then_some(jobs),
        }
    }

    /// `None` when the answer is late or the worker is saturated: a stale
    /// answer is never reused.
    fn run<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let deadline = Instant::now() + AX_QUERY_TIMEOUT;
        let (reply, answer) = mpsc::sync_channel(1);
        self.jobs
            .as_ref()?
            .try_send(Box::new(move || {
                // Skip the questions nobody waits for anymore.
                if Instant::now() < deadline {
                    let _ = reply.try_send(job());
                }
            }))
            .ok()?;
        answer.recv_timeout(AX_QUERY_TIMEOUT).ok()
    }

    fn query_focus(&self) -> AxFocus {
        self.run(AxFocus::query).unwrap_or_default()
    }
}

/// Screen rectangle `(x, y, width, height)` of the caret or selection, in
/// Quartz points from the top left of the main display. `None` when the focused
/// application does not say, or takes too long. May wait for
/// [`AX_QUERY_TIMEOUT`]: never call it on the main thread.
pub(crate) fn focused_caret_rect() -> Option<(f64, f64, f64, f64)> {
    // A thread of its own: a slow caret never delays password detection.
    static CARET: LazyLock<AxWorker> = LazyLock::new(|| AxWorker::spawn("sambler-ax-caret"));
    // Asking about our own window would wait for our own main thread.
    if !accessibility_trusted() || is_own_process(frontmost_pid()) {
        return None;
    }
    CARET.run(query_caret_rect).flatten()
}

fn query_caret_rect() -> Option<(f64, f64, f64, f64)> {
    let element = AxElement::focused().ok()??;
    let range = element.attribute("AXSelectedTextRange").ok()??;
    let name = CFString::from_static_str("AXBoundsForRange");
    let mut value = ptr::null();
    // SAFETY: valid element, name and parameter; `value` receives a +1 reference.
    let status = unsafe {
        AXUIElementCopyParameterizedAttributeValue(&element.0, &name, &range, &mut value)
    };
    let bounds = copied_value(status, value).ok()??;
    if CFGetTypeID(&bounds) != AXValueGetTypeID() {
        return None;
    }
    let mut rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
    // SAFETY: `bounds` is an `AXValue`, and `rect` is what this type fills in.
    let known = unsafe { AXValueGetValue(&bounds, AX_VALUE_CG_RECT, (&raw mut rect).cast()) } != 0;
    known.then(|| usable_rect(rect)).flatten()
}

/// Where an `AXSelectedTextRange` ends, unless something is selected.
fn caret_position(range: &AxElement) -> Option<usize> {
    if CFGetTypeID(&range.0) != AXValueGetTypeID() {
        return None;
    }
    let mut caret = CFRange {
        location: 0,
        length: 0,
    };
    // SAFETY: `range` is an `AXValue`, and `caret` is what this type fills in.
    let known =
        unsafe { AXValueGetValue(&range.0, AX_VALUE_CF_RANGE, (&raw mut caret).cast()) } != 0;
    (known && caret.length == 0)
        .then(|| usize::try_from(caret.location).ok())
        .flatten()
}

/// A caret may have no width, but applications without a real answer send an
/// empty or infinite rectangle.
fn usable_rect(rect: CGRect) -> Option<(f64, f64, f64, f64)> {
    let (x, y) = (rect.origin.x, rect.origin.y);
    let (width, height) = (rect.size.width, rect.size.height);
    let finite = [x, y, width, height].iter().all(|v| v.is_finite());
    (finite && width >= 0.0 && height > 0.0).then_some((x, y, width, height))
}

// ---------------------------------------------------------------- application identity

/// Family and stable identity of an application. Identifiers match those of
/// Windows and Linux for applications that exist there too.
pub(crate) fn classify_macos_app(
    bundle_id: Option<&str>,
    localized_name: Option<&str>,
) -> (AppKind, AppIdentity) {
    let bundle = bundle_id.unwrap_or_default().trim().to_ascii_lowercase();
    let localized = localized_name.unwrap_or_default().trim();

    let (kind, id, name) = match bundle.as_str() {
        // Browsers
        "com.apple.safari" => (AppKind::Other, "safari", "Safari"),
        "com.apple.safaritechnologypreview" => (
            AppKind::Other,
            "safari-preview",
            "Safari Technology Preview",
        ),
        "com.google.chrome"
        | "com.google.chrome.beta"
        | "com.google.chrome.dev"
        | "com.google.chrome.canary" => (AppKind::Chrome, "chrome", "Chrome"),
        "org.chromium.chromium" => (AppKind::Chrome, "chromium", "Chromium"),
        "com.microsoft.edgemac"
        | "com.microsoft.edgemac.beta"
        | "com.microsoft.edgemac.dev"
        | "com.microsoft.edgemac.canary" => (AppKind::Edge, "msedge", "Edge"),
        "com.brave.browser" | "com.brave.browser.beta" | "com.brave.browser.nightly" => {
            (AppKind::Chrome, "brave", "Brave")
        }
        "company.thebrowser.browser" => (AppKind::Chrome, "arc", "Arc"),
        "company.thebrowser.dia" => (AppKind::Chrome, "dia", "Dia"),
        "com.vivaldi.vivaldi" => (AppKind::Chrome, "vivaldi", "Vivaldi"),
        "com.operasoftware.opera" => (AppKind::Chrome, "opera", "Opera"),
        "org.mozilla.firefox" | "org.mozilla.firefoxdeveloperedition" | "org.mozilla.nightly" => {
            (AppKind::Other, "firefox", "Firefox")
        }
        "org.mozilla.librewolf" | "io.gitlab.librewolf-community" => {
            (AppKind::Other, "librewolf", "LibreWolf")
        }
        "app.zen-browser.zen" => (AppKind::Other, "zen", "Zen Browser"),

        // Editors & IDEs
        "com.microsoft.vscode" | "com.microsoft.vscodeinsiders" => {
            (AppKind::VsCode, "code", "Visual Studio Code")
        }
        "com.vscodium" => (AppKind::VsCode, "vscodium", "VSCodium"),
        "com.todesktop.230313mzl4w4u92" => (AppKind::VsCode, "cursor", "Cursor"),
        "com.exafunction.windsurf" => (AppKind::VsCode, "windsurf", "Windsurf"),
        "dev.zed.zed" | "dev.zed.zed-preview" => (AppKind::VsCode, "zed", "Zed"),
        "com.apple.dt.xcode" => (AppKind::Other, "xcode", "Xcode"),
        "com.sublimetext.3" | "com.sublimetext.4" => {
            (AppKind::Other, "sublime_text", "Sublime Text")
        }
        "com.apple.textedit" => (AppKind::Other, "textedit", "TextEdit"),

        // Office, mail, notes & chat
        "com.microsoft.word" => (AppKind::Word, "winword", "Word"),
        "com.microsoft.outlook" => (AppKind::Outlook, "outlook", "Outlook"),
        "com.microsoft.excel" => (AppKind::Other, "excel", "Excel"),
        "com.microsoft.powerpoint" => (AppKind::Other, "powerpnt", "PowerPoint"),
        "com.microsoft.onenote.mac" => (AppKind::Other, "onenote", "OneNote"),
        "com.microsoft.teams" | "com.microsoft.teams2" => (AppKind::Other, "teams", "Teams"),
        "com.apple.iwork.pages" => (AppKind::Other, "pages", "Pages"),
        "com.apple.iwork.numbers" => (AppKind::Other, "numbers", "Numbers"),
        "com.apple.iwork.keynote" => (AppKind::Other, "keynote", "Keynote"),
        "org.libreoffice.script" => (AppKind::Other, "libreoffice", "LibreOffice"),
        "com.apple.notes" => (AppKind::Other, "notes", "Notes"),
        "com.apple.mail" => (AppKind::Other, "mail", "Mail"),
        "com.apple.mobilesms" => (AppKind::Other, "messages", "Messages"),
        "org.mozilla.thunderbird" => (AppKind::Other, "thunderbird", "Thunderbird"),
        "md.obsidian" => (AppKind::Other, "obsidian", "Obsidian"),
        "notion.id" => (AppKind::Other, "notion", "Notion"),
        "com.tinyspeck.slackmacgap" => (AppKind::Other, "slack", "Slack"),
        "com.hnc.discord" | "com.hnc.discordptb" | "com.hnc.discordcanary" => {
            (AppKind::Other, "discord", "Discord")
        }
        "net.whatsapp.whatsapp" => (AppKind::Other, "whatsapp", "WhatsApp"),
        "ru.keepcoder.telegram" | "com.tdesktop.telegram" => {
            (AppKind::Other, "telegram", "Telegram")
        }
        "org.whispersystems.signal-desktop" => (AppKind::Other, "signal", "Signal"),

        // Terminals
        "com.apple.terminal" => (AppKind::Other, "terminal", "Terminal"),
        "com.googlecode.iterm2" => (AppKind::Other, "iterm2", "iTerm2"),
        "dev.warp.warp-stable" | "dev.warp.warp-preview" => (AppKind::Other, "warp", "Warp"),
        "org.alacritty" | "io.alacritty" => (AppKind::Other, "alacritty", "Alacritty"),
        "net.kovidgoyal.kitty" => (AppKind::Other, "kitty", "Kitty"),
        "com.mitchellh.ghostty" => (AppKind::Other, "ghostty", "Ghostty"),
        "com.github.wez.wezterm" => (AppKind::Other, "wezterm", "WezTerm"),

        _ => {
            let id = match bundle.as_str() {
                "" => localized.to_lowercase(),
                bundle => bundle.to_owned(),
            };
            let name = match localized {
                "" => id.rsplit('.').next().unwrap_or(&id).to_owned(),
                name => name.to_owned(),
            };
            return (AppKind::Other, AppIdentity { id, name });
        }
    };
    (
        kind,
        AppIdentity {
            id: id.to_owned(),
            name: name.to_owned(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn token(pid: i32) -> TargetToken {
        TargetToken(Arc::new(MacTarget {
            pid,
            front: pid,
            window: None,
            field: None,
            caret: None,
            resumed: AtomicBool::new(false),
            writing: AtomicBool::new(false),
            write_allowed: OnceLock::new(),
        }))
    }

    #[test]
    fn known_apps_have_shared_identities() {
        for (bundle, kind, id, name) in [
            ("com.google.Chrome", AppKind::Chrome, "chrome", "Chrome"),
            ("com.apple.Safari", AppKind::Other, "safari", "Safari"),
            ("com.microsoft.edgemac", AppKind::Edge, "msedge", "Edge"),
            ("org.mozilla.firefox", AppKind::Other, "firefox", "Firefox"),
            ("company.thebrowser.Browser", AppKind::Chrome, "arc", "Arc"),
            ("com.brave.Browser", AppKind::Chrome, "brave", "Brave"),
            (
                "com.microsoft.VSCode",
                AppKind::VsCode,
                "code",
                "Visual Studio Code",
            ),
            (
                "com.todesktop.230313mzl4w4u92",
                AppKind::VsCode,
                "cursor",
                "Cursor",
            ),
            ("com.microsoft.Word", AppKind::Word, "winword", "Word"),
            (
                "com.microsoft.Outlook",
                AppKind::Outlook,
                "outlook",
                "Outlook",
            ),
            ("com.apple.Notes", AppKind::Other, "notes", "Notes"),
            ("com.apple.mail", AppKind::Other, "mail", "Mail"),
            ("com.apple.Terminal", AppKind::Other, "terminal", "Terminal"),
            ("com.googlecode.iterm2", AppKind::Other, "iterm2", "iTerm2"),
            ("dev.warp.Warp-Stable", AppKind::Other, "warp", "Warp"),
            ("net.kovidgoyal.kitty", AppKind::Other, "kitty", "Kitty"),
            (
                "com.mitchellh.ghostty",
                AppKind::Other,
                "ghostty",
                "Ghostty",
            ),
            (
                "com.github.wez.wezterm",
                AppKind::Other,
                "wezterm",
                "WezTerm",
            ),
        ] {
            // The localized name never changes the identity of a known app.
            let (found, identity) = classify_macos_app(Some(bundle), Some("Autre nom"));
            assert_eq!(found, kind, "{bundle}");
            assert_eq!((identity.id.as_str(), identity.name.as_str()), (id, name));
        }
    }

    #[test]
    fn unknown_apps_keep_their_own_identity() {
        let identity = |bundle, name| {
            let (kind, app) = classify_macos_app(bundle, name);
            assert_eq!(kind, AppKind::Other);
            (app.id, app.name)
        };
        let pair = |id: &str, name: &str| (id.to_owned(), name.to_owned());
        assert_eq!(
            identity(Some("com.Example.Writer"), Some(" Mon Éditeur ")),
            pair("com.example.writer", "Mon Éditeur")
        );
        assert_eq!(
            identity(Some("com.example.Writer"), None),
            pair("com.example.writer", "writer")
        );
        assert_eq!(identity(None, Some("Outil")), pair("outil", "Outil"));
    }

    #[test]
    fn writing_follows_the_bound_gate() {
        let token = token(1);
        assert!(is_write_allowed(&token));
        let gate = Arc::new(AtomicBool::new(true));
        bind_write_permission(&token, &gate);
        assert!(is_write_allowed(&token));
        gate.store(false, Ordering::Release);
        assert!(!is_write_allowed(&token));
        // The first gate stays: a later one cannot reopen the target.
        bind_write_permission(&token, &Arc::new(AtomicBool::new(true)));
        assert!(!is_write_allowed(&token));
    }

    #[test]
    fn foreign_tokens_are_never_validated() {
        let foreign = TargetToken(Arc::new(()));
        bind_write_permission(&foreign, &Arc::new(AtomicBool::new(false)));
        assert!(is_write_allowed(&foreign));
        assert!(!is_still_in_front(&foreign));
        assert_eq!(
            MacTargetProbe::new().revalidate(&foreign),
            Err(TargetChange::Unknown)
        );
        // No process has this pid, so it can never be in front.
        assert!(MacTargetProbe::new().revalidate(&token(i32::MAX)).is_err());
    }

    #[test]
    fn a_panel_over_the_frontmost_application_owns_the_focus() {
        let own = i32::try_from(std::process::id()).unwrap();
        let (safari, spotlight) = (own + 1, own + 2);
        let app = |_: i32| true;
        assert_eq!(focus_owner(safari, Some(spotlight), app), spotlight);
        // The same application, an unknown focus, or Sambler's own bar.
        for focused in [Some(safari), None, Some(own), Some(0), Some(-1)] {
            let unasked = |_: i32| -> bool { panic!("nothing to look up") };
            assert_eq!(focus_owner(safari, focused, unasked), safari);
        }
        // The process rendering a web page is not the application.
        assert_eq!(focus_owner(safari, Some(spotlight), |_| false), safari);
        // No process has this pid.
        assert!(running_app(i32::MAX).is_none());
    }

    #[test]
    fn only_known_and_different_windows_are_a_move() {
        assert!(!window_changed::<u8>(None, None));
        assert!(!window_changed(Some(&1), None));
        assert!(!window_changed(None, Some(&1)));
        assert!(!window_changed(Some(&1), Some(&1)));
        assert!(window_changed(Some(&1), Some(&2)));
    }

    #[test]
    fn only_secure_fields_are_protected() {
        assert!(is_secure_role(Some("AXSecureTextField")));
        for role in [None, Some("AXTextField"), Some("AXWebArea"), Some("")] {
            assert!(!is_secure_role(role));
        }
    }

    #[test]
    fn own_windows_get_time_to_step_back() {
        let own = i32::try_from(std::process::id()).unwrap();
        let mut answers = [Some(own), Some(own), Some(7)].into_iter();
        let mut pauses = 0;
        let pid = settled_frontmost_pid(|| answers.next().flatten(), || pauses += 1);
        assert_eq!((pid, pauses), (Some(7), 2));
        // Bounded when Sambler really is in front.
        let mut pauses = 0;
        assert_eq!(
            settled_frontmost_pid(|| Some(own), || pauses += 1),
            Some(own)
        );
        assert_eq!(pauses, OWN_FOCUS_RECHECKS);
    }

    #[test]
    fn the_watch_waits_for_a_password_field_and_fires_once() {
        let polls = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let seen = polls.clone();
        let _guard = spawn_protection_watch(
            Duration::from_millis(1),
            move || seen.fetch_add(1, Ordering::Relaxed) >= 3,
            Box::new(move || tx.send(()).unwrap()),
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(()));
        assert!(polls.load(Ordering::Relaxed) >= 4);
        // The callback is consumed: the channel is now closed, not pending.
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_dropped_watch_never_fires() {
        let (tx, rx) = mpsc::channel();
        let armed = Arc::new(AtomicBool::new(false));
        let watched = armed.clone();
        let guard = spawn_protection_watch(
            Duration::from_millis(1),
            move || watched.load(Ordering::Acquire),
            Box::new(move || tx.send(()).unwrap()),
        );
        drop(guard);
        armed.store(true, Ordering::Release);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_stuck_application_does_not_block_the_caller() {
        let worker = AxWorker::spawn("sambler-ax-test");
        assert_eq!(worker.run(|| 1), Some(1));
        let started = Instant::now();
        let (release, stuck) = mpsc::channel::<()>();
        assert_eq!(worker.run(move || stuck.recv().is_ok()), None);
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(release);
        assert_eq!(worker.run(|| panic!("job")), None::<()>);
        assert_eq!(worker.run(|| 2), Some(2));
    }

    #[test]
    fn meaningless_caret_bounds_are_ignored() {
        let rect = |x, y, w, h| CGRect::new(CGPoint::new(x, y), CGSize::new(w, h));
        assert_eq!(
            usable_rect(rect(-10.0, 20.0, 0.0, 18.0)),
            Some((-10.0, 20.0, 0.0, 18.0))
        );
        assert_eq!(usable_rect(rect(0.0, 0.0, 0.0, 0.0)), None);
        assert_eq!(usable_rect(rect(f64::INFINITY, 0.0, 1.0, 1.0)), None);
        assert_eq!(usable_rect(rect(0.0, 0.0, f64::NAN, 1.0)), None);
    }
}
