use crate::ports::{Clipboard, ClipboardError};
use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{
        CloseHandle, ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM,
        LRESULT, SetLastError, WPARAM,
    },
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
            GetClipboardOwner, GetClipboardSequenceNumber, GetOpenClipboardWindow, OpenClipboard,
            RegisterClipboardFormatW, SetClipboardData,
        },
        LibraryLoader::GetModuleHandleW,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{
            CF_BITMAP, CF_DIB, CF_DIBV5, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT,
            CF_ENHMETAFILE, CF_LOCALE, CF_METAFILEPICT, CF_OEMTEXT, CF_OWNERDISPLAY, CF_PALETTE,
            CF_PRIVATEFIRST, CF_PRIVATELAST, CF_TEXT, CF_UNICODETEXT,
        },
        Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent},
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
        GetWindowLongPtrW, GetWindowThreadProcessId, MSG, MsgWaitForMultipleObjects, PM_NOREMOVE,
        PM_REMOVE, PeekMessageW, QS_ALLINPUT, QS_SENDMESSAGE, RegisterClassW, SetWindowLongPtrW,
        WINDOW_EX_STYLE, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS, WM_RENDERFORMAT, WNDCLASSW,
        WS_POPUP,
    },
};
use windows::core::{PCWSTR, w};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub struct WinClipboard;

impl WinClipboard {
    pub fn new() -> Self {
        Self
    }
}

struct Owner(HWND);
impl Owner {
    fn new() -> Result<Self, ClipboardError> {
        // Opening with a null HWND leaves EmptyClipboard without an owner,
        // in which case SetClipboardData cannot transfer the memory.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .map(Self)
        .map_err(|_| ClipboardError::Other)
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Opening;
impl Opening {
    fn new(owner: &Owner) -> Result<Self, ClipboardError> {
        Self::new_hwnd(owner.0)
    }

    fn new_hwnd(hwnd: HWND) -> Result<Self, ClipboardError> {
        for attempt in 0..8 {
            if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
                return Ok(Self);
            }
            if attempt < 7 {
                thread::sleep(Duration::from_millis(10));
            }
        }
        Err(ClipboardError::Busy)
    }

    fn close(self) -> Result<(), ClipboardError> {
        unsafe { CloseClipboard() }.map_err(|_| ClipboardError::Other)?;
        std::mem::forget(self);
        Ok(())
    }
}
impl Drop for Opening {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

struct GlobalBlock {
    handle: Option<HGLOBAL>,
    len: usize,
    plaintext: bool,
}

// HGLOBAL handles returned by GlobalAlloc are process-global Win32 memory
// objects; transferring sole ownership across threads is safe.
unsafe impl Send for GlobalBlock {}

impl GlobalBlock {
    fn new<T: Copy>(data: &[T], plaintext: bool) -> Result<Self, ClipboardError> {
        let len = std::mem::size_of_val(data);
        let handle =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, len) }.map_err(|_| ClipboardError::Other)?;
        let block = Self {
            handle: Some(handle),
            len,
            plaintext,
        };
        unsafe {
            let dest = GlobalLock(handle);
            if dest.is_null() {
                return Err(ClipboardError::Other);
            }
            // GlobalAlloc returns suitably aligned memory; copy only initialized bytes.
            dest.cast::<T>()
                .copy_from_nonoverlapping(data.as_ptr(), data.len());
            SetLastError(ERROR_SUCCESS);
            // False with ERROR_SUCCESS means the lock count reached zero normally.
            if GlobalUnlock(handle).is_err() && GetLastError() != ERROR_SUCCESS {
                return Err(ClipboardError::Other);
            }
        }
        Ok(block)
    }

    fn transfer(&mut self, format: u32) -> Result<(), ClipboardError> {
        let handle = self.handle.as_ref().ok_or(ClipboardError::Other)?;
        unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) }
            .map_err(|_| ClipboardError::Other)?;
        self.handle = None; // Windows owns the allocation after success.
        Ok(())
    }
}

impl Drop for GlobalBlock {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            unsafe {
                if self.plaintext {
                    let ptr = GlobalLock(handle).cast::<u8>();
                    if !ptr.is_null() {
                        std::slice::from_raw_parts_mut(ptr, self.len).zeroize();
                        let _ = GlobalUnlock(handle);
                    }
                }
                let _ = GlobalFree(Some(handle));
            }
        }
    }
}

fn privacy_format_ids() -> Result<[u32; 3], ClipboardError> {
    static IDS: OnceLock<[u32; 3]> = OnceLock::new();
    if let Some(&ids) = IDS.get() {
        return Ok(ids);
    }
    let a = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    let b = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
    let c = unsafe { RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")) };
    if a == 0 || b == 0 || c == 0 {
        return Err(ClipboardError::ExclusionFailed);
    }
    let ids = [a, b, c];
    let _ = IDS.set(ids);
    Ok(ids)
}

fn make_privacy_blocks() -> Result<[(u32, GlobalBlock); 3], ClipboardError> {
    let [a, b, c] = privacy_format_ids()?;
    Ok([
        (a, GlobalBlock::new(&[0u32], false)?),
        (b, GlobalBlock::new(&[0u32], false)?),
        (c, GlobalBlock::new(&[0u32], false)?),
    ])
}

struct PrivateText {
    privacy: [(u32, GlobalBlock); 3],
    text: GlobalBlock,
}

impl PrivateText {
    fn new(terminated_utf16: &[u16]) -> Result<Self, ClipboardError> {
        Ok(Self {
            privacy: make_privacy_blocks()?,
            text: GlobalBlock::new(terminated_utf16, true)?,
        })
    }

    fn publish(&mut self, _opening: &Opening) -> Result<(), ClipboardError> {
        for (format, block) in &mut self.privacy {
            block
                .transfer(*format)
                .map_err(|_| ClipboardError::ExclusionFailed)?;
        }
        self.text.transfer(u32::from(CF_UNICODETEXT.0))
    }
}

impl Clipboard for WinClipboard {
    fn copy_private(&self, text: &str) -> Result<(), ClipboardError> {
        self.copy_private_while(text, &AtomicBool::new(true))
    }

    fn copy_private_while(&self, text: &str, live: &AtomicBool) -> Result<(), ClipboardError> {
        if text.contains('\0') {
            return Err(ClipboardError::Other);
        }
        let utf16 = Zeroizing::new(text.encode_utf16().chain([0]).collect::<Vec<_>>());
        let mut contents = PrivateText::new(&utf16)?;
        let owner = Owner::new()?;
        let opening = Opening::new(&owner)?;
        if !live.load(Ordering::Acquire) {
            return Err(ClipboardError::Other);
        }
        // Cancel any pending deferred paste restoration so it cannot overwrite
        // this explicit user copy later. Only once the clipboard is open: a busy
        // one must not cost the user their saved content.
        cancel_pending_restore();
        unsafe { EmptyClipboard() }.map_err(|_| ClipboardError::Other)?;
        if !live.load(Ordering::Acquire) {
            return Err(ClipboardError::Other);
        }
        contents.publish(&opening)?;
        opening.close()
    }
}

const MAX_SNAPSHOT_BYTES: usize = 96 * 1024 * 1024;
/// Longest wait for a target busy enough to read its paste late. Restoring
/// earlier would paste the user's previous clipboard instead of the dictation.
const RENDER_WAIT_MAX: Duration = Duration::from_millis(1400);
const STAGE_WAIT_MAX: Duration = Duration::from_secs(2);
const REPLY_WAIT_MAX: Duration = Duration::from_millis(500);
/// When someone else read the text (clipboard manager, or a reader that cannot
/// be identified), Windows says nothing more about the target's own read: keep
/// the text available for as long as a slow target may need.
const UNCONFIRMED_READER_WAIT: Duration = Duration::from_millis(1400);
const RENDER_SAFETY_MARGIN: Duration = Duration::from_millis(45);
const RENDER_EXTRA_OPEN_WAIT: Duration = Duration::from_millis(150);
const RESTORE_RETRY_MIN: Duration = Duration::from_millis(50);
const RESTORE_RETRY_MAX: Duration = Duration::from_secs(1);
const READER_QUIET: Duration = Duration::from_millis(40);
const READER_POLL: Duration = Duration::from_millis(8);

struct Snapshot {
    formats: Vec<(u32, GlobalBlock)>,
    sequence: u32,
}

fn is_gdi_handle_format(format: u32) -> bool {
    [
        CF_BITMAP,
        CF_PALETTE,
        CF_ENHMETAFILE,
        CF_METAFILEPICT,
        CF_DSPBITMAP,
        CF_DSPENHMETAFILE,
        CF_DSPMETAFILEPICT,
    ]
    .iter()
    .any(|f| format == u32::from(f.0))
}

fn is_owner_private_format(format: u32) -> bool {
    format == u32::from(CF_OWNERDISPLAY.0)
        || (u32::from(CF_PRIVATEFIRST.0)..=u32::from(CF_PRIVATELAST.0)).contains(&format)
}

fn is_synthesized_text_format(format: u32) -> bool {
    format == u32::from(CF_TEXT.0)
        || format == u32::from(CF_OEMTEXT.0)
        || format == u32::from(CF_LOCALE.0)
}

fn is_dib_format(format: u32) -> bool {
    format == u32::from(CF_DIB.0) || format == u32::from(CF_DIBV5.0)
}

impl Snapshot {
    fn read(_opening: &Opening) -> Result<Self, ClipboardError> {
        let mut ids = Vec::new();
        let mut format = 0;
        loop {
            unsafe { SetLastError(ERROR_SUCCESS) };
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                if unsafe { GetLastError() } != ERROR_SUCCESS {
                    return Err(ClipboardError::Other);
                }
                break;
            }
            ids.push(format);
        }

        let has_unicode = ids.contains(&u32::from(CF_UNICODETEXT.0));
        let privacy_ids = privacy_format_ids().ok();
        let mut saved_dib = false;
        let mut remaining = MAX_SNAPSHOT_BYTES;
        let mut formats = Vec::with_capacity(ids.len());
        let mut left_out = false;

        for format in ids {
            if is_gdi_handle_format(format) {
                // These contain GDI handles, including the nested handle in
                // METAFILEPICT. A byte copy cannot preserve their lifetime.
                left_out = true;
                continue;
            }
            if is_owner_private_format(format) {
                // Owner-display and private formats depend on the original
                // clipboard owner; skip gracefully rather than breaking dictation.
                left_out = true;
                continue;
            }
            if has_unicode && is_synthesized_text_format(format) {
                // Windows auto-synthesizes CF_TEXT, CF_OEMTEXT, CF_LOCALE from CF_UNICODETEXT.
                continue;
            }
            if privacy_ids.is_some_and(|p| p.contains(&format)) {
                // Re-attached on restore; never duplicate or bloat snapshots.
                continue;
            }
            if is_dib_format(format) && saved_dib {
                // Windows auto-synthesizes CF_DIB <-> CF_DIBV5. Keeping the
                // first format in EnumClipboardFormats order preserves the
                // original bytes while halving 4K screenshot RAM (~33 MB vs ~66 MB).
                continue;
            }

            let Ok(raw) = (unsafe { GetClipboardData(format) }) else {
                // NULL / failed marker formats (Excel, Word, Ole Private Data)
                // must never abort the user's dictation.
                continue;
            };
            if raw.0.is_null() {
                continue;
            }
            let source = HGLOBAL(raw.0);
            let size = unsafe { GlobalSize(source) };
            if size == 0 {
                // Zero-byte marker formats cannot be copied via GlobalLock; skip gracefully.
                continue;
            }
            if size > remaining {
                return Err(ClipboardError::Other);
            }
            let address = unsafe { GlobalLock(source) }.cast::<u8>();
            if address.is_null() {
                // Non-HGLOBAL registered handle; skip gracefully.
                continue;
            }
            // The source block remains allocated and locked for this copy.
            let bytes = unsafe { std::slice::from_raw_parts(address, size) };
            let saved = GlobalBlock::new(bytes, true);
            unsafe { SetLastError(ERROR_SUCCESS) };
            if unsafe { GlobalUnlock(source) }.is_err()
                && unsafe { GetLastError() } != ERROR_SUCCESS
            {
                return Err(ClipboardError::Other);
            }
            formats.push((format, saved?));
            if is_dib_format(format) {
                saved_dib = true;
            }
            remaining -= size;
        }
        if formats.is_empty() && left_out {
            // Nothing of it could be given back: leave the clipboard alone, as
            // on the other systems. The text stays in Sambler.
            return Err(ClipboardError::Other);
        }
        // In particular, measure *after* any successful delayed rendering.
        Ok(Self {
            formats,
            sequence: sequence(),
        })
    }

    fn restore(&mut self, _opening: &Opening) {
        // Try each already allocated block even if a single format is refused.
        if unsafe { EmptyClipboard() }.is_ok() {
            if !self.formats.is_empty() {
                // Attach all 3 privacy exclusions on restore so Windows Clipboard
                // History (Win+V) and Cloud Clipboard never record a duplicate entry.
                if let Ok(mut privacy) = make_privacy_blocks() {
                    for (format, block) in &mut privacy {
                        let _ = block.transfer(*format);
                    }
                }
            }
            for (format, block) in &mut self.formats {
                let _ = block.transfer(*format);
            }
        }
    }
}

fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

// ---------------------------------------------------------------- delayed-render worker

const OWNER_CLASS: PCWSTR = w!("SamblerClipboardOwnerV1");

/// Manual-reset Win32 event waking the clipboard worker reliably on queued commands.
struct CmdEvent(HANDLE);

// Win32 kernel event handles are thread-safe to signal, reset, wait on, and close.
unsafe impl Send for CmdEvent {}
unsafe impl Sync for CmdEvent {}

impl CmdEvent {
    fn new() -> Option<Arc<Self>> {
        unsafe { CreateEventW(None, true, false, None) }
            .ok()
            .map(|h| Arc::new(Self(h)))
    }

    fn signal(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }

    fn reset(&self) {
        let _ = unsafe { ResetEvent(self.0) };
    }

    fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for CmdEvent {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// RAII owner for the clipboard worker HWND and its heap-allocated `RefCell<RenderSlot>`.
/// Destroys the window strictly before clearing `GWLP_USERDATA` and freeing the slot so
/// `owner_wndproc` can never observe a dangling pointer or aliased `&mut RenderSlot`.
struct OwnerWindowGuard {
    hwnd: HWND,
    slot_ptr: *mut RefCell<RenderSlot>,
}

impl OwnerWindowGuard {
    fn slot(&self) -> &RefCell<RenderSlot> {
        // SAFETY: `slot_ptr` was allocated with `Box::into_raw` and remains valid
        // until `OwnerWindowGuard::drop`; all accesses go through shared `&RefCell`.
        unsafe { &*self.slot_ptr }
    }
}

impl Drop for OwnerWindowGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(self.slot_ptr));
        }
    }
}

/// Who made Windows render the staged text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reader {
    /// The target application, after Ctrl+V.
    Target,
    /// Anyone else, or someone who cannot be identified.
    Other,
}

/// What is known of the paste once its wait is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteRead {
    /// The target read the staged text.
    Target,
    /// The text was read, but not provably by the target.
    Unconfirmed,
    /// Nobody read it: the target pasted nothing, or will paste something else.
    Nobody,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderSignal {
    Rendered(Reader),
    Overwritten,
}

enum WaitState {
    Overwritten,
    AlreadyRendered(Reader),
    Pending(mpsc::Receiver<RenderSignal>),
}

/// Ctrl+V as announced by the inserting thread.
#[derive(Default)]
struct PasteSent {
    id: AtomicU64,
    /// Target process ids, two packed `u32` (0: unknown).
    readers: AtomicU64,
}

fn pack_pids([a, b]: [u32; 2]) -> u64 {
    u64::from(a) << 32 | u64::from(b)
}

fn classify_reader(pid: Option<u32>, targets: u64, paste_sent: bool) -> Reader {
    match pid {
        Some(pid)
            if paste_sent
                && pid != 0
                && [(targets >> 32) as u32, targets as u32].contains(&pid) =>
        {
            Reader::Target
        }
        _ => Reader::Other,
    }
}

/// Process of the window that currently has the clipboard open. `None` when no
/// window was given to `OpenClipboard`.
fn open_clipboard_pid() -> Option<u32> {
    let hwnd = unsafe { GetOpenClipboardWindow() }.ok()?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn restore_retry_delay(attempt: u32) -> Duration {
    RESTORE_RETRY_MIN
        .saturating_mul(1 << attempt.min(8))
        .min(RESTORE_RETRY_MAX)
}

struct RenderSlot {
    active_id: u64,
    staged_text: Option<Zeroizing<Vec<u16>>>,
    rendered: Option<Reader>,
    paste_sent: Arc<PasteSent>,
    overwritten: bool,
    waiter: Option<mpsc::SyncSender<RenderSignal>>,
}

impl RenderSlot {
    fn new(paste_sent: Arc<PasteSent>) -> Self {
        Self {
            active_id: 0,
            staged_text: None,
            rendered: None,
            paste_sent,
            overwritten: false,
            waiter: None,
        }
    }

    fn clear_text(&mut self) {
        self.staged_text = None;
        self.waiter = None;
    }
}

unsafe extern "system" fn owner_wndproc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<RenderSlot>;
    if let Some(slot_cell) = unsafe { ptr.as_ref() } {
        match message {
            WM_RENDERFORMAT => {
                if w.0 as u32 == u32::from(CF_UNICODETEXT.0) {
                    // Extract the text and drop the borrow BEFORE calling SetClipboardData.
                    let block = slot_cell.try_borrow().ok().and_then(|slot| {
                        slot.staged_text
                            .as_ref()
                            .and_then(|text| GlobalBlock::new(text, true).ok())
                    });
                    if let Some(mut block) = block
                        && block.transfer(u32::from(CF_UNICODETEXT.0)).is_ok()
                        && let Ok(mut slot) = slot_cell.try_borrow_mut()
                    {
                        // The reader still has the clipboard open.
                        let sent = slot.paste_sent.id.load(Ordering::Acquire) == slot.active_id;
                        let reader = classify_reader(
                            open_clipboard_pid(),
                            slot.paste_sent.readers.load(Ordering::Acquire),
                            sent,
                        );
                        slot.rendered = Some(reader);
                        if let Some(waiter) = slot.waiter.take() {
                            let _ = waiter.try_send(RenderSignal::Rendered(reader));
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_RENDERALLFORMATS => {
                // Never materialize dictated plaintext onto the clipboard on window close.
                return LRESULT(0);
            }
            WM_DESTROYCLIPBOARD => {
                if let Ok(mut slot) = slot_cell.try_borrow_mut() {
                    slot.overwritten = true;
                    slot.staged_text = None;
                    if let Some(waiter) = slot.waiter.take() {
                        let _ = waiter.try_send(RenderSignal::Overwritten);
                    }
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

struct ActiveStage {
    id: u64,
    snapshot: Snapshot,
}

struct PendingRestore {
    snapshot: Snapshot,
    restore_at: Instant,
    hard_deadline: Instant,
    /// Restorations already refused by a busy clipboard.
    attempts: u32,
}

impl PendingRestore {
    /// The clipboard was busy: try again later rather than losing the content.
    fn retry(snapshot: Snapshot, attempts: u32) -> Self {
        let restore_at = Instant::now() + restore_retry_delay(attempts);
        Self {
            snapshot,
            restore_at,
            hard_deadline: restore_at,
            attempts: attempts.saturating_add(1),
        }
    }
}

/// One-shot reply channel backed by a Win32 manual-reset event so callers on a
/// thread owning an HWND (e.g. clipboard owner during `EmptyClipboard`) pump
/// cross-thread `SendMessage` (`WM_DESTROYCLIPBOARD`) while waiting without
/// touching or removing any posted messages on the caller's queue.
struct ReplyTx<T> {
    tx: mpsc::SyncSender<T>,
    event: Arc<CmdEvent>,
}

impl<T> ReplyTx<T> {
    fn send(self, value: T) {
        let _ = self.tx.send(value);
        self.event.signal();
    }
}

struct ReplyRx<T> {
    rx: mpsc::Receiver<T>,
    event: Arc<CmdEvent>,
}

impl<T> ReplyRx<T> {
    fn recv_timeout(&self, timeout: Duration) -> Result<T, mpsc::RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.rx.try_recv() {
                Ok(value) => return Ok(value),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(mpsc::RecvTimeoutError::Disconnected);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            // Dispatch any pending cross-thread SendMessage (such as WM_DESTROYCLIPBOARD
            // sent by EmptyClipboard on the clipboard worker thread) without removing
            // or dispatching any posted messages.
            let mut msg = MSG::default();
            let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
            match self.rx.try_recv() {
                Ok(value) => return Ok(value),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(mpsc::RecvTimeoutError::Disconnected);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
            let handles = [self.event.handle()];
            let _ = unsafe {
                MsgWaitForMultipleObjects(
                    Some(&handles),
                    false,
                    remaining.as_millis().min(u32::MAX as u128) as u32,
                    QS_SENDMESSAGE,
                )
            };
        }
    }
}

fn reply_channel<T>() -> Result<(ReplyTx<T>, ReplyRx<T>), ClipboardError> {
    let event = CmdEvent::new().ok_or(ClipboardError::Other)?;
    let (tx, rx) = mpsc::sync_channel(1);
    Ok((
        ReplyTx {
            tx,
            event: event.clone(),
        },
        ReplyRx { rx, event },
    ))
}

enum WorkerCmd {
    Stage {
        id: u64,
        text: Zeroizing<Vec<u16>>,
        /// Set when the caller stopped waiting: leave the clipboard untouched.
        abandoned: Arc<AtomicBool>,
        reply: ReplyTx<Result<(), ClipboardError>>,
    },
    IsCurrent {
        id: u64,
        reply: ReplyTx<bool>,
    },
    WaitRender {
        id: u64,
        reply: ReplyTx<WaitState>,
    },
    Restore {
        id: u64,
        defer_ms: u64,
        reply: ReplyTx<()>,
    },
    CancelPendingRestore {
        reply: ReplyTx<()>,
    },
    /// Restore now anything still waiting (application exit).
    FlushRestore {
        reply: ReplyTx<()>,
    },
}

struct ClipboardWorker {
    cmd_event: Arc<CmdEvent>,
    paste_sent: Arc<PasteSent>,
    tx: Mutex<mpsc::Sender<WorkerCmd>>,
}

impl ClipboardWorker {
    fn get() -> Result<&'static Self, ClipboardError> {
        static WORKER: OnceLock<Option<ClipboardWorker>> = OnceLock::new();
        WORKER
            .get_or_init(Self::spawn)
            .as_ref()
            .ok_or(ClipboardError::Other)
    }

    fn spawn() -> Option<Self> {
        let cmd_event = CmdEvent::new()?;
        let worker_cmd_event = cmd_event.clone();
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let paste_sent = Arc::new(PasteSent::default());
        let worker_paste_sent = paste_sent.clone();
        thread::Builder::new()
            .name("sambler-clipboard".into())
            .spawn(move || {
                let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
                    let _ = ready_tx.send(false);
                    return;
                };
                static REGISTERED: OnceLock<bool> = OnceLock::new();
                if !*REGISTERED.get_or_init(|| unsafe {
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(owner_wndproc),
                        hInstance: instance.into(),
                        lpszClassName: OWNER_CLASS,
                        ..Default::default()
                    }) != 0
                }) {
                    let _ = ready_tx.send(false);
                    return;
                }
                let Ok(hwnd) = (unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        OWNER_CLASS,
                        PCWSTR::null(),
                        WS_POPUP,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(instance.into()),
                        None,
                    )
                }) else {
                    let _ = ready_tx.send(false);
                    return;
                };

                let slot_ptr =
                    Box::into_raw(Box::new(RefCell::new(RenderSlot::new(worker_paste_sent))));
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, slot_ptr as isize);
                }
                let owner_guard = OwnerWindowGuard { hwnd, slot_ptr };

                if ready_tx.send(true).is_err() {
                    return;
                }

                let slot_cell = owner_guard.slot();
                let mut active: Option<ActiveStage> = None;
                let mut pending_restore: Option<PendingRestore> = None;

                let owner_is_ours =
                    || unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == hwnd);

                // Gives the snapshot back when the clipboard is busy while still ours.
                let execute_restore =
                    |slot_cell: &RefCell<RenderSlot>, mut snapshot: Snapshot| -> Option<Snapshot> {
                        let overwritten = {
                            let mut slot = slot_cell.borrow_mut();
                            slot.clear_text();
                            slot.overwritten
                        };
                        if overwritten || !owner_is_ours() {
                            return None;
                        }
                        let Ok(opening) = Opening::new_hwnd(hwnd) else {
                            return Some(snapshot);
                        };
                        let still_overwritten = slot_cell.borrow().overwritten;
                        if !still_overwritten && owner_is_ours() {
                            snapshot.restore(&opening);
                        }
                        None
                    };

                let drain_messages = || {
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe { DispatchMessageW(&msg) };
                    }
                };

                loop {
                    drain_messages();

                    // If another owner took the clipboard while a deferred restore was
                    // waiting, drop the saved snapshot immediately without clobbering.
                    if pending_restore.is_some() {
                        let overwritten = slot_cell.borrow().overwritten;
                        if overwritten || !owner_is_ours() {
                            pending_restore = None;
                            slot_cell.borrow_mut().clear_text();
                        }
                    }

                    // Reset BEFORE draining `rx` so any command sent concurrently after
                    // `try_recv` returns `Empty` re-signals `worker_cmd_event` and wakes
                    // `MsgWaitForMultipleObjects` immediately without lost wakeups.
                    worker_cmd_event.reset();

                    // Process queued commands.
                    while let Ok(cmd) = rx.try_recv() {
                        match cmd {
                            WorkerCmd::Stage {
                                id,
                                text,
                                abandoned,
                                reply,
                            } => {
                                if abandoned.load(Ordering::Acquire) {
                                    reply.send(Err(ClipboardError::Other));
                                    continue;
                                }
                                let previous = pending_restore
                                    .take()
                                    .map(|pending| (pending.snapshot, pending.attempts))
                                    .or_else(|| active.take().map(|old| (old.snapshot, 0)));
                                if let Some((snapshot, attempts)) = previous
                                    && let Some(snapshot) = execute_restore(slot_cell, snapshot)
                                {
                                    // Staging now would save our own previous text as
                                    // the user's content.
                                    pending_restore =
                                        Some(PendingRestore::retry(snapshot, attempts));
                                    reply.send(Err(ClipboardError::Busy));
                                    continue;
                                }
                                let result = (|| -> Result<(), ClipboardError> {
                                    let mut privacy = make_privacy_blocks()?;
                                    let opening = Opening::new_hwnd(hwnd)?;
                                    let mut snapshot = Snapshot::read(&opening)?;
                                    // A slow owner (large Excel range) may have rendered
                                    // its data for longer than the caller waited.
                                    if sequence() != snapshot.sequence
                                        || abandoned.load(Ordering::Acquire)
                                    {
                                        return Err(ClipboardError::Other);
                                    }
                                    unsafe { EmptyClipboard() }
                                        .map_err(|_| ClipboardError::Other)?;
                                    // Reset slot *after* EmptyClipboard so any WM_DESTROYCLIPBOARD
                                    // sent to our own HWND for a prior take does not taint this one,
                                    // and drop the RefMut guard before calling SetClipboardData.
                                    {
                                        let mut slot = slot_cell.borrow_mut();
                                        slot.active_id = id;
                                        slot.staged_text = Some(text);
                                        slot.rendered = None;
                                        slot.overwritten = false;
                                        slot.waiter = None;
                                    }

                                    let publish = (|| -> Result<(), ClipboardError> {
                                        for (format, block) in &mut privacy {
                                            block
                                                .transfer(*format)
                                                .map_err(|_| ClipboardError::ExclusionFailed)?;
                                        }
                                        // Delayed rendering: Windows calls WM_RENDERFORMAT on this
                                        // HWND the instant the target application reads CF_UNICODETEXT.
                                        // SetClipboardData(..., NULL) returns NULL even on success,
                                        // which windows 0.62 wraps as Err(Error::from_thread()).
                                        unsafe {
                                            SetLastError(ERROR_SUCCESS);
                                            if SetClipboardData(u32::from(CF_UNICODETEXT.0), None)
                                                .is_err()
                                                && GetLastError() != ERROR_SUCCESS
                                            {
                                                return Err(ClipboardError::Other);
                                            }
                                        }
                                        Ok(())
                                    })();
                                    if let Err(err) = publish {
                                        slot_cell.borrow_mut().clear_text();
                                        snapshot.restore(&opening);
                                        return Err(err);
                                    }
                                    opening.close()?;
                                    active = Some(ActiveStage { id, snapshot });
                                    Ok(())
                                })();
                                reply.send(result);
                            }
                            WorkerCmd::IsCurrent { id, reply } => {
                                let slot_ok = {
                                    let slot = slot_cell.borrow();
                                    slot.active_id == id && !slot.overwritten
                                };
                                let current = active.as_ref().is_some_and(|s| s.id == id)
                                    && slot_ok
                                    && owner_is_ours();
                                reply.send(current);
                            }
                            WorkerCmd::WaitRender { id, reply } => {
                                let is_owner = owner_is_ours();
                                let state = {
                                    let mut slot = slot_cell.borrow_mut();
                                    if slot.active_id == id && slot.rendered == Some(Reader::Target)
                                    {
                                        // True even if someone has copied since.
                                        WaitState::AlreadyRendered(Reader::Target)
                                    } else if slot.active_id != id || slot.overwritten || !is_owner
                                    {
                                        WaitState::Overwritten
                                    } else if let Some(reader) = slot.rendered {
                                        WaitState::AlreadyRendered(reader)
                                    } else {
                                        let (wtx, wrx) = mpsc::sync_channel(1);
                                        slot.waiter = Some(wtx);
                                        WaitState::Pending(wrx)
                                    }
                                };
                                reply.send(state);
                            }
                            WorkerCmd::Restore {
                                id,
                                defer_ms,
                                reply,
                            } => {
                                if let Some(stage) = active.take_if(|s| s.id == id) {
                                    let overwritten = slot_cell.borrow().overwritten;
                                    if defer_ms == 0 || overwritten || !owner_is_ours() {
                                        pending_restore =
                                            execute_restore(slot_cell, stage.snapshot)
                                                .map(|s| PendingRestore::retry(s, 0));
                                    } else {
                                        let now = Instant::now();
                                        pending_restore = Some(PendingRestore {
                                            snapshot: stage.snapshot,
                                            restore_at: now + Duration::from_millis(defer_ms),
                                            hard_deadline: now
                                                + Duration::from_millis(defer_ms)
                                                + RENDER_EXTRA_OPEN_WAIT,
                                            attempts: 0,
                                        });
                                    }
                                }
                                reply.send(());
                            }
                            WorkerCmd::CancelPendingRestore { reply } => {
                                pending_restore = None;
                                if active.is_none() {
                                    slot_cell.borrow_mut().clear_text();
                                }
                                reply.send(());
                            }
                            WorkerCmd::FlushRestore { reply } => {
                                let waiting = pending_restore
                                    .take()
                                    .map(|pending| (pending.snapshot, pending.attempts))
                                    .or_else(|| active.take().map(|old| (old.snapshot, 0)));
                                if let Some((snapshot, attempts)) = waiting {
                                    pending_restore = execute_restore(slot_cell, snapshot)
                                        .map(|s| PendingRestore::retry(s, attempts));
                                }
                                reply.send(());
                            }
                        }
                    }

                    // Drain messages generated during command processing.
                    drain_messages();

                    if pending_restore.is_some() {
                        let overwritten = slot_cell.borrow().overwritten;
                        if overwritten || !owner_is_ours() {
                            pending_restore = None;
                            slot_cell.borrow_mut().clear_text();
                        }
                    }

                    // Run deferred restore when its safety margin expires.
                    let timeout_ms = if let Some(pending) = pending_restore.as_mut() {
                        let now = Instant::now();
                        if now >= pending.restore_at {
                            if unsafe { GetOpenClipboardWindow() }.is_ok()
                                && now < pending.hard_deadline
                            {
                                pending.restore_at = now + Duration::from_millis(12);
                                12u32
                            } else {
                                if let Some(PendingRestore {
                                    snapshot, attempts, ..
                                }) = pending_restore.take()
                                {
                                    pending_restore = execute_restore(slot_cell, snapshot)
                                        .map(|s| PendingRestore::retry(s, attempts));
                                }
                                drain_messages();
                                pending_restore.as_ref().map_or(INFINITE, |pending| {
                                    pending
                                        .restore_at
                                        .saturating_duration_since(Instant::now())
                                        .as_millis()
                                        .clamp(1, 500) as u32
                                })
                            }
                        } else {
                            pending
                                .restore_at
                                .saturating_duration_since(now)
                                .as_millis()
                                .clamp(1, 500) as u32
                        }
                    } else {
                        INFINITE
                    };

                    let handles = [worker_cmd_event.handle()];
                    let _ = unsafe {
                        MsgWaitForMultipleObjects(Some(&handles), false, timeout_ms, QS_ALLINPUT)
                    };
                }
            })
            .ok()?;

        if ready_rx.recv_timeout(Duration::from_secs(2)).ok() != Some(true) {
            return None;
        }
        Some(Self {
            cmd_event,
            paste_sent,
            tx: Mutex::new(tx),
        })
    }

    fn send(&self, cmd: WorkerCmd) -> Result<(), ClipboardError> {
        self.tx
            .lock()
            .map_err(|_| ClipboardError::Other)?
            .send(cmd)
            .map_err(|_| ClipboardError::Other)?;
        self.cmd_event.signal();
        Ok(())
    }
}

fn cancel_pending_restore() {
    if let Ok(worker) = ClipboardWorker::get()
        && let Ok((reply, rx)) = reply_channel()
        && worker
            .send(WorkerCmd::CancelPendingRestore { reply })
            .is_ok()
    {
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }
}

/// Put the user's clipboard back at once: the application is about to exit and
/// would leave the dictated text there.
#[allow(dead_code)] // Not reached from examples/paste_clipboard.rs.
pub(crate) fn flush_pending_restore() {
    if NEXT_STAGE_ID.load(Ordering::Relaxed) == 1 {
        return; // Nothing was ever pasted: do not start the worker now.
    }
    if let Ok(worker) = ClipboardWorker::get()
        && let Ok((reply, rx)) = reply_channel()
        && worker.send(WorkerCmd::FlushRestore { reply }).is_ok()
    {
        let _ = rx.recv_timeout(Duration::from_millis(500));
    }
}

static NEXT_STAGE_ID: AtomicU64 = AtomicU64::new(1);

pub(super) struct PasteClipboard {
    id: u64,
    deferred: bool,
}

impl PasteClipboard {
    pub(super) fn stage(terminated_utf16: &[u16]) -> Result<Self, ClipboardError> {
        let worker = ClipboardWorker::get()?;
        let id = NEXT_STAGE_ID.fetch_add(1, Ordering::Relaxed);
        let text = Zeroizing::new(terminated_utf16.to_vec());
        let (reply, rx) = reply_channel()?;
        let abandoned = Arc::new(AtomicBool::new(false));
        worker.send(WorkerCmd::Stage {
            id,
            text,
            abandoned: abandoned.clone(),
            reply,
        })?;
        let Ok(staged) = rx.recv_timeout(STAGE_WAIT_MAX) else {
            // The clipboard owner is still rendering its data. The flag stops the
            // worker before it empties the clipboard; if it is already past that
            // point, the queued restoration undoes it.
            abandoned.store(true, Ordering::Release);
            if let Ok((reply, _)) = reply_channel() {
                let _ = worker.send(WorkerCmd::Restore {
                    id,
                    defer_ms: 0,
                    reply,
                });
            }
            return Err(ClipboardError::Busy);
        };
        staged?;
        Ok(Self {
            id,
            deferred: false,
        })
    }

    pub(super) fn is_current(&self) -> bool {
        let Ok(worker) = ClipboardWorker::get() else {
            return false;
        };
        let Ok((reply, rx)) = reply_channel() else {
            return false;
        };
        if worker
            .send(WorkerCmd::IsCurrent { id: self.id, reply })
            .is_err()
        {
            return false;
        }
        rx.recv_timeout(Duration::from_millis(250)).unwrap_or(false)
    }

    /// Announce Ctrl+V and the processes expected to read the text.
    pub(super) fn mark_paste_sent(&self, readers: [u32; 2]) {
        if let Ok(worker) = ClipboardWorker::get() {
            let sent = &worker.paste_sent;
            sent.readers.store(pack_pids(readers), Ordering::Release);
            sent.id.store(self.id, Ordering::Release);
        }
    }

    #[allow(dead_code)] // Used by wait_for_paste (examples/paste_clipboard.rs).
    fn wait_safety_margin(&self, margin: Duration) {
        let start = Instant::now();
        let deadline = start + margin + RENDER_EXTRA_OPEN_WAIT;
        let mut quiet_until = start + margin;
        loop {
            let now = Instant::now();
            if now >= deadline || !self.is_current() {
                break;
            }
            if unsafe { GetOpenClipboardWindow() }.is_ok() {
                quiet_until = quiet_until.max(now + READER_QUIET);
            } else if now >= quiet_until {
                break;
            }
            thread::sleep(READER_POLL.min(deadline.saturating_duration_since(now)));
        }
    }

    /// Wait for delayed rendering (`WM_RENDERFORMAT`) + a short safety margin
    /// before synchronous restoration on `Drop`.
    #[allow(dead_code)] // Exercised directly by examples/paste_clipboard.rs.
    pub(super) fn wait_for_paste(&self) {
        let Ok(worker) = ClipboardWorker::get() else {
            return;
        };
        let Ok((reply, rx)) = reply_channel() else {
            return;
        };
        if worker
            .send(WorkerCmd::WaitRender { id: self.id, reply })
            .is_err()
        {
            return;
        }
        let Ok(state) = rx.recv_timeout(REPLY_WAIT_MAX) else {
            return;
        };
        match state {
            WaitState::Overwritten => {}
            WaitState::AlreadyRendered(_) => {
                self.wait_safety_margin(RENDER_SAFETY_MARGIN);
            }
            WaitState::Pending(signal_rx) => {
                if let Ok(RenderSignal::Rendered(_)) = signal_rx.recv_timeout(RENDER_WAIT_MAX) {
                    self.wait_safety_margin(RENDER_SAFETY_MARGIN);
                }
            }
        }
    }

    /// Wait until `WM_RENDERFORMAT` shows that the staged text was read, then
    /// schedule restoration on the serialized clipboard worker so insertion
    /// returns immediately: soon after the target's own read, later when the
    /// reader is someone else. On `Nobody`, `Drop` restores synchronously.
    pub(super) fn wait_and_defer_restore(mut self) -> PasteRead {
        let Ok(worker) = ClipboardWorker::get() else {
            return PasteRead::Nobody;
        };
        let Ok((reply, rx)) = reply_channel() else {
            return PasteRead::Nobody;
        };
        if worker
            .send(WorkerCmd::WaitRender { id: self.id, reply })
            .is_err()
        {
            return PasteRead::Nobody;
        }
        let reader = match rx.recv_timeout(REPLY_WAIT_MAX) {
            Ok(WaitState::AlreadyRendered(reader)) => reader,
            Ok(WaitState::Pending(signal)) => match signal.recv_timeout(RENDER_WAIT_MAX) {
                Ok(RenderSignal::Rendered(reader)) => reader,
                Ok(RenderSignal::Overwritten) | Err(_) => return PasteRead::Nobody,
            },
            // Another application wrote to the clipboard first.
            Ok(WaitState::Overwritten) | Err(_) => return PasteRead::Nobody,
        };
        match reader {
            Reader::Target => {
                self.defer_restore(worker, RENDER_SAFETY_MARGIN);
                PasteRead::Target
            }
            Reader::Other => {
                self.defer_restore(worker, UNCONFIRMED_READER_WAIT);
                PasteRead::Unconfirmed
            }
        }
    }

    fn defer_restore(&mut self, worker: &ClipboardWorker, delay: Duration) {
        self.deferred = true;
        let Ok((reply, rx)) = reply_channel() else {
            return;
        };
        if worker
            .send(WorkerCmd::Restore {
                id: self.id,
                defer_ms: delay.as_millis() as u64,
                reply,
            })
            .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_millis(250));
        }
    }
}

impl Drop for PasteClipboard {
    fn drop(&mut self) {
        if self.deferred {
            return;
        }
        if let Ok(worker) = ClipboardWorker::get()
            && let Ok((reply, rx)) = reply_channel()
            && worker
                .send(WorkerCmd::Restore {
                    id: self.id,
                    defer_ms: 0,
                    reply,
                })
                .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_filters_skip_synthesized_private_and_gdi_formats() {
        assert!(is_gdi_handle_format(u32::from(CF_BITMAP.0)));
        assert!(is_gdi_handle_format(u32::from(CF_ENHMETAFILE.0)));
        assert!(!is_gdi_handle_format(u32::from(CF_UNICODETEXT.0)));

        assert!(is_owner_private_format(u32::from(CF_OWNERDISPLAY.0)));
        assert!(is_owner_private_format(u32::from(CF_PRIVATEFIRST.0)));
        assert!(is_owner_private_format(u32::from(CF_PRIVATELAST.0)));
        assert!(!is_owner_private_format(u32::from(CF_UNICODETEXT.0)));

        assert!(is_synthesized_text_format(u32::from(CF_TEXT.0)));
        assert!(is_synthesized_text_format(u32::from(CF_OEMTEXT.0)));
        assert!(is_synthesized_text_format(u32::from(CF_LOCALE.0)));
        assert!(!is_synthesized_text_format(u32::from(CF_UNICODETEXT.0)));

        assert!(is_dib_format(u32::from(CF_DIB.0)));
        assert!(is_dib_format(u32::from(CF_DIBV5.0)));
        assert!(!is_dib_format(u32::from(CF_BITMAP.0)));

        assert_eq!(MAX_SNAPSHOT_BYTES, 96 * 1024 * 1024);
    }

    #[test]
    fn only_the_target_reading_after_the_paste_confirms_it() {
        let targets = pack_pids([10, 20]);
        assert_eq!(classify_reader(Some(10), targets, true), Reader::Target);
        assert_eq!(classify_reader(Some(20), targets, true), Reader::Target);
        // Clipboard manager, unidentified reader, or read before Ctrl+V.
        assert_eq!(classify_reader(Some(30), targets, true), Reader::Other);
        assert_eq!(classify_reader(None, targets, true), Reader::Other);
        assert_eq!(classify_reader(Some(10), targets, false), Reader::Other);
        // Unknown target: nothing can be confirmed.
        assert_eq!(classify_reader(Some(0), 0, true), Reader::Other);
        assert_eq!(classify_reader(None, 0, true), Reader::Other);
    }

    #[test]
    fn busy_restorations_back_off_up_to_a_second() {
        let delays: Vec<_> = (0..7).map(restore_retry_delay).collect();
        assert_eq!(delays[0], RESTORE_RETRY_MIN);
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(restore_retry_delay(6), RESTORE_RETRY_MAX);
        assert_eq!(restore_retry_delay(u32::MAX), RESTORE_RETRY_MAX);
        let retry = PendingRestore::retry(
            Snapshot {
                formats: Vec::new(),
                sequence: 0,
            },
            3,
        );
        assert_eq!(retry.attempts, 4);
    }

    #[test]
    fn privacy_exclusion_formats_register_successfully() {
        let ids = privacy_format_ids().unwrap();
        assert!(ids.iter().all(|&id| id != 0));
        assert_eq!(ids, privacy_format_ids().unwrap());
    }
}
