//! Floating dictation bar: a transparent, borderless, always-on-top WebView
//! window (`overlay.html`) that never takes the focus and lets clicks through.
//! Its content is drawn by the web UI from the `sambler://state` and
//! `sambler://level` events, so it looks the same on every platform.
//!
//! Showing and placing it runs on the main UI thread via Win32 directly
//! (`SWP_NOACTIVATE | SWP_SHOWWINDOW`): Tauri's `show()` activates the window,
//! which would move the caret away from the field being dictated into.

use crate::settings::IndicatorPosition;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const OVERLAY_WINDOW: &str = "overlay";
/// Logical size of the transparent window; the pill is drawn inside it.
const WIDTH: f64 = 420.0;
const HEIGHT: f64 = 76.0;
/// Gap between the bar window and the work area edge, in logical pixels.
const MARGIN: f64 = 10.0;

pub struct Overlay<R: Runtime> {
    window: WebviewWindow<R>,
}

impl<R: Runtime> Clone for Overlay<R> {
    fn clone(&self) -> Self {
        Self {
            window: self.window.clone(),
        }
    }
}

/// Create the hidden overlay window. Must use the same WebView2 data folder
/// as the main window (one WebView2 environment per folder and options).
pub fn create<R: Runtime>(
    app: &AppHandle<R>,
    webview_dir: std::path::PathBuf,
) -> Option<Overlay<R>> {
    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut builder =
        WebviewWindowBuilder::new(app, OVERLAY_WINDOW, WebviewUrl::App("overlay.html".into()))
            .title("Sambler")
            .general_autofill_enabled(false)
            .inner_size(WIDTH, HEIGHT)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            .focusable(false)
            .visible(false);
    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.data_directory(webview_dir);
    }
    #[cfg(target_os = "macos")]
    let _ = webview_dir;
    let window = builder.build().ok()?;
    #[cfg(not(target_os = "linux"))]
    let _ = window.set_ignore_cursor_events(true);
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        win::configure_tool_window(hwnd.0 as isize);
    }
    #[cfg(target_os = "macos")]
    {
        if objc2::MainThreadMarker::new().is_some() {
            mac_overlay::configure(&window);
        } else {
            let win_clone = window.clone();
            let _ = app.run_on_main_thread(move || {
                mac_overlay::configure(&win_clone);
            });
        }
    }
    Some(Overlay { window })
}

impl<R: Runtime> Overlay<R> {
    pub fn show(&self, position: IndicatorPosition) {
        #[cfg(windows)]
        {
            let window = self.window.clone();
            let _ = self.window.app_handle().run_on_main_thread(move || {
                if let Ok(hwnd) = window.hwnd() {
                    win::show_at_position(hwnd.0 as isize, WIDTH, HEIGHT, MARGIN, position);
                }
            });
        }
        #[cfg(target_os = "linux")]
        {
            let window = self.window.clone();
            let _ = self.window.app_handle().run_on_main_thread(move || {
                linux_overlay::show_at_position(&window, WIDTH, HEIGHT, MARGIN, position);
            });
        }
        #[cfg(target_os = "macos")]
        {
            let window = self.window.clone();
            let request = mac_overlay::next_request();
            let place = move |caret| {
                let app = window.app_handle().clone();
                let _ = app.run_on_main_thread(move || {
                    // Hidden or placed again while the caret was looked for.
                    if mac_overlay::is_current(request) {
                        mac_overlay::show_at_position(
                            &window, WIDTH, HEIGHT, MARGIN, position, caret,
                        );
                    }
                });
            };
            if position == IndicatorPosition::NearCursor {
                // The application being dictated into may take a while to say
                // where its caret is: never wait for it on the main thread.
                tauri::async_runtime::spawn_blocking(move || {
                    place(crate::platform::macos::target::focused_caret_rect());
                });
            } else {
                place(None);
            }
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = position;
            let _ = self.window.show();
        }
    }

    pub fn hide(&self) {
        #[cfg(windows)]
        {
            let window = self.window.clone();
            let _ = self.window.app_handle().run_on_main_thread(move || {
                if let Ok(hwnd) = window.hwnd() {
                    win::hide(hwnd.0 as isize);
                }
            });
        }
        #[cfg(target_os = "linux")]
        {
            let window = self.window.clone();
            let _ = self.window.app_handle().run_on_main_thread(move || {
                let _ = window.hide();
            });
        }
        #[cfg(target_os = "macos")]
        {
            let window = self.window.clone();
            mac_overlay::next_request();
            let _ = self.window.app_handle().run_on_main_thread(move || {
                mac_overlay::hide(&window);
            });
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = self.window.hide();
        }
    }
}

/// Look the overlay up again (e.g. from a command or another task).
#[allow(dead_code)]
pub fn get<R: Runtime>(app: &AppHandle<R>) -> Option<Overlay<R>> {
    app.get_webview_window(OVERLAY_WINDOW)
        .map(|window| Overlay { window })
}

#[cfg(windows)]
pub(super) mod win {
    use crate::settings::IndicatorPosition;
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        MonitorFromWindow,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GUI_CARETBLINKING, GUITHREADINFO, GWL_EXSTYLE, GetAncestor, GetClassNameW,
        GetClientRect, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowLongPtrW,
        GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, SW_HIDE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW,
        SetWindowPos, ShowWindow, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    /// No taskbar button, no Alt+Tab entry, never activated.
    pub fn configure_tool_window(raw: isize) {
        let hwnd = HWND(raw as *mut _);
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let updated = tool_window_style(ex);
            if updated != ex {
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated);
                // The frame styles are cached until this call.
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    /// `WS_EX_APPWINDOW` forces a taskbar button, even on a tool window.
    pub(super) fn tool_window_style(ex: isize) -> isize {
        (ex | (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize) & !(WS_EX_APPWINDOW.0 as isize)
    }

    /// Compute physical `(x, y, w, h, dpi)` for the chosen `IndicatorPosition`,
    /// always clamped inside the target monitor's work area (`rcWork`).
    pub fn compute_rect(
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
    ) -> Option<(i32, i32, i32, i32, u32)> {
        unsafe {
            if position == IndicatorPosition::NearCursor
                && let Some(rect) = near_cursor_rect(width, height)
            {
                return Some(rect);
            }
            let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let dpi = dx.max(96);
            let scale = dpi as f64 / 96.0;
            let w = (width * scale).round() as i32;
            let h = (height * scale).round() as i32;
            let margin_px = (margin * scale).round() as i32;
            let work = info.rcWork;
            let x = work.left + ((work.right - work.left) - w) / 2;
            let y = match position {
                IndicatorPosition::TopCenter => work.top + margin_px,
                IndicatorPosition::BottomCenter | IndicatorPosition::NearCursor => {
                    work.bottom - h - margin_px
                }
            };
            let (x, y) = clamp_to_work(x, y, w, h, &info.rcWork, (8.0 * scale).round() as i32);
            Some((x, y, w, h, dpi))
        }
    }

    unsafe fn near_cursor_rect(width: f64, height: f64) -> Option<(i32, i32, i32, i32, u32)> {
        unsafe {
            // Prefer the active text caret (`GetGUIThreadInfo` + `ClientToScreen`),
            // falling back to the mouse pointer (`GetCursorPos`).
            let caret = caret_anchor();
            let (top, mut bottom) = match caret {
                Some(anchor) => anchor,
                None => {
                    let mut pt = POINT::default();
                    GetCursorPos(&mut pt).ok()?;
                    (pt, pt)
                }
            };
            let monitor = MonitorFromPoint(bottom, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let dpi = dx.max(96);
            let scale = dpi as f64 / 96.0;
            let w = (width * scale).round() as i32;
            let h = (height * scale).round() as i32;
            if caret.is_none() {
                bottom.y += (16.0 * scale).round() as i32; // Below the pointer itself.
            }
            let gap = (12.0 * scale).round() as i32;
            let pad = (8.0 * scale).round() as i32;
            let work = info.rcWork;
            let x = bottom.x - w / 2;
            let below = bottom.y + gap;
            let y = if below + h <= work.bottom - pad {
                below
            } else {
                top.y - h - gap
            };
            let (x, y) = clamp_to_work(x, y, w, h, &work, pad);
            Some((x, y, w, h, dpi))
        }
    }

    unsafe fn caret_anchor() -> Option<(POINT, POINT)> {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return None;
            }
            let tid = GetWindowThreadProcessId(fg, None);
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let found =
                (tid != 0 && GetGUIThreadInfo(tid, &mut gui).is_ok() && !gui.hwndCaret.0.is_null())
                    || {
                        gui = GUITHREADINFO {
                            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                            ..Default::default()
                        };
                        GetGUIThreadInfo(0, &mut gui).is_ok()
                            && !gui.hwndCaret.0.is_null()
                            && GetAncestor(gui.hwndCaret, GA_ROOT) == fg
                    };
            if !found {
                return None;
            }
            // Reject Chromium/Electron/VS Code dummy caret hosts which frequently
            // report stale or (0, 0) coordinates, falling back cleanly to GetCursorPos.
            let mut class_buf = [0u16; 64];
            let class_len = GetClassNameW(gui.hwndCaret, &mut class_buf) as usize;
            if class_len > 0 {
                let class = String::from_utf16_lossy(&class_buf[..class_len]);
                if class.starts_with("Chrome_") {
                    return None;
                }
            }
            let rc = gui.rcCaret;
            if (rc.bottom - rc.top) < 4 {
                return None;
            }
            let mut client = RECT::default();
            if GetClientRect(gui.hwndCaret, &mut client).is_err() {
                return None;
            }
            if rc.left < client.left
                || rc.left > client.right
                || rc.top < client.top
                || rc.bottom > client.bottom
            {
                return None;
            }
            if rc.left == 0 && rc.top == 0 && !gui.flags.contains(GUI_CARETBLINKING) {
                return None;
            }
            let mut top = POINT {
                x: rc.left,
                y: rc.top,
            };
            let mut bottom = POINT {
                x: rc.left,
                y: rc.bottom,
            };
            if !ClientToScreen(gui.hwndCaret, &mut top).as_bool()
                || !ClientToScreen(gui.hwndCaret, &mut bottom).as_bool()
            {
                return None;
            }
            Some((top, bottom))
        }
    }

    fn clamp_to_work(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        work: &windows::Win32::Foundation::RECT,
        pad: i32,
    ) -> (i32, i32) {
        let min_x = work.left + pad;
        let max_x = (work.right - w - pad).max(min_x);
        let min_y = work.top + pad;
        let max_y = (work.bottom - h - pad).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    }

    pub fn show_at_position(
        raw: isize,
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
    ) {
        let hwnd = HWND(raw as *mut _);
        unsafe {
            let Some((x, y, w, h, dpi)) = compute_rect(width, height, margin, position) else {
                return;
            };
            // Mixed-DPI multi-monitor fix: when moving onto a monitor with a
            // different DPI, first move while hidden so Windows delivers and
            // absorbs WM_DPICHANGED, then apply the exact physical bounds and
            // reveal in one atomic SWP_SHOWWINDOW pass.
            let current_dpi = GetDpiForWindow(hwnd);
            if current_dpi != 0 && current_dpi != dpi {
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            }
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    pub fn hide(raw: isize) {
        unsafe {
            let _ = ShowWindow(HWND(raw as *mut _), SW_HIDE);
        }
    }
}

#[cfg(any(target_os = "linux", test))]
mod placement {
    use crate::settings::IndicatorPosition;

    #[derive(Debug, Clone, Copy)]
    pub struct WorkRect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
        pub scale: f64,
    }

    pub fn compute_position(
        rect: &WorkRect,
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
        pointer: Option<(i32, i32)>,
    ) -> (i32, i32) {
        let scale = if rect.scale.is_finite() && rect.scale > 0.0 {
            rect.scale
        } else {
            1.0
        };
        let w = (width * scale).round() as i32;
        let h = (height * scale).round() as i32;
        let margin_px = (margin * scale).round() as i32;
        let pad = (8.0 * scale).round() as i32;

        let (x, y) = if position == IndicatorPosition::NearCursor
            && let Some((px, py)) = pointer
        {
            let gap = (12.0 * scale).round() as i32;
            let x = px - w / 2;
            let below = py + (16.0 * scale).round() as i32 + gap;
            let y = if below + h <= rect.bottom - pad {
                below
            } else {
                py - h - gap
            };
            (x, y)
        } else {
            let x = rect.left + ((rect.right - rect.left) - w) / 2;
            let y = match position {
                IndicatorPosition::TopCenter => rect.top + margin_px,
                IndicatorPosition::BottomCenter | IndicatorPosition::NearCursor => {
                    rect.bottom - h - margin_px
                }
            };
            (x, y)
        };

        clamp_to_work(x, y, w, h, rect, pad)
    }

    fn clamp_to_work(x: i32, y: i32, w: i32, h: i32, work: &WorkRect, pad: i32) -> (i32, i32) {
        let min_x = work.left + pad;
        let max_x = (work.right - w - pad).max(min_x);
        let min_y = work.top + pad;
        let max_y = (work.bottom - h - pad).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    }
}

#[cfg(target_os = "linux")]
mod linux_overlay {
    use super::placement::{WorkRect, compute_position};
    use crate::ipc::DisplayServer;
    use crate::platform::linux::session::display_server;
    use crate::settings::IndicatorPosition;
    use std::cell::RefCell;
    use tauri::{Monitor, PhysicalPosition, Runtime, WebviewWindow};

    /// Show and place the non-focusable, click-through overlay on Linux (X11 & Wayland).
    ///
    /// Uses Tauri's cross-platform GTK window hints (`focusable(false)`, `always_on_top(true)`,
    /// `set_ignore_cursor_events(true)`) together with `set_position`. The bar goes to the
    /// monitor of the window being dictated into, or near the pointer when asked to.
    pub fn show_at_position<R: Runtime>(
        window: &WebviewWindow<R>,
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
    ) {
        let _ = window.set_focusable(false);
        let _ = window.set_always_on_top(true);

        // Under Wayland, XWayland only sees the pointer over X11 surfaces.
        let pointer = (display_server() == DisplayServer::X11)
            .then(|| with_x11(X11::pointer))
            .flatten();
        let anchor = if position == IndicatorPosition::NearCursor {
            pointer.or_else(|| with_x11(X11::active_window_center))
        } else {
            with_x11(X11::active_window_center).or(pointer)
        };
        let place = target_monitor(window, anchor).map(|monitor| {
            let rect = monitor_work_rect(&monitor);
            let (x, y) = compute_position(&rect, width, height, margin, position, pointer);
            PhysicalPosition::new(x, y)
        });
        if let Some(place) = place {
            let _ = window.set_position(place);
        }

        let _ = window.show();
        // Window managers may place a window and reset its hints when mapping it.
        if let Some(place) = place {
            let _ = window.set_position(place);
        }
        let _ = window.set_skip_taskbar(true);
        // On Linux (GTK/tao), `set_ignore_cursor_events` requires a realized GDK window;
        // calling it before `show()` panics inside tao's GTK callback.
        let _ = window.set_ignore_cursor_events(true);
    }

    /// Connection to the X server (XWayland included), kept between takes.
    struct X11 {
        conn: x11rb::rust_connection::RustConnection,
        root: u32,
        active_window: u32,
    }

    /// Run `query` on the connection of the UI thread, opened on first use. A
    /// failed query drops it, so that the next one starts afresh.
    fn with_x11<T>(
        query: impl Fn(&X11) -> Result<Option<T>, x11rb::errors::ReplyError>,
    ) -> Option<T> {
        thread_local! {
            static X11_CONNECTION: RefCell<Option<X11>> = const { RefCell::new(None) };
        }
        X11_CONNECTION.with_borrow_mut(|slot| {
            if slot.is_none() {
                *slot = X11::connect();
            }
            match query(slot.as_ref()?) {
                Ok(found) => found,
                // The window closed meanwhile; the connection is fine.
                Err(x11rb::errors::ReplyError::X11Error(_)) => None,
                Err(_) => {
                    *slot = None;
                    None
                }
            }
        })
    }

    impl X11 {
        fn connect() -> Option<Self> {
            use x11rb::connection::Connection;
            use x11rb::protocol::xproto::ConnectionExt;
            std::env::var_os("DISPLAY").filter(|display| !display.is_empty())?;
            let (conn, screen) = x11rb::connect(None).ok()?;
            let root = conn.setup().roots.get(screen)?.root;
            let active_window = conn
                .intern_atom(false, b"_NET_ACTIVE_WINDOW")
                .ok()?
                .reply()
                .ok()?
                .atom;
            Some(Self {
                conn,
                root,
                active_window,
            })
        }

        fn pointer(&self) -> Result<Option<(i32, i32)>, x11rb::errors::ReplyError> {
            use x11rb::protocol::xproto::ConnectionExt;
            let reply = self.conn.query_pointer(self.root)?.reply()?;
            Ok(Some((i32::from(reply.root_x), i32::from(reply.root_y))))
        }

        /// `None` when the focus is on no X11 window (a native Wayland one).
        fn active_window_center(&self) -> Result<Option<(i32, i32)>, x11rb::errors::ReplyError> {
            use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
            let property = self
                .conn
                .get_property(false, self.root, self.active_window, AtomEnum::WINDOW, 0, 1)?
                .reply()?;
            let window = property.value32().and_then(|mut value| value.next());
            let Some(window) = window.filter(|&window| window != 0) else {
                return Ok(None);
            };
            let size = self.conn.get_geometry(window)?.reply()?;
            let origin = self
                .conn
                .translate_coordinates(window, self.root, 0, 0)?
                .reply()?;
            Ok(Some((
                i32::from(origin.dst_x) + i32::from(size.width) / 2,
                i32::from(origin.dst_y) + i32::from(size.height) / 2,
            )))
        }
    }

    fn target_monitor<R: Runtime>(
        window: &WebviewWindow<R>,
        anchor: Option<(i32, i32)>,
    ) -> Option<Monitor> {
        if let Some((px, py)) = anchor
            && let Ok(monitors) = window.available_monitors()
            && let Some(found) = monitors.into_iter().find(|m| monitor_contains(m, px, py))
        {
            return Some(found);
        }
        window
            .current_monitor()
            .ok()
            .flatten()
            .or_else(|| window.primary_monitor().ok().flatten())
            .or_else(|| {
                window
                    .available_monitors()
                    .ok()
                    .and_then(|list| list.into_iter().next())
            })
    }

    fn monitor_contains(m: &Monitor, x: i32, y: i32) -> bool {
        let pos = m.position();
        let size = m.size();
        let right = pos.x.saturating_add(size.width.min(i32::MAX as u32) as i32);
        let bottom = pos
            .y
            .saturating_add(size.height.min(i32::MAX as u32) as i32);
        x >= pos.x && x < right && y >= pos.y && y < bottom
    }

    fn monitor_work_rect(m: &Monitor) -> WorkRect {
        let work = m.work_area();
        let (left, top, width, height) = if work.size.width > 0 && work.size.height > 0 {
            (
                work.position.x,
                work.position.y,
                work.size.width,
                work.size.height,
            )
        } else {
            let pos = m.position();
            let size = m.size();
            (pos.x, pos.y, size.width, size.height)
        };
        WorkRect {
            left,
            top,
            right: left.saturating_add(width.min(i32::MAX as u32) as i32),
            bottom: top.saturating_add(height.min(i32::MAX as u32) as i32),
            scale: m.scale_factor().max(1.0),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
mod mac_placement {
    use crate::settings::IndicatorPosition;

    /// Logical-point rectangle in Cocoa bottom-left screen coordinates (`+Y` up).
    #[derive(Debug, Clone, Copy)]
    pub struct CocoaRect {
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
    }

    impl CocoaRect {
        pub fn contains(self, px: f64, py: f64) -> bool {
            px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
        }
    }

    /// Anchor point in Cocoa bottom-left screen coordinates.
    #[derive(Debug, Clone, Copy)]
    pub enum CocoaAnchor {
        /// Text caret bounding span (`x` horizontal center, `top_y` >= `bottom_y`).
        Caret { x: f64, top_y: f64, bottom_y: f64 },
        /// Mouse cursor location from `NSEvent::mouseLocation()`.
        Pointer { x: f64, y: f64 },
    }

    /// Convert a Quartz top-left logical rectangle `(cx, cy, cw, ch)` into a
    /// Cocoa bottom-left anchor using the primary display's height (`screens[0]`).
    pub fn quartz_caret_to_cocoa(
        cx: f64,
        cy: f64,
        cw: f64,
        ch: f64,
        primary_height: f64,
    ) -> CocoaAnchor {
        let top_y = primary_height - cy;
        let bottom_y = primary_height - (cy + ch);
        CocoaAnchor::Caret {
            x: cx + cw / 2.0,
            top_y,
            bottom_y,
        }
    }

    /// Compute the bottom-left Cocoa origin `(x, y)` for the overlay window,
    /// clamped inside `visible` (`NSScreen::visibleFrame()`).
    pub fn compute_cocoa_origin(
        visible: CocoaRect,
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
        anchor: Option<CocoaAnchor>,
    ) -> (f64, f64) {
        let pad = 8.0;
        let gap = 12.0;

        let (x, y) = if position == IndicatorPosition::NearCursor
            && let Some(anchor) = anchor
        {
            match anchor {
                CocoaAnchor::Caret { x, top_y, bottom_y } => {
                    let ox = x - width / 2.0;
                    let below = bottom_y - gap - height;
                    let oy = if below >= visible.y + pad {
                        below
                    } else {
                        top_y + gap
                    };
                    (ox, oy)
                }
                CocoaAnchor::Pointer { x, y } => {
                    let ox = x - width / 2.0;
                    let below = y - 16.0 - gap - height;
                    let oy = if below >= visible.y + pad {
                        below
                    } else {
                        y + gap
                    };
                    (ox, oy)
                }
            }
        } else {
            let ox = visible.x + (visible.width - width) / 2.0;
            let oy = match position {
                IndicatorPosition::TopCenter => visible.y + visible.height - height - margin,
                IndicatorPosition::BottomCenter | IndicatorPosition::NearCursor => {
                    visible.y + margin
                }
            };
            (ox, oy)
        };

        let min_x = visible.x + pad;
        let max_x = (visible.x + visible.width - width - pad).max(min_x);
        let min_y = visible.y + pad;
        let max_y = (visible.y + visible.height - height - pad).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    }
}

#[cfg(target_os = "macos")]
mod mac_overlay {
    use super::mac_placement::{
        CocoaAnchor, CocoaRect, compute_cocoa_origin, quartz_caret_to_cocoa,
    };
    use crate::settings::IndicatorPosition;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSEvent, NSScreen, NSStatusWindowLevel, NSWindow, NSWindowCollectionBehavior,
    };
    use objc2_foundation::NSPoint;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauri::{Runtime, WebviewWindow};

    /// Counts the requests to show or hide the only overlay window.
    static REQUEST: AtomicU64 = AtomicU64::new(0);

    pub fn next_request() -> u64 {
        REQUEST.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn is_current(request: u64) -> bool {
        REQUEST.load(Ordering::Acquire) == request
    }

    fn ns_window_ref<R: Runtime>(window: &WebviewWindow<R>) -> Option<&NSWindow> {
        let raw = window.ns_window().ok()?;
        if raw.is_null() {
            return None;
        }
        // SAFETY: `window.ns_window()` returns a valid `NSWindow *` owned by
        // the live `WebviewWindow`, and every caller runs on the main thread.
        Some(unsafe { &*raw.cast::<NSWindow>() })
    }

    fn to_cocoa_rect(rect: objc2_foundation::NSRect) -> CocoaRect {
        CocoaRect {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        }
    }

    /// Configure the floating overlay `NSWindow` so it stays above full-screen
    /// apps across every Space, never steals focus, never shows a shadow, and
    /// lets all mouse clicks pass straight through.
    pub fn configure<R: Runtime>(window: &WebviewWindow<R>) {
        let Some(ns_window) = ns_window_ref(window) else {
            return;
        };
        ns_window.setLevel(NSStatusWindowLevel);
        ns_window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                // Also the full-screen Spaces of other applications (macOS 13+).
                | NSWindowCollectionBehavior::CanJoinAllApplications
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        ns_window.setHidesOnDeactivate(false);
        // Hiding Sambler (Cmd+H) or the others must not hide a dictation.
        ns_window.setCanHide(false);
        ns_window.setIgnoresMouseEvents(true);
        ns_window.setHasShadow(false);
    }

    /// Position and show the overlay without activating the window or stealing
    /// focus from the target field (`orderFrontRegardless`, never `window.show()`).
    /// `caret` is where the text goes, in Quartz points, when known.
    pub fn show_at_position<R: Runtime>(
        window: &WebviewWindow<R>,
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
        caret: Option<(f64, f64, f64, f64)>,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(ns_window) = ns_window_ref(window) else {
            return;
        };
        ns_window.setLevel(NSStatusWindowLevel);
        ns_window.setIgnoresMouseEvents(true);
        if let Some((x, y)) = compute_screen_origin(mtm, width, height, margin, position, caret) {
            ns_window.setFrameOrigin(NSPoint { x, y });
        }
        ns_window.orderFrontRegardless();
    }

    pub fn hide<R: Runtime>(window: &WebviewWindow<R>) {
        if let Some(ns_window) = ns_window_ref(window) {
            ns_window.orderOut(None);
        }
    }

    fn compute_screen_origin(
        mtm: MainThreadMarker,
        width: f64,
        height: f64,
        margin: f64,
        position: IndicatorPosition,
        caret: Option<(f64, f64, f64, f64)>,
    ) -> Option<(f64, f64)> {
        let screens = NSScreen::screens(mtm);
        let primary_height = screens
            .firstObject()
            .or_else(|| NSScreen::mainScreen(mtm))?
            .frame()
            .size
            .height;

        let mouse = NSEvent::mouseLocation();
        let near_cursor = position == IndicatorPosition::NearCursor;
        let (anchor, probe_pt) = match caret.filter(|_| near_cursor) {
            Some((cx, cy, cw, ch)) => {
                let caret = quartz_caret_to_cocoa(cx, cy, cw, ch, primary_height);
                let pt = match caret {
                    CocoaAnchor::Caret { x, bottom_y, .. } => (x, bottom_y),
                    CocoaAnchor::Pointer { x, y } => (x, y),
                };
                (Some(caret), pt)
            }
            None => (
                near_cursor.then_some(CocoaAnchor::Pointer {
                    x: mouse.x,
                    y: mouse.y,
                }),
                (mouse.x, mouse.y),
            ),
        };

        let probed = || {
            screens
                .iter()
                .find(|screen| to_cocoa_rect(screen.frame()).contains(probe_pt.0, probe_pt.1))
        };
        // The main screen is the one of the active window, where the text goes.
        let active = || NSScreen::mainScreen(mtm);
        let screen = if near_cursor {
            probed().or_else(active)
        } else {
            active().or_else(probed)
        }
        .or_else(|| screens.firstObject())?;
        let visible = to_cocoa_rect(screen.visibleFrame());

        Some(compute_cocoa_origin(
            visible, width, height, margin, position, anchor,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::mac_placement::{
        CocoaAnchor, CocoaRect, compute_cocoa_origin, quartz_caret_to_cocoa,
    };
    use super::placement::{WorkRect, compute_position};
    use super::{HEIGHT, MARGIN, WIDTH};
    use crate::settings::IndicatorPosition;

    #[test]
    fn linux_overlay_placement_centers_and_clamps_across_positions() {
        let rect = WorkRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            scale: 1.0,
        };
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::BottomCenter,
                None
            ),
            (750, 994)
        );
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::TopCenter,
                None
            ),
            (750, 10)
        );
        // NearCursor without pointer falls back to BottomCenter.
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                None
            ),
            (750, 994)
        );
        // NearCursor with pointer places below pointer when room permits.
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                Some((600, 400))
            ),
            (390, 428)
        );
        // NearCursor near bottom edge flips above pointer and clamps horizontally.
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                Some((20, 1060))
            ),
            (8, 972)
        );
    }

    #[test]
    fn linux_overlay_placement_respects_hidpi_scale() {
        let rect = WorkRect {
            left: 1920,
            top: 0,
            right: 5760,
            bottom: 2160,
            scale: 2.0,
        };
        // Scaled size: 840x152, margin: 20 -> x = 1920 + (3840 - 840)/2 = 3420, y = 2160 - 152 - 20 = 1988
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::BottomCenter,
                None
            ),
            (3420, 1988)
        );
        // The offset below the pointer follows the scale too: 32 + 24.
        assert_eq!(
            compute_position(
                &rect,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                Some((3000, 1000))
            ),
            (2580, 1056)
        );
    }

    #[test]
    fn macos_overlay_placement_handles_cocoa_coords_caret_and_clamping() {
        // 1440x900 display with 25pt menu bar at top and 60pt Dock at bottom.
        let visible = CocoaRect {
            x: 0.0,
            y: 60.0,
            width: 1440.0,
            height: 815.0,
        };
        assert!(visible.contains(720.0, 400.0));
        assert!(!visible.contains(720.0, 20.0));
        assert!(!visible.contains(1440.0, 400.0));
        assert_eq!(
            compute_cocoa_origin(
                visible,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::BottomCenter,
                None
            ),
            (510.0, 70.0)
        );
        // TopCenter: visible.y + visible.height - HEIGHT - MARGIN = 875 - 76 - 10 = 789
        assert_eq!(
            compute_cocoa_origin(
                visible,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::TopCenter,
                None
            ),
            (510.0, 789.0)
        );
        // Quartz caret at (700, 300, 2, 20) on 900pt primary screen:
        // top_y = 600, bottom_y = 580 -> below = 580 - 12 - 76 = 492, x = 701 - 210 = 491.
        let caret = quartz_caret_to_cocoa(700.0, 300.0, 2.0, 20.0, 900.0);
        assert_eq!(
            compute_cocoa_origin(
                visible,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                Some(caret)
            ),
            (491.0, 492.0)
        );
        // Caret right above the Dock (Quartz y = 800, h = 20 -> bottom_y = 80, top_y = 100):
        // below = 80 - 12 - 76 = -8 < 68 -> flips above caret: 100 + 12 = 112.
        let near_dock = quartz_caret_to_cocoa(20.0, 800.0, 2.0, 20.0, 900.0);
        assert_eq!(
            compute_cocoa_origin(
                visible,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                Some(near_dock)
            ),
            (8.0, 112.0)
        );
        // Pointer fallback in Cocoa coords at (500, 500): below = 500 - 16 - 12 - 76 = 396.
        assert_eq!(
            compute_cocoa_origin(
                visible,
                WIDTH,
                HEIGHT,
                MARGIN,
                IndicatorPosition::NearCursor,
                Some(CocoaAnchor::Pointer { x: 500.0, y: 500.0 })
            ),
            (290.0, 396.0)
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_overlay_never_gets_a_taskbar_button() {
        use windows::Win32::UI::WindowsAndMessaging::{
            WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        let before = (WS_EX_APPWINDOW.0 | WS_EX_LAYERED.0) as isize;
        let after = super::win::tool_window_style(before);
        assert_eq!(
            after,
            (WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize
        );
        assert_eq!(super::win::tool_window_style(after), after);
    }
}
