//! Linux display server (X11 / Wayland) and input capability detection.
//!
//! Every probe is cheap and bounded so `get_platform_info` never blocks: the
//! evdev probe reads world-readable sysfs capability bitmaps and checks access
//! rights without opening any device, and the portal probe runs on a
//! background thread behind a short timeout and a refreshable cache.

use crate::ipc::{DisplayServer, PlatformInfo, PlatformOs, WaylandInputMode};
use std::{
    env,
    ffi::CString,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

const KEY_ENTER: u16 = 28;
const KEY_A: u16 = 30;

/// Longest time a caller waits for the very first portal answer.
const PORTAL_FIRST_WAIT: Duration = Duration::from_millis(400);
/// Bound on one complete background portal probe.
const PORTAL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// Age after which a cached portal answer is refreshed in the background.
const PORTAL_CACHE_TTL: Duration = Duration::from_secs(30);

// ------------------------------------------------------------- display server

/// The display server of the current desktop session.
pub fn display_server() -> DisplayServer {
    let var = |name: &str| env::var(name).ok();
    classify_display_server(
        var("XDG_SESSION_TYPE").as_deref(),
        var("WAYLAND_DISPLAY").as_deref(),
        var("DISPLAY").as_deref(),
    )
}

fn classify_display_server(
    session_type: Option<&str>,
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
) -> DisplayServer {
    let present = |value: Option<&str>| value.is_some_and(|v| !v.trim().is_empty());
    match session_type
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("wayland") => DisplayServer::Wayland,
        Some("x11") => DisplayServer::X11,
        _ if present(wayland_display) => DisplayServer::Wayland,
        _ if present(x11_display) => DisplayServer::X11,
        _ => DisplayServer::Unknown,
    }
}

/// `true` when an X server (native or XWayland) is reachable through `DISPLAY`.
pub fn has_x11_display() -> bool {
    env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

// -------------------------------------------------------- low-level input access

/// `true` when at least one real keyboard under `/dev/input` can be read.
pub fn evdev_readable() -> bool {
    input_event_devices()
        .iter()
        .any(|device| device.has_any_key(&[KEY_ENTER, KEY_A]) && can_read(&device.path))
}

/// `true` when `/dev/uinput` itself can be opened for writing.
pub fn uinput_writable() -> bool {
    can_write(Path::new("/dev/uinput"))
}

/// `true` when some virtual keyboard can type for us (`uinput`, `ydotool`, `wtype`).
pub fn virtual_keyboard_available() -> bool {
    uinput_writable() || has_fallback_typer()
}

/// A usable `ydotool` (client and daemon socket) or `wtype` (Wayland only).
fn has_fallback_typer() -> bool {
    usable_ydotool_socket().is_some()
        || (display_server() == DisplayServer::Wayland && in_path("wtype"))
}

/// Socket of a running `ydotoold` that the installed `ydotool` may use.
pub(super) fn usable_ydotool_socket() -> Option<PathBuf> {
    in_path("ydotool")
        .then(|| {
            ydotool_sockets()
                .into_iter()
                .find(|path| is_socket(path) && can_write(path))
        })
        .flatten()
}

fn is_socket(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

fn ydotool_sockets() -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(4);
    if let Some(path) = env::var_os("YDOTOOL_SOCKET").filter(|v| !v.is_empty()) {
        paths.push(path.into());
    }
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        paths.push(Path::new(&dir).join(".ydotool_socket"));
    }
    // SAFETY: `getuid` takes no arguments and always succeeds.
    let uid = unsafe { libc::getuid() };
    paths.push(format!("/run/user/{uid}/.ydotool_socket").into());
    paths.push("/tmp/.ydotool_socket".into());
    paths
}

/// Whether `PATH` has this program, executable.
pub(super) fn in_path(program: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| {
            fs::metadata(dir.join(program))
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
    })
}

fn can_read(path: &Path) -> bool {
    has_access(path, libc::R_OK)
}

fn can_write(path: &Path) -> bool {
    has_access(path, libc::W_OK)
}

fn has_access(path: &Path, mode: libc::c_int) -> bool {
    CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| {
        // SAFETY: `path` is a valid NUL-terminated string for the whole call.
        unsafe { libc::access(path.as_ptr(), mode) == 0 }
    })
}

/// One `/dev/input/event*` node and the keys its device can report.
pub(super) struct InputEventDevice {
    pub(super) path: PathBuf,
    /// Little-endian words of the kernel `EV_KEY` capability bitmap.
    keys: Vec<libc::c_ulong>,
}

impl InputEventDevice {
    pub(super) fn has_any_key(&self, codes: &[u16]) -> bool {
        codes.iter().any(|&code| bitmap_has(&self.keys, code))
    }
}

/// List event devices from sysfs, without opening (or waking) any of them.
pub(super) fn input_event_devices() -> Vec<InputEventDevice> {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            if !name.to_str()?.starts_with("event") {
                return None;
            }
            let bitmap = Path::new("/sys/class/input")
                .join(&name)
                .join("device/capabilities/key");
            Some(InputEventDevice {
                path: entry.path(),
                keys: parse_key_bitmap(&fs::read_to_string(bitmap).ok()?),
            })
        })
        .collect()
}

/// Parse a sysfs capability bitmap: hexadecimal `unsigned long` words separated
/// by spaces, most significant word first.
fn parse_key_bitmap(raw: &str) -> Vec<libc::c_ulong> {
    raw.split_whitespace()
        .rev()
        .map(|word| libc::c_ulong::from_str_radix(word, 16).unwrap_or(0))
        .collect()
}

fn bitmap_has(words: &[libc::c_ulong], code: u16) -> bool {
    let bits = libc::c_ulong::BITS as usize;
    let code = usize::from(code);
    words
        .get(code / bits)
        .is_some_and(|word| word & (1 << (code % bits)) != 0)
}

// -------------------------------------------------------------- desktop portal

struct PortalCache {
    answer: Option<bool>,
    checked_at: Option<Instant>,
    probing: bool,
}

static PORTAL_CACHE: Mutex<PortalCache> = Mutex::new(PortalCache {
    answer: None,
    checked_at: None,
    probing: false,
});
static PORTAL_ANSWERED: Condvar = Condvar::new();

/// `true` when the desktop portal exposes `GlobalShortcuts` on the session bus.
///
/// Waits at most [`PORTAL_FIRST_WAIT`] for the first answer; later calls return
/// the cached answer immediately and refresh it in the background when stale.
pub fn portal_shortcuts_available() -> bool {
    let mut cache = PORTAL_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let stale = cache
        .checked_at
        .is_none_or(|at| at.elapsed() >= PORTAL_CACHE_TTL);
    if stale && !cache.probing {
        cache.probing = std::thread::Builder::new()
            .name("sambler-portal-probe".into())
            .spawn(|| {
                let answer = probe_portal();
                let mut cache = PORTAL_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                *cache = PortalCache {
                    answer: Some(answer),
                    checked_at: Some(Instant::now()),
                    probing: false,
                };
                PORTAL_ANSWERED.notify_all();
            })
            .is_ok();
    }
    if cache.answer.is_none() && cache.probing {
        cache = PORTAL_ANSWERED
            .wait_timeout_while(cache, PORTAL_FIRST_WAIT, |c| c.answer.is_none())
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    cache.answer.unwrap_or(false)
}

fn probe_portal() -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    runtime.block_on(async {
        tokio::time::timeout(PORTAL_PROBE_TIMEOUT, async {
            let bus = zbus::Connection::session().await?;
            // Reading `version` fails when the interface has no backend.
            bus.call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.freedesktop.portal.GlobalShortcuts", "version"),
            )
            .await
        })
        .await
        .is_ok_and(|reply| reply.is_ok())
    })
}

// -------------------------------------------------------------------- summary

/// What Sambler can do on Wayland with the current permissions.
pub fn wayland_input_mode() -> WaylandInputMode {
    resolve_input_mode(
        display_server(),
        evdev_readable(),
        virtual_keyboard_available(),
    )
}

fn resolve_input_mode(
    server: DisplayServer,
    evdev_readable: bool,
    virtual_keyboard: bool,
) -> WaylandInputMode {
    match (server, evdev_readable, virtual_keyboard) {
        (DisplayServer::Wayland, true, true) => WaylandInputMode::Full,
        (DisplayServer::Wayland, false, true) => WaylandInputMode::InsertOnly,
        (DisplayServer::Wayland, _, false) => WaylandInputMode::ClipboardFallback,
        _ => WaylandInputMode::NotApplicable,
    }
}

pub fn platform_info() -> PlatformInfo {
    PlatformInfo {
        os: PlatformOs::Linux,
        display_server: display_server(),
        wayland_input_mode: wayland_input_mode(),
        evdev_readable: evdev_readable(),
        uinput_writable: uinput_writable(),
        portal_shortcuts_available: portal_shortcuts_available(),
        a11y_enabled: super::target::a11y_enabled(),
        accessibility_granted: None,
        microphone_permission: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_type_wins_then_wayland_then_x11() {
        use DisplayServer::*;
        let classify = classify_display_server;
        assert_eq!(classify(Some("wayland"), None, Some(":0")), Wayland);
        assert_eq!(classify(Some("X11"), Some("wayland-0"), Some(":0")), X11);
        assert_eq!(
            classify(Some("tty"), Some("wayland-0"), Some(":0")),
            Wayland
        );
        assert_eq!(classify(None, Some("wayland-0"), Some(":0")), Wayland);
        assert_eq!(classify(None, Some(""), Some(":0")), X11);
        assert_eq!(classify(Some(""), None, Some("")), Unknown);
        assert_eq!(classify(None, None, None), Unknown);
    }

    #[test]
    fn input_mode_follows_permissions_on_wayland_only() {
        use DisplayServer::*;
        use WaylandInputMode::*;
        assert_eq!(resolve_input_mode(X11, true, true), NotApplicable);
        assert_eq!(resolve_input_mode(Unknown, false, false), NotApplicable);
        assert_eq!(resolve_input_mode(Wayland, true, true), Full);
        assert_eq!(resolve_input_mode(Wayland, false, true), InsertOnly);
        assert_eq!(resolve_input_mode(Wayland, true, false), ClipboardFallback);
        assert_eq!(resolve_input_mode(Wayland, false, false), ClipboardFallback);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn sysfs_key_bitmaps_identify_keyboards() {
        // Typical AT keyboard, then a power button (KEY_POWER = 116 only).
        let keyboard =
            parse_key_bitmap("402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe\n");
        assert!(bitmap_has(&keyboard, KEY_ENTER));
        assert!(bitmap_has(&keyboard, KEY_A));
        assert!(!bitmap_has(&keyboard, 0));
        let power_button = parse_key_bitmap("10000000000000 0\n");
        assert!(bitmap_has(&power_button, 116));
        assert!(!bitmap_has(&power_button, KEY_ENTER));
        assert!(!bitmap_has(&parse_key_bitmap(""), KEY_A));
    }

    #[test]
    fn only_a_live_socket_file_counts_as_a_daemon() {
        let path = env::temp_dir().join(format!("sambler-ydotool-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        assert!(!is_socket(&path));
        fs::write(&path, b"").unwrap();
        assert!(!is_socket(&path));
        fs::remove_file(&path).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(is_socket(&path) && can_write(&path));
        fs::remove_file(&path).unwrap();
        assert!(in_path("sh"));
        assert!(!in_path("sambler-no-such-program"));
    }

    #[test]
    fn platform_info_never_hangs() {
        let started = Instant::now();
        assert_eq!(platform_info().os, PlatformOs::Linux);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
