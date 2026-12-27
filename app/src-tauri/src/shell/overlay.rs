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
    let window =
        WebviewWindowBuilder::new(app, OVERLAY_WINDOW, WebviewUrl::App("overlay.html".into()))
            .title("Sambler")
            .data_directory(webview_dir)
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
            .visible(false)
            .build()
            .ok()?;
    #[cfg(not(target_os = "linux"))]
    let _ = window.set_ignore_cursor_events(true);
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        win::configure_tool_window(hwnd.0 as isize);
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
        #[cfg(not(any(windows, target_os = "linux")))]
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
        #[cfg(not(any(windows, target_os = "linux")))]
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

#[cfg(test)]
mod tests {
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
