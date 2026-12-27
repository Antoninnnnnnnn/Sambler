//! WebView2 Evergreen presence & minimum-version check, before any WebView is
//! created (docs/windows/09: the portable edition installs nothing and must
//! explain the prerequisite natively). Detection follows Microsoft's
//! documented registry keys for the Evergreen Runtime.

/// Minimum Chromium/WebView2 major version required by the UI CSS
/// (`color-mix()`, `:has()`, etc.). Matches `minimumWebview2Version` in
/// `tauri.conf.json`.
pub const MIN_WEBVIEW2_MAJOR: u32 = 111;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeStatus {
    Ready,
    Missing,
    Outdated,
}

fn parse_version(version: &str) -> Option<(u32, u32, u32, u32)> {
    let mut parts = version.trim().split('.').map(|p| p.parse::<u32>().ok());
    let major = parts.next()??;
    let minor = parts.next().unwrap_or(Some(0))?;
    let build = parts.next().unwrap_or(Some(0))?;
    let patch = parts.next().unwrap_or(Some(0))?;
    if major == 0 && minor == 0 && build == 0 && patch == 0 {
        return None;
    }
    Some((major, minor, build, patch))
}

fn is_supported_version(version: &str) -> Option<bool> {
    let (major, _, _, _) = parse_version(version)?;
    Some(major >= MIN_WEBVIEW2_MAJOR)
}

#[cfg(windows)]
pub fn runtime_status() -> RuntimeStatus {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::{HSTRING, PCWSTR};

    const CLIENT: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    let keys: [(HKEY, String); 3] = [
        (
            HKEY_LOCAL_MACHINE,
            format!(r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{CLIENT}"),
        ),
        (
            HKEY_LOCAL_MACHINE,
            format!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{CLIENT}"),
        ),
        (
            HKEY_CURRENT_USER,
            format!(r"Software\Microsoft\EdgeUpdate\Clients\{CLIENT}"),
        ),
    ];
    let mut found_outdated = false;
    for (root, path) in &keys {
        let mut buffer = [0u16; 64];
        let mut size = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                *root,
                &HSTRING::from(path.as_str()),
                &HSTRING::from("pv"),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_err() {
            continue;
        }
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        let version = String::from_utf16_lossy(&buffer[..len]);
        let _ = PCWSTR::null();
        match is_supported_version(&version) {
            Some(true) => return RuntimeStatus::Ready,
            Some(false) => found_outdated = true,
            None => {}
        }
    }
    if found_outdated {
        RuntimeStatus::Outdated
    } else {
        RuntimeStatus::Missing
    }
}

#[cfg(not(windows))]
pub fn runtime_status() -> RuntimeStatus {
    RuntimeStatus::Ready
}

/// True on Windows 10 (OS build < 22000), false on Windows 11+ or if unknown.
/// Used only to add a subtle 1 px border around frameless windows on Win10,
/// where DWM does not draw Windows 11's rounded window border.
#[cfg(windows)]
pub fn is_windows_10() -> bool {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;

    let mut buffer = [0u16; 32];
    let mut size = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            &HSTRING::from("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return false;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let raw = String::from_utf16_lossy(&buffer[..len]);
    raw.trim()
        .parse::<u32>()
        .is_ok_and(|build| build > 0 && build < 22_000)
}

#[cfg(not(windows))]
pub fn is_windows_10() -> bool {
    false
}

pub fn missing_message(locale: crate::i18n::Locale) -> &'static str {
    crate::i18n::t(
        locale,
        "Sambler a besoin de Microsoft Edge WebView2 Runtime \
(inclus dans Windows 11 et les versions récentes de Windows 10) pour afficher sa fenêtre.\n\n\
Installez « WebView2 Runtime (Evergreen) » depuis le site officiel de Microsoft \
(developer.microsoft.com/microsoft-edge/webview2), puis relancez Sambler.\n\n\
L'édition portable n'installe rien sur ce PC.",
        "Sambler requires Microsoft Edge WebView2 Runtime \
(included in Windows 11 and recent Windows 10 updates) to display its window.\n\n\
Install \"WebView2 Runtime (Evergreen)\" from Microsoft's official website \
(developer.microsoft.com/microsoft-edge/webview2), then restart Sambler.\n\n\
The portable edition does not install anything on this PC.",
    )
}

pub fn outdated_message(locale: crate::i18n::Locale) -> &'static str {
    crate::i18n::t(
        locale,
        "La version de Microsoft Edge WebView2 Runtime installée sur ce PC est trop ancienne pour afficher Sambler.\n\n\
Mettez à jour « WebView2 Runtime (Evergreen) » depuis le site officiel de Microsoft \
(developer.microsoft.com/microsoft-edge/webview2), puis relancez Sambler.",
        "The Microsoft Edge WebView2 Runtime installed on this PC is too old to display Sambler.\n\n\
Update \"WebView2 Runtime (Evergreen)\" from Microsoft's official website \
(developer.microsoft.com/microsoft-edge/webview2), then restart Sambler.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_webview2_versions() {
        assert_eq!(is_supported_version(""), None);
        assert_eq!(is_supported_version("0.0.0.0"), None);
        assert_eq!(is_supported_version("not-a-version"), None);
        assert_eq!(is_supported_version("109.0.1518.78"), Some(false));
        assert_eq!(is_supported_version("110.0.1587.69"), Some(false));
        assert_eq!(is_supported_version("111.0.1661.44"), Some(true));
        assert_eq!(is_supported_version("131.0.2903.112"), Some(true));
    }
}
