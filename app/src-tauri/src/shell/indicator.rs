//! Native dictation capsule: a small topmost Win32 window that never takes
//! the focus (WS_EX_NOACTIVATE, SWP_NOACTIVATE, MA_NOACTIVATE) and lets clicks
//! through, so the caret stays in the target field. It shows a text label and
//! a shape for every state (never color alone), plus a level bar while listening.
//! Placed at the bottom center of the work area of the foreground window's
//! monitor, scaled for that monitor's DPI. Actions live in the main window and
//! the tray menu.

use super::relay::Capsule;
use crate::i18n::Locale;
use crate::settings::IndicatorPosition;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU8, AtomicU32, Ordering};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_HIGHLIGHT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateRoundRectRgn,
    CreateSolidBrush, DEFAULT_CHARSET, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, Ellipse, EndPaint, FF_DONTCARE, FW_SEMIBOLD, FillRect, GetSysColor, HDC, HFONT,
    HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, Polygon, Rectangle, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_TOPMOST, LWA_ALPHA,
    MA_NOACTIVATE, MSG, PostMessageW, RegisterClassExW, SPI_GETHIGHCONTRAST, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage,
    WM_APP, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

const WM_CAPSULE_UPDATE: u32 = WM_APP + 1;
const WM_CAPSULE_LEVEL: u32 = WM_APP + 2;
const WM_CAPSULE_REPAINT: u32 = WM_APP + 3;

static STATE: AtomicU8 = AtomicU8::new(0);
static POSITION: AtomicU8 = AtomicU8::new(0);
static LOCALE: AtomicU8 = AtomicU8::new(0);
static LEVEL: AtomicU32 = AtomicU32::new(0);

fn locale_code(locale: Locale) -> u8 {
    match locale {
        Locale::Fr => 0,
        Locale::En => 1,
    }
}

fn current_locale() -> Locale {
    match LOCALE.load(Ordering::Relaxed) {
        1 => Locale::En,
        _ => Locale::Fr,
    }
}

fn position_code(pos: IndicatorPosition) -> u8 {
    match pos {
        IndicatorPosition::BottomCenter => 0,
        IndicatorPosition::TopCenter => 1,
        IndicatorPosition::NearCursor => 2,
    }
}

fn current_position() -> IndicatorPosition {
    match POSITION.load(Ordering::Relaxed) {
        1 => IndicatorPosition::TopCenter,
        2 => IndicatorPosition::NearCursor,
        _ => IndicatorPosition::BottomCenter,
    }
}

const ALL: [Capsule; 21] = [
    Capsule::Hidden,
    Capsule::Preparing,
    Capsule::Listening,
    Capsule::Processing,
    Capsule::Inserted,
    Capsule::CopiedToClipboard,
    Capsule::WaitingForField,
    Capsule::CheckField,
    Capsule::KeptInSambler,
    Capsule::NoText,
    Capsule::Cancelled,
    Capsule::Interrupted,
    Capsule::Unavailable,
    Capsule::Refused,
    Capsule::RefusedSelection,
    Capsule::RefusedProtected,
    Capsule::RefusedUncertain,
    Capsule::RefusedPending,
    Capsule::RefusedConsent,
    Capsule::RefusedMicrophone,
    Capsule::RefusedLocked,
];

fn code(c: Capsule) -> u8 {
    ALL.iter().position(|x| *x == c).unwrap_or(0) as u8
}

fn current() -> Capsule {
    ALL.get(STATE.load(Ordering::Relaxed) as usize)
        .copied()
        .unwrap_or(Capsule::Hidden)
}

#[derive(Clone)]
pub struct Indicator {
    hwnd: Arc<AtomicIsize>,
}

impl Indicator {
    pub fn spawn() -> Self {
        let hwnd = Arc::new(AtomicIsize::new(0));
        let slot = hwnd.clone();
        let _ = std::thread::Builder::new()
            .name("sambler-capsule".into())
            .spawn(move || unsafe { run(slot) });
        Self { hwnd }
    }

    fn post(&self, msg: u32) {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn show(&self, capsule: Capsule, position: IndicatorPosition) {
        STATE.store(code(capsule), Ordering::Relaxed);
        POSITION.store(position_code(position), Ordering::Relaxed);
        self.post(WM_CAPSULE_UPDATE);
    }

    pub fn update_state_only(&self, capsule: Capsule) {
        STATE.store(code(capsule), Ordering::Relaxed);
        self.post(WM_CAPSULE_REPAINT);
    }

    pub fn set_locale(&self, locale: Locale) {
        let next = locale_code(locale);
        if LOCALE.swap(next, Ordering::Relaxed) != next && current() != Capsule::Hidden {
            self.post(WM_CAPSULE_REPAINT);
        }
    }

    pub fn level(&self, level: f32) {
        LEVEL.store(level.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        if current() == Capsule::Listening {
            self.post(WM_CAPSULE_LEVEL);
        }
    }
}

unsafe fn run(slot: Arc<AtomicIsize>) {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let class = w!("SamblerCapsule");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            // Only a layered and transparent window lets clicks through to other
            // processes. It stays fully opaque and is painted by WM_PAINT.
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class,
            w!("Sambler capsule"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        // A layered window stays invisible until its attributes are set.
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        slot.store(hwnd.0 as isize, Ordering::Release);
        // The first take may have been announced before this window existed.
        if current() != Capsule::Hidden {
            let _ = PostMessageW(Some(hwnd), WM_CAPSULE_UPDATE, WPARAM(0), LPARAM(0));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct Palette {
    background: COLORREF,
    text: COLORREF,
    accent: COLORREF,
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

unsafe fn palette() -> Palette {
    unsafe {
        let mut hc = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let high_contrast = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && hc.dwFlags.contains(HCF_HIGHCONTRASTON);
        if high_contrast {
            Palette {
                background: COLORREF(GetSysColor(COLOR_WINDOW)),
                text: COLORREF(GetSysColor(COLOR_WINDOWTEXT)),
                accent: COLORREF(GetSysColor(COLOR_HIGHLIGHT)),
            }
        } else {
            Palette {
                background: rgb(32, 32, 36),
                text: rgb(245, 245, 247),
                accent: rgb(96, 205, 255),
            }
        }
    }
}

/// Size, position, and target DPI for the current state, in physical pixels.
fn layout() -> Option<(i32, i32, i32, i32, u32)> {
    super::overlay::win::compute_rect(380.0, 44.0, 40.0, current_position())
}

unsafe fn apply_round_region(hwnd: HWND, w: i32, h: i32) {
    unsafe {
        let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, h, h);
        // SetWindowRgn takes ownership of `region` only when it succeeds (non-zero).
        if !region.0.is_null() && SetWindowRgn(hwnd, Some(region), false) == 0 {
            let _ = DeleteObject(HGDIOBJ::from(region));
        }
    }
}

static SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi != 0 {
                    SCALE_BITS.store((new_dpi as f32 / 96.0).to_bits(), Ordering::Relaxed);
                }
                if lparam.0 != 0 {
                    let suggested = *(lparam.0 as *const RECT);
                    let w = (suggested.right - suggested.left).max(1);
                    let h = (suggested.bottom - suggested.top).max(1);
                    apply_round_region(hwnd, w, h);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        suggested.left,
                        suggested.top,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                LRESULT(0)
            }
            WM_CAPSULE_UPDATE => {
                if current() == Capsule::Hidden {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                } else if let Some((x, y, w, h, dpi)) = layout() {
                    let scale = dpi as f32 / 96.0;
                    SCALE_BITS.store(scale.to_bits(), Ordering::Relaxed);
                    // Mixed-DPI multi-monitor fix: when moving onto a monitor with a
                    // different DPI, move while hidden first so Windows delivers and
                    // absorbs WM_DPICHANGED before applying the round region and reveal.
                    let current_dpi = GetDpiForWindow(hwnd);
                    if current_dpi != 0 && current_dpi != dpi {
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
                        SCALE_BITS.store(scale.to_bits(), Ordering::Relaxed);
                    }
                    apply_round_region(hwnd, w, h);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                LRESULT(0)
            }
            WM_CAPSULE_REPAINT => {
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }
            WM_CAPSULE_LEVEL => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// The label font for `scale`, kept until the DPI changes. Only the capsule
/// thread paints.
unsafe fn label_font(scale: f32) -> HFONT {
    thread_local! {
        static FONT: Cell<(u32, HFONT)> = const { Cell::new((0, HFONT(std::ptr::null_mut()))) };
    }
    unsafe {
        let (bits, font) = FONT.get();
        if !font.0.is_null() && bits == scale.to_bits() {
            return font;
        }
        if !font.0.is_null() {
            let _ = DeleteObject(HGDIOBJ::from(font));
        }
        let font = CreateFontW(
            -(15.0 * scale) as i32,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            w!("Segoe UI Variable Text"),
        );
        FONT.set((scale.to_bits(), font));
        font
    }
}

/// Draw off screen, then copy in one go: the level bar repaints up to 60 times
/// a second and must not flicker.
unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let screen = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, client.right.max(1), client.bottom.max(1));
        if memory.0.is_null() || bitmap.0.is_null() {
            draw(screen, client, current());
        } else {
            let previous = SelectObject(memory, HGDIOBJ::from(bitmap));
            draw(memory, client, current());
            let _ = BitBlt(
                screen,
                0,
                0,
                client.right,
                client.bottom,
                Some(memory),
                0,
                0,
                SRCCOPY,
            );
            SelectObject(memory, previous);
        }
        if !bitmap.0.is_null() {
            let _ = DeleteObject(HGDIOBJ::from(bitmap));
        }
        if !memory.0.is_null() {
            let _ = DeleteDC(memory);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn draw(hdc: HDC, client: RECT, state: Capsule) {
    unsafe {
        let scale = f32::from_bits(SCALE_BITS.load(Ordering::Relaxed));
        let s = |v: f32| (v * scale) as i32;
        let colors = palette();

        let background = CreateSolidBrush(colors.background);
        FillRect(hdc, &client, background);
        let _ = DeleteObject(HGDIOBJ::from(background));

        // Shape per state (not color alone): filled dot = listening, ring =
        // preparing, three dots = processing, triangle = warning, square = done.
        let accent = CreateSolidBrush(colors.accent);
        let old_brush = SelectObject(hdc, HGDIOBJ::from(accent));
        let cx = s(22.0);
        let cy = client.bottom / 2;
        match state {
            Capsule::Listening => {
                let r = s(7.0);
                let _ = Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
            }
            Capsule::Preparing => {
                let r = s(7.0);
                let _ = Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
                let inner = CreateSolidBrush(colors.background);
                SelectObject(hdc, HGDIOBJ::from(inner));
                let r2 = s(4.0);
                let _ = Ellipse(hdc, cx - r2, cy - r2, cx + r2, cy + r2);
                SelectObject(hdc, HGDIOBJ::from(accent));
                let _ = DeleteObject(HGDIOBJ::from(inner));
            }
            Capsule::Processing => {
                for i in -1..=1 {
                    let x = cx + i * s(6.0);
                    let r = s(2.5);
                    let _ = Ellipse(hdc, x - r, cy - r, x + r, cy + r);
                }
            }
            Capsule::Interrupted
            | Capsule::Unavailable
            | Capsule::Refused
            | Capsule::RefusedSelection
            | Capsule::RefusedProtected
            | Capsule::RefusedUncertain
            | Capsule::RefusedPending
            | Capsule::RefusedConsent
            | Capsule::RefusedMicrophone
            | Capsule::RefusedLocked
            | Capsule::CheckField => {
                let points = [
                    windows::Win32::Foundation::POINT {
                        x: cx,
                        y: cy - s(8.0),
                    },
                    windows::Win32::Foundation::POINT {
                        x: cx + s(8.0),
                        y: cy + s(7.0),
                    },
                    windows::Win32::Foundation::POINT {
                        x: cx - s(8.0),
                        y: cy + s(7.0),
                    },
                ];
                let _ = Polygon(hdc, &points);
            }
            _ => {
                let r = s(6.0);
                let _ = Rectangle(hdc, cx - r, cy - r, cx + r, cy + r);
            }
        }
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ::from(accent));

        // Label.
        let old_font = SelectObject(hdc, HGDIOBJ::from(label_font(scale)));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, colors.text);
        let mut label: Vec<u16> = state.label(current_locale()).encode_utf16().collect();
        let right = if state == Capsule::Listening {
            client.right - s(80.0)
        } else {
            client.right - s(12.0)
        };
        let mut text_rect = RECT {
            left: s(40.0),
            top: 0,
            right,
            bottom: client.bottom,
        };
        // A layered window is painted even while hidden, with no label then:
        // `DrawTextW` reads the pointer of an empty buffer and crashes.
        if !label.is_empty() {
            DrawTextW(
                hdc,
                &mut label,
                &mut text_rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
        }
        SelectObject(hdc, old_font);

        // Level bar while listening.
        if state == Capsule::Listening {
            let level = f32::from_bits(LEVEL.load(Ordering::Relaxed)).clamp(0.0, 1.0);
            let left = client.right - s(72.0);
            let width = s(56.0);
            let track = RECT {
                left,
                top: cy - s(3.0),
                right: left + width,
                bottom: cy + s(3.0),
            };
            let track_brush = CreateSolidBrush(rgb(90, 90, 96));
            FillRect(hdc, &track, track_brush);
            let _ = DeleteObject(HGDIOBJ::from(track_brush));
            let fill = RECT {
                right: left + (width as f32 * level) as i32,
                ..track
            };
            let fill_brush = CreateSolidBrush(colors.accent);
            FillRect(hdc, &fill, fill_brush);
            let _ = DeleteObject(HGDIOBJ::from(fill_brush));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, IsWindowVisible,
    };

    fn eventually(what: &str, check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_state_set_before_the_window_exists_is_shown_and_lets_clicks_through() {
        // Shown at once, usually before the thread has created its window.
        let indicator = Indicator::spawn();
        indicator.show(Capsule::RefusedLocked, IndicatorPosition::BottomCenter);
        eventually("window", || indicator.hwnd.load(Ordering::Acquire) != 0);
        let hwnd = HWND(indicator.hwnd.load(Ordering::Acquire) as *mut _);
        // A locked desktop or a session without a monitor has nowhere to show it.
        if layout().is_some() {
            eventually("visible", || unsafe { IsWindowVisible(hwnd).as_bool() });
        }
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0;
        assert_eq!(style & through, through);
        indicator.show(Capsule::Hidden, IndicatorPosition::BottomCenter);
        eventually("hidden", || unsafe { !IsWindowVisible(hwnd).as_bool() });
    }

    #[test]
    fn every_capsule_can_be_painted_even_hidden() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            assert!(!hdc.0.is_null());
            let client = RECT {
                left: 0,
                top: 0,
                right: 380,
                bottom: 44,
            };
            for capsule in ALL {
                draw(hdc, client, capsule);
                draw(hdc, RECT::default(), capsule);
            }
            let _ = DeleteDC(hdc);
        }
    }

    #[test]
    fn every_capsule_keeps_its_code() {
        for (index, capsule) in ALL.into_iter().enumerate() {
            assert_eq!(usize::from(code(capsule)), index);
        }
        assert_eq!(ALL.last(), Some(&Capsule::RefusedLocked));
    }
}
