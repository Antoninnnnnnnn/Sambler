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
        #[cfg(not(windows))]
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
        #[cfg(not(windows))]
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
        GetWindowThreadProcessId, HWND_TOPMOST, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
        SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    pub fn configure_tool_window(raw: isize) {
        let hwnd = HWND(raw as *mut _);
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let updated = ex | (WS_EX_TOOLWINDOW.0 as isize) | (WS_EX_NOACTIVATE.0 as isize);
            if updated != ex {
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated);
            }
        }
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
            let anchor = caret_anchor().or_else(|| {
                let mut pt = POINT::default();
                GetCursorPos(&mut pt).is_ok().then_some((
                    pt,
                    POINT {
                        x: pt.x,
                        y: pt.y + 16,
                    },
                ))
            })?;
            let (top, bottom) = anchor;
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
