//! Installed-edition autostart. The Run value is a quoted absolute executable
//! path followed by `--autostart`, never a shell command or a value supplied
//! by the WebView.

use super::{DataRoot, Edition};

/// Command-line flag passed by Windows Run autostart so Sambler can start
/// discreetly in the notification tray.
pub const AUTOSTART_ARG: &str = "--autostart";

#[derive(Debug)]
pub(crate) enum StartupError {
    Portable,
    Ephemeral,
    Registry,
}

pub(crate) fn set_startup(root: &DataRoot, enabled: bool) -> Result<(), StartupError> {
    if root.edition == Edition::Portable {
        return Err(StartupError::Portable);
    }
    if root.ephemeral {
        return Err(StartupError::Ephemeral);
    }
    native::set(enabled).map_err(|()| StartupError::Registry)
}

pub(crate) fn startup_enabled(root: &DataRoot) -> bool {
    root.edition == Edition::Installed && !root.ephemeral && native::enabled()
}

/// Format the quoted Run command written to the registry.
#[cfg(test)]
pub(crate) fn format_startup_command(exe: &str) -> String {
    format!("\"{exe}\" {AUTOSTART_ARG}")
}

/// Accept both the current `"<exe>" --autostart` format and legacy `"<exe>"`,
/// comparing the executable path case-insensitively.
pub(crate) fn matches_startup_command(stored: &str, exe: &str) -> bool {
    let stored = stored.trim();
    let Some(rest) = stored.strip_prefix('"') else {
        return false;
    };
    let Some((path, trailing)) = rest.split_once('"') else {
        return false;
    };
    if path.to_lowercase() != exe.to_lowercase() {
        return false;
    }
    let trailing = trailing.trim();
    trailing.is_empty() || trailing.eq_ignore_ascii_case(AUTOSTART_ARG)
}

/// Under Windows 10/11, Task Manager disables a Run entry by writing a binary
/// value under `Explorer\StartupApproved\Run` whose first byte is odd (e.g.
/// `0x03`), whereas even values (`0x02`, `0x06`) or an absent value mean enabled.
pub(crate) fn startup_approved_allows(bytes: Option<&[u8]>) -> bool {
    match bytes {
        Some([first, ..]) => first & 1 == 0,
        _ => true,
    }
}

#[cfg(windows)]
mod native {
    use super::{AUTOSTART_ARG, matches_startup_command, startup_approved_allows};
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        slice,
    };
    use windows::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY,
                REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey,
                RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
            },
        },
        core::w,
    };

    const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const STARTUP_APPROVED_RUN: windows::core::PCWSTR =
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
    const NAME: windows::core::PCWSTR = w!("Sambler");
    /// Standard Windows 10/11 enabled marker for `StartupApproved\Run`.
    const APPROVED_ENABLED: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    fn current_exe_wide() -> Result<Vec<u16>, ()> {
        let exe = std::env::current_exe().map_err(|_| ())?;
        if !exe.is_absolute() {
            return Err(());
        }
        Ok(exe.as_os_str().encode_wide().collect())
    }

    fn command() -> Result<Vec<u16>, ()> {
        let path = current_exe_wide()?;
        let arg: Vec<u16> = AUTOSTART_ARG.encode_utf16().collect();
        let cmd: Vec<u16> = std::iter::once(b'"' as u16)
            .chain(path)
            .chain([b'"' as u16, b' ' as u16])
            .chain(arg)
            .chain([0])
            .collect();
        // Keep a bounded Run value length.
        (cmd.len() <= 512).then_some(cmd).ok_or(())
    }

    fn as_bytes(value: &[u16]) -> &[u8] {
        // Windows is little-endian. The slice borrows initialized UTF-16 data.
        unsafe { slice::from_raw_parts(value.as_ptr().cast(), std::mem::size_of_val(value)) }
    }

    fn clear_startup_approved(re_enable: bool) {
        let mut key = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                STARTUP_APPROVED_RUN,
                None,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if opened != ERROR_SUCCESS {
            return;
        }
        unsafe {
            let deleted = RegDeleteValueW(key, NAME);
            if re_enable && deleted != ERROR_SUCCESS && deleted != ERROR_FILE_NOT_FOUND {
                let _ = RegSetValueExW(key, NAME, None, REG_BINARY, Some(&APPROVED_ENABLED));
            }
            let _ = RegCloseKey(key);
        }
    }

    fn startup_approved_enabled() -> bool {
        let mut key = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                STARTUP_APPROVED_RUN,
                None,
                KEY_QUERY_VALUE,
                &mut key,
            )
        };
        if opened != ERROR_SUCCESS {
            return true;
        }
        let mut buf = vec![0_u8; 32];
        let mut len = buf.len() as u32;
        let read = unsafe {
            let mut result = RegGetValueW(
                key,
                None,
                NAME,
                RRF_RT_REG_BINARY,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            );
            if result == ERROR_MORE_DATA && len > 0 && len <= 4096 {
                buf.resize(len as usize, 0);
                result = RegGetValueW(
                    key,
                    None,
                    NAME,
                    RRF_RT_REG_BINARY,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut len),
                );
            }
            let _ = RegCloseKey(key);
            result
        };
        if read == ERROR_SUCCESS {
            startup_approved_allows(Some(&buf[..len as usize]))
        } else {
            true
        }
    }

    pub(super) fn set(enabled: bool) -> Result<(), ()> {
        let value = if enabled { Some(command()?) } else { None };
        let mut key = HKEY::default();
        let opened = unsafe {
            if enabled {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    RUN,
                    None,
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut key,
                    None,
                )
            } else {
                RegOpenKeyExW(HKEY_CURRENT_USER, RUN, None, KEY_SET_VALUE, &mut key)
            }
        };
        if opened == ERROR_FILE_NOT_FOUND && !enabled {
            clear_startup_approved(false);
            return Ok(());
        }
        if opened != ERROR_SUCCESS {
            return Err(());
        }
        let result = unsafe {
            let result = if let Some(value) = value {
                RegSetValueExW(key, NAME, None, REG_SZ, Some(as_bytes(&value)))
            } else {
                RegDeleteValueW(key, NAME)
            };
            let _ = RegCloseKey(key);
            result
        };
        if result == ERROR_SUCCESS || (!enabled && result == ERROR_FILE_NOT_FOUND) {
            clear_startup_approved(enabled);
            Ok(())
        } else {
            Err(())
        }
    }

    pub(super) fn enabled() -> bool {
        let Ok(exe_wide) = current_exe_wide() else {
            return false;
        };
        let exe = OsString::from_wide(&exe_wide)
            .to_string_lossy()
            .into_owned();
        let mut key = HKEY::default();
        let opened =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN, None, KEY_QUERY_VALUE, &mut key) };
        if opened != ERROR_SUCCESS {
            return false;
        }
        let mut len = 0_u32;
        let query =
            unsafe { RegGetValueW(key, None, NAME, RRF_RT_REG_SZ, None, None, Some(&mut len)) };
        if query != ERROR_SUCCESS || !(2..=4096).contains(&len) || !len.is_multiple_of(2) {
            unsafe {
                let _ = RegCloseKey(key);
            }
            return false;
        }
        let mut wide = vec![0_u16; (len / 2) as usize];
        let read = unsafe {
            let result = RegGetValueW(
                key,
                None,
                NAME,
                RRF_RT_REG_SZ,
                None,
                Some(wide.as_mut_ptr().cast()),
                Some(&mut len),
            );
            let _ = RegCloseKey(key);
            result
        };
        if read != ERROR_SUCCESS {
            return false;
        }
        let used = ((len as usize) / 2).min(wide.len());
        let trimmed = &wide[..used];
        let trimmed = trimmed.strip_suffix(&[0]).unwrap_or(trimmed);
        let stored = OsString::from_wide(trimmed).to_string_lossy().into_owned();
        matches_startup_command(&stored, &exe) && startup_approved_enabled()
    }
}

#[cfg(not(windows))]
mod native {
    pub(super) fn set(_: bool) -> Result<(), ()> {
        Err(())
    }
    pub(super) fn enabled() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_command_matching_handles_case_and_legacy_format() {
        let exe = r"C:\Users\Elodie\AppData\Local\Sambler\Sambler.exe";
        let formatted = format_startup_command(exe);
        assert_eq!(
            formatted,
            r#""C:\Users\Elodie\AppData\Local\Sambler\Sambler.exe" --autostart"#
        );
        assert!(matches_startup_command(&formatted, exe));
        // Legacy format without --autostart remains enabled.
        assert!(matches_startup_command(&format!("\"{exe}\""), exe));
        // Case-insensitive executable path comparison (including Unicode).
        assert!(matches_startup_command(
            r#""c:\users\elodie\appdata\local\sambler\sambler.exe" --autostart"#,
            exe
        ));
        assert!(matches_startup_command(
            r#""C:\Users\élodie\AppData\Local\Sambler\sambler.exe""#,
            r"C:\Users\Élodie\AppData\Local\Sambler\Sambler.exe"
        ));
        // Different executable or extra flags must not match.
        assert!(!matches_startup_command(
            r#""C:\Other\Sambler.exe" --autostart"#,
            exe
        ));
        assert!(!matches_startup_command(
            &format!("\"{exe}\" --unexpected"),
            exe
        ));
        assert!(!matches_startup_command(exe, exe));
    }

    #[test]
    fn startup_approved_binary_flags_are_respected() {
        assert!(startup_approved_allows(None));
        assert!(startup_approved_allows(Some(&[])));
        // Windows 10/11 enabled values (even first byte: 0x02, 0x06).
        assert!(startup_approved_allows(Some(&[
            0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ])));
        assert!(startup_approved_allows(Some(&[
            0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ])));
        // Task Manager disabled values (odd first byte: 0x03, 0x01, 0x07).
        assert!(!startup_approved_allows(Some(&[
            0x03, 0, 0, 0, 0x10, 0x20, 0, 0, 0, 0, 0, 0
        ])));
        assert!(!startup_approved_allows(Some(&[0x01, 0, 0, 0])));
        assert!(!startup_approved_allows(Some(&[0x07, 0, 0, 0])));
    }
}
