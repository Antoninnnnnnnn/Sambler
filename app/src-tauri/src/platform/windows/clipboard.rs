use crate::ports::{Clipboard, ClipboardError};
use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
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
        GetWindowLongPtrW, MSG, MsgWaitForMultipleObjects, PM_NOREMOVE, PM_REMOVE, PeekMessageW,
        QS_ALLINPUT, QS_SENDMESSAGE, RegisterClassW, SetWindowLongPtrW, WINDOW_EX_STYLE,
        WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS, WM_RENDERFORMAT, WNDCLASSW, WS_POPUP,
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
        if text.contains('\0') {
            return Err(ClipboardError::Other);
        }
        // Cancel any pending deferred paste restoration so it cannot overwrite
        // this explicit user copy milliseconds later.
        cancel_pending_restore();
        let utf16 = Zeroizing::new(text.encode_utf16().chain([0]).collect::<Vec<_>>());
        let mut contents = PrivateText::new(&utf16)?;
        let owner = Owner::new()?;
        let opening = Opening::new(&owner)?;
        unsafe { EmptyClipboard() }.map_err(|_| ClipboardError::Other)?;
        contents.publish(&opening)?;
        opening.close()
    }
}

const MAX_SNAPSHOT_BYTES: usize = 96 * 1024 * 1024;
const RENDER_WAIT_MAX: Duration = Duration::from_millis(500);
const RENDER_SAFETY_MARGIN: Duration = Duration::from_millis(45);
const RENDER_EXTRA_OPEN_WAIT: Duration = Duration::from_millis(150);
const MIN_PASTE_WAIT: Duration = Duration::from_millis(120);
const MAX_PASTE_WAIT: Duration = Duration::from_millis(400);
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

        for format in ids {
            if is_gdi_handle_format(format) {
                // These contain GDI handles, including the nested handle in
                // METAFILEPICT. A byte copy cannot preserve their lifetime.
                continue;
            }
            if is_owner_private_format(format) {
                // Owner-display and private formats depend on the original
                // clipboard owner; skip gracefully rather than breaking dictation.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderSignal {
    Rendered,
    Overwritten,
}

enum WaitState {
    Overwritten,
    AlreadyRendered { before_paste: bool },
    Pending(mpsc::Receiver<RenderSignal>),
}

struct RenderSlot {
    active_id: u64,
    staged_text: Option<Zeroizing<Vec<u16>>>,
    rendered: bool,
    rendered_before_paste: bool,
    paste_sent_id: Arc<AtomicU64>,
    overwritten: bool,
    waiter: Option<mpsc::SyncSender<RenderSignal>>,
}

impl RenderSlot {
    fn new(paste_sent_id: Arc<AtomicU64>) -> Self {
        Self {
            active_id: 0,
            staged_text: None,
            rendered: false,
            rendered_before_paste: false,
            paste_sent_id,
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
                        slot.rendered = true;
                        if slot.paste_sent_id.load(Ordering::Acquire) != slot.active_id {
                            slot.rendered_before_paste = true;
                        }
                        if let Some(waiter) = slot.waiter.take() {
                            let _ = waiter.try_send(RenderSignal::Rendered);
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
}

struct ClipboardWorker {
    cmd_event: Arc<CmdEvent>,
    paste_sent_id: Arc<AtomicU64>,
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
        let paste_sent_id = Arc::new(AtomicU64::new(0));
        let worker_paste_sent_id = paste_sent_id.clone();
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

                let slot_ptr = Box::into_raw(Box::new(RefCell::new(RenderSlot::new(
                    worker_paste_sent_id,
                ))));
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

                let execute_restore = |slot_cell: &RefCell<RenderSlot>, mut snapshot: Snapshot| {
                    let overwritten = {
                        let mut slot = slot_cell.borrow_mut();
                        slot.clear_text();
                        slot.overwritten
                    };
                    if overwritten || !owner_is_ours() {
                        return;
                    }
                    let Ok(opening) = Opening::new_hwnd(hwnd) else {
                        return;
                    };
                    let still_overwritten = slot_cell.borrow().overwritten;
                    if !still_overwritten && owner_is_ours() {
                        snapshot.restore(&opening);
                    }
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
                            WorkerCmd::Stage { id, text, reply } => {
                                if let Some(pending) = pending_restore.take() {
                                    execute_restore(slot_cell, pending.snapshot);
                                }
                                if let Some(old) = active.take() {
                                    execute_restore(slot_cell, old.snapshot);
                                }
                                let result = (|| -> Result<(), ClipboardError> {
                                    let mut privacy = make_privacy_blocks()?;
                                    let opening = Opening::new_hwnd(hwnd)?;
                                    let mut snapshot = Snapshot::read(&opening)?;
                                    if sequence() != snapshot.sequence {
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
                                        slot.rendered = false;
                                        slot.rendered_before_paste = false;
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
                                    if slot.active_id != id || slot.overwritten || !is_owner {
                                        WaitState::Overwritten
                                    } else if slot.rendered {
                                        WaitState::AlreadyRendered {
                                            before_paste: slot.rendered_before_paste,
                                        }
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
                                        execute_restore(slot_cell, stage.snapshot);
                                    } else {
                                        let now = Instant::now();
                                        pending_restore = Some(PendingRestore {
                                            snapshot: stage.snapshot,
                                            restore_at: now + Duration::from_millis(defer_ms),
                                            hard_deadline: now
                                                + Duration::from_millis(defer_ms)
                                                + RENDER_EXTRA_OPEN_WAIT,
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
                                let pending = pending_restore.take().unwrap();
                                execute_restore(slot_cell, pending.snapshot);
                                drain_messages();
                                INFINITE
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
            paste_sent_id,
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
        worker.send(WorkerCmd::Stage { id, text, reply })?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| ClipboardError::Other)??;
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

    pub(super) fn mark_paste_sent(&self) {
        if let Ok(worker) = ClipboardWorker::get() {
            worker.paste_sent_id.store(self.id, Ordering::Release);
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

    fn wait_heuristic(&self) {
        let start = Instant::now();
        let deadline = start + MAX_PASTE_WAIT;
        let mut quiet_until = start + MIN_PASTE_WAIT;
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
        let Ok(state) = rx.recv_timeout(RENDER_WAIT_MAX) else {
            return;
        };
        match state {
            WaitState::Overwritten => {}
            WaitState::AlreadyRendered { .. } => {
                self.wait_safety_margin(RENDER_SAFETY_MARGIN);
            }
            WaitState::Pending(signal_rx) => {
                if signal_rx.recv_timeout(RENDER_WAIT_MAX) == Ok(RenderSignal::Rendered) {
                    self.wait_safety_margin(RENDER_SAFETY_MARGIN);
                }
            }
        }
    }

    /// Wait until `WM_RENDERFORMAT` confirms the target read the staged text,
    /// then schedule restoration asynchronously after `RENDER_SAFETY_MARGIN`
    /// on the serialized clipboard worker so insertion returns immediately.
    pub(super) fn wait_and_defer_restore(mut self) {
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
        let Ok(state) = rx.recv_timeout(RENDER_WAIT_MAX) else {
            return;
        };
        match state {
            WaitState::Overwritten => {
                // Concurrent writer won; Drop sees overwritten and cleans up immediately.
            }
            WaitState::AlreadyRendered { before_paste: true } => {
                // A 3rd-party clipboard monitor materialized CF_UNICODETEXT before
                // Ctrl+V ran. Fall back to the bounded heuristic so the target app
                // still reads the text before restore.
                self.wait_heuristic();
            }
            WaitState::AlreadyRendered {
                before_paste: false,
            } => {
                self.defer_restore(worker);
            }
            WaitState::Pending(signal_rx) => {
                if signal_rx.recv_timeout(RENDER_WAIT_MAX) == Ok(RenderSignal::Rendered) {
                    self.defer_restore(worker);
                }
                // On timeout (500ms) or Overwritten, fall through to synchronous Drop.
            }
        }
    }

    fn defer_restore(&mut self, worker: &ClipboardWorker) {
        self.deferred = true;
        let Ok((reply, rx)) = reply_channel() else {
            return;
        };
        if worker
            .send(WorkerCmd::Restore {
                id: self.id,
                defer_ms: RENDER_SAFETY_MARGIN.as_millis() as u64,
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
    fn privacy_exclusion_formats_register_successfully() {
        let ids = privacy_format_ids().unwrap();
        assert!(ids.iter().all(|&id| id != 0));
        assert_eq!(ids, privacy_format_ids().unwrap());
    }
}
