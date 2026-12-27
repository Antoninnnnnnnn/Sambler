//! Installed-edition autostart. The Run value is a quoted absolute executable
//! path followed by `--autostart`, never a shell command or a value supplied
//! by the WebView. Linux uses an XDG autostart entry, macOS a LaunchAgent.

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
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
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
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn startup_approved_allows(bytes: Option<&[u8]>) -> bool {
    match bytes {
        Some([first, ..]) => first & 1 == 0,
        _ => true,
    }
}

/// Validate a Linux executable path for XDG autostart.
/// Rejects empty, non-absolute, control-character, deleted, and temporary
/// AppImage mount (`/.mount_`) paths.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn validate_linux_exe_path(path: &std::path::Path) -> Option<String> {
    let text = path.to_str()?;
    if text.is_empty()
        || !text.starts_with('/')
        || text.contains("/.mount_")
        // What `/proc/self/exe` says once an update replaced the running file.
        || text.ends_with(" (deleted)")
        || text.chars().any(char::is_control)
    {
        return None;
    }
    Some(text.to_owned())
}

/// Resolve the Linux executable path to write into XDG autostart.
/// Prefers `APPIMAGE` when it points to an absolute existing regular file
/// outside `/.mount_`; otherwise falls back to `current_exe`, refusing any
/// path containing `/.mount_` or control characters.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn resolve_linux_exe_from(
    appimage: Option<&std::ffi::OsStr>,
    current_exe: Option<&std::path::Path>,
    is_regular_file: impl Fn(&std::path::Path) -> bool,
) -> Option<String> {
    if let Some(raw) = appimage.filter(|v| !v.is_empty()) {
        let candidate = std::path::Path::new(raw);
        if let Some(valid) = validate_linux_exe_path(candidate)
            && is_regular_file(candidate)
        {
            return Some(valid);
        }
    }
    current_exe.and_then(validate_linux_exe_path)
}

/// Format an XDG autostart `.desktop` file for Linux.
/// Returns `None` if `exe` is empty or contains any control character.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn format_linux_desktop_entry(exe: &str) -> Option<String> {
    if exe.is_empty() || exe.chars().any(char::is_control) {
        return None;
    }
    // Pass 1: Desktop Entry Exec quoted-argument escaping (`"`, `` ` ``, `$`, `\`, `%`).
    let mut exec_escaped = String::with_capacity(exe.len());
    for ch in exe.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                exec_escaped.push('\\');
                exec_escaped.push(ch);
            }
            '%' => exec_escaped.push_str("%%"),
            _ => exec_escaped.push(ch),
        }
    }
    // Pass 2: Desktop Entry `string` value escaping (`\` must be doubled so
    // the Exec parser sees the intended backslash sequences).
    let mut value_escaped = String::with_capacity(exec_escaped.len());
    for ch in exec_escaped.chars() {
        if ch == '\\' {
            value_escaped.push_str("\\\\");
        } else {
            value_escaped.push(ch);
        }
    }
    Some(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Sambler\n\
         Exec=\"{value_escaped}\" {AUTOSTART_ARG}\n\
         Icon=Sambler\n\
         X-GNOME-Autostart-enabled=true\n\
         Terminal=false\n\
         NoDisplay=false\n"
    ))
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn unescape_desktop_string_value(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let next = chars.next()?;
            match next {
                's' => out.push(' '),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                // Tolerate legacy single-escaped Exec sequences (e.g. `\"`).
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn unescape_desktop_exec_token(value: &str) -> Option<(String, String)> {
    let unescaped = unescape_desktop_string_value(value.trim())?;
    let trimmed = unescaped.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '\\' => {
                    let (_, next) = chars.next()?;
                    out.push(next);
                }
                '"' => {
                    let after = rest[idx + 1..].trim().to_owned();
                    return Some((out.replace("%%", "%"), after));
                }
                _ => out.push(ch),
            }
        }
        None
    } else {
        let (token, trailing) = match trimmed.split_once(char::is_whitespace) {
            Some((tok, rest)) => (tok, rest.trim().to_owned()),
            None => (trimmed, String::new()),
        };
        if token.is_empty() {
            return None;
        }
        Some((token.replace("%%", "%"), trailing))
    }
}

/// Verify an XDG autostart `.desktop` entry is active and points to `exe`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn matches_linux_desktop_entry(contents: &str, exe: &str) -> bool {
    let mut in_desktop_entry = false;
    let mut exec_matches = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Hidden" if value.eq_ignore_ascii_case("true") => return false,
            "X-GNOME-Autostart-enabled" if value.eq_ignore_ascii_case("false") => return false,
            "Exec" => {
                if let Some((path, trailing)) = unescape_desktop_exec_token(value)
                    && path == exe
                    && (trailing.is_empty() || trailing == AUTOSTART_ARG)
                {
                    exec_matches = true;
                }
            }
            _ => {}
        }
    }
    exec_matches
}

/// Label of the LaunchAgent, and name of its file.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
const MACOS_AGENT_LABEL: &str = "org.sambler.app";

/// Validate a macOS executable path for a LaunchAgent. Rejects empty,
/// non-absolute and control-character paths, and those that will not exist at
/// the next login: a mounted disk image (`/Volumes/`) and the random read-only
/// copy Gatekeeper runs a quarantined application from (`/AppTranslocation/`).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn validate_macos_exe_path(path: &std::path::Path) -> Option<String> {
    let text = path.to_str()?;
    if !text.starts_with('/')
        || text.starts_with("/Volumes/")
        || text.contains("/AppTranslocation/")
        || text.chars().any(char::is_control)
    {
        return None;
    }
    Some(text.to_owned())
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// `None` if `text` contains an entity `escape_xml` never writes.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn unescape_xml(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let (entity, after) = after.split_once(';')?;
        out.push(match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => return None,
        });
        rest = after;
    }
    out.push_str(rest);
    Some(out)
}

/// Format the LaunchAgent property list for `exe`.
/// Returns `None` if `exe` is empty or contains any control character.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn format_macos_launch_agent(exe: &str) -> Option<String> {
    if exe.is_empty() || exe.chars().any(char::is_control) {
        return None;
    }
    let exe = escape_xml(exe);
    Some(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{MACOS_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>{AUTOSTART_ARG}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    ))
}

/// Remove XML comments. `None` if one is not closed.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn strip_xml_comments(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("<!--") {
        out.push_str(before);
        rest = after.split_once("-->")?.1;
    }
    out.push_str(rest);
    Some(out)
}

/// What follows `<key>{key}</key>`, from the first character of its value.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn plist_value<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let (_, value) = plist.split_once(&format!("<key>{key}</key>"))?;
    Some(value.trim_start())
}

/// The leading `<string>` of `text`, unescaped, and what follows it.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn plist_string(text: &str) -> Option<(String, &str)> {
    let (value, rest) = text.strip_prefix("<string>")?.split_once("</string>")?;
    Some((unescape_xml(value)?, rest.trim_start()))
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn plist_string_array(text: &str) -> Option<Vec<String>> {
    let (items, _) = text.strip_prefix("<array>")?.split_once("</array>")?;
    let mut rest = items.trim();
    let mut strings = Vec::new();
    while !rest.is_empty() {
        let (string, after) = plist_string(rest)?;
        strings.push(string);
        rest = after;
    }
    Some(strings)
}

/// Verify that a LaunchAgent is Sambler's, starts at login and points to `exe`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn matches_macos_launch_agent(contents: &str, exe: &str) -> bool {
    let Some(plist) = strip_xml_comments(contents) else {
        return false;
    };
    let label = plist_value(&plist, "Label").and_then(plist_string);
    let arguments = plist_value(&plist, "ProgramArguments").and_then(plist_string_array);
    let is_true = |key| plist_value(&plist, key).is_some_and(|value| value.starts_with("<true/>"));

    label.is_some_and(|(label, _)| label == MACOS_AGENT_LABEL)
        && is_true("RunAtLoad")
        && !is_true("Disabled")
        && arguments.is_some_and(|arguments| match arguments.as_slice() {
            [path] => path == exe,
            [path, argument] => path == exe && argument == AUTOSTART_ARG,
            _ => false,
        })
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

#[cfg(target_os = "linux")]
mod native {
    use super::{format_linux_desktop_entry, matches_linux_desktop_entry, resolve_linux_exe_from};
    use crate::storage::write_atomic;
    use std::{fs, io, path::PathBuf};

    const DESKTOP_FILE: &str = "org.sambler.app.desktop";

    fn autostart_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|home| PathBuf::from(home).join(".config"))
            })?;
        Some(base.join("autostart").join(DESKTOP_FILE))
    }

    fn resolve_linux_exe() -> Option<String> {
        let appimage = std::env::var_os("APPIMAGE");
        let current_exe = std::env::current_exe().ok();
        resolve_linux_exe_from(appimage.as_deref(), current_exe.as_deref(), |p| p.is_file())
    }

    pub(super) fn set(enabled: bool) -> Result<(), ()> {
        let path = autostart_path().ok_or(())?;
        if enabled {
            let exe = resolve_linux_exe().ok_or(())?;
            let contents = format_linux_desktop_entry(&exe).ok_or(())?;
            write_atomic(&path, contents.as_bytes()).map_err(|_| ())
        } else {
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(()),
            }
        }
    }

    pub(super) fn enabled() -> bool {
        let Some(exe) = resolve_linux_exe() else {
            return false;
        };
        let Some(path) = autostart_path() else {
            return false;
        };
        let Ok(contents) = fs::read_to_string(&path) else {
            return false;
        };
        matches_linux_desktop_entry(&contents, &exe)
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{
        MACOS_AGENT_LABEL, format_macos_launch_agent, matches_macos_launch_agent,
        validate_macos_exe_path,
    };
    use crate::storage::write_atomic;
    use std::{fs, io, path::PathBuf};

    fn agent_path() -> Option<PathBuf> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        home.is_absolute().then(|| {
            home.join("Library/LaunchAgents")
                .join(format!("{MACOS_AGENT_LABEL}.plist"))
        })
    }

    fn current_exe() -> Option<String> {
        validate_macos_exe_path(&std::env::current_exe().ok()?)
    }

    /// launchd reads the folder at the next login. The agent is not loaded now:
    /// that would start a second Sambler, and unloading it would end this one.
    pub(super) fn set(enabled: bool) -> Result<(), ()> {
        let path = agent_path().ok_or(())?;
        if enabled {
            let contents = current_exe()
                .and_then(|exe| format_macos_launch_agent(&exe))
                .ok_or(())?;
            write_atomic(&path, contents.as_bytes()).map_err(|_| ())
        } else {
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(()),
            }
        }
    }

    pub(super) fn enabled() -> bool {
        let (Some(exe), Some(path)) = (current_exe(), agent_path()) else {
            return false;
        };
        fs::read_to_string(path).is_ok_and(|contents| matches_macos_launch_agent(&contents, &exe))
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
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

    #[test]
    fn linux_desktop_entry_generation_and_matching() {
        let exe = "/usr/bin/sambler";
        let entry = format_linux_desktop_entry(exe).expect("valid desktop entry");
        assert!(entry.contains("[Desktop Entry]"));
        assert!(entry.contains("Type=Application"));
        assert!(entry.contains("Name=Sambler"));
        assert!(entry.contains("Exec=\"/usr/bin/sambler\" --autostart"));
        assert!(entry.contains("Icon=Sambler"));
        assert!(entry.contains("X-GNOME-Autostart-enabled=true"));
        assert!(entry.contains("Terminal=false"));
        assert!(entry.contains("NoDisplay=false"));
        assert!(matches_linux_desktop_entry(&entry, exe));

        // Spaces, backslashes, and Desktop Entry reserved characters round-trip safely.
        let special = "/opt/My $App/100% \"Sambler\"/a\\b`c/sambler";
        let special_entry = format_linux_desktop_entry(special).expect("escaped desktop entry");
        assert!(special_entry.contains(
            r#"Exec="/opt/My \\$App/100%% \\"Sambler\\"/a\\\\b\\`c/sambler" --autostart"#
        ));
        assert!(matches_linux_desktop_entry(&special_entry, special));
        assert!(!matches_linux_desktop_entry(&special_entry, exe));

        // Hidden=true or X-GNOME-Autostart-enabled=false disables autostart.
        let hidden = format!("{entry}Hidden=true\n");
        assert!(!matches_linux_desktop_entry(&hidden, exe));
        let disabled = entry.replace(
            "X-GNOME-Autostart-enabled=true",
            "X-GNOME-Autostart-enabled=false",
        );
        assert!(!matches_linux_desktop_entry(&disabled, exe));

        // Different executable or extra flags must not match.
        assert!(!matches_linux_desktop_entry(&entry, "/opt/other/sambler"));
        let extra_arg = entry.replace("--autostart", "--autostart --extra");
        assert!(!matches_linux_desktop_entry(&extra_arg, exe));
    }

    #[test]
    fn linux_desktop_entry_rejects_control_characters() {
        assert!(format_linux_desktop_entry("").is_none());
        assert!(format_linux_desktop_entry("/usr/bin/sambler\nExec=evil").is_none());
        assert!(format_linux_desktop_entry("/usr/bin/sambler\rExec=evil").is_none());
        assert!(format_linux_desktop_entry("/usr/bin/sambler\0bad").is_none());
        assert!(format_linux_desktop_entry("/usr/bin/sambler\x1b").is_none());
    }

    #[test]
    fn linux_exe_resolution_handles_appimage_and_refuses_mount_paths() {
        use std::{ffi::OsStr, path::Path};

        let mount_exe = Path::new("/tmp/.mount_Sambl12345/usr/bin/sambler");
        let appimage_ok = OsStr::new("/home/user/Applications/Sambler.AppImage");
        let appimage_mount = OsStr::new("/tmp/.mount_Sambl12345/Sambler.AppImage");
        let appimage_rel = OsStr::new("Sambler.AppImage");

        // Valid existing APPIMAGE wins over /.mount_ current_exe.
        assert_eq!(
            resolve_linux_exe_from(Some(appimage_ok), Some(mount_exe), |p| {
                p == Path::new(appimage_ok)
            }),
            Some("/home/user/Applications/Sambler.AppImage".to_owned())
        );

        // Missing APPIMAGE falls back to current_exe, which is refused if under /.mount_.
        assert_eq!(
            resolve_linux_exe_from(Some(appimage_ok), Some(mount_exe), |_| false),
            None
        );

        // Missing APPIMAGE falls back to normal installed current_exe.
        assert_eq!(
            resolve_linux_exe_from(
                Some(appimage_ok),
                Some(Path::new("/usr/bin/sambler")),
                |_| false
            ),
            Some("/usr/bin/sambler".to_owned())
        );

        // APPIMAGE under /.mount_ or relative is refused.
        assert_eq!(
            resolve_linux_exe_from(Some(appimage_mount), Some(mount_exe), |_| true),
            None
        );
        assert_eq!(
            resolve_linux_exe_from(Some(appimage_rel), Some(mount_exe), |_| true),
            None
        );

        // Temporary mount path without APPIMAGE is refused.
        assert_eq!(
            resolve_linux_exe_from(None, Some(mount_exe), |_| true),
            None
        );

        // Replaced by an update while running: that file is gone.
        let deleted = Path::new("/usr/bin/sambler (deleted)");
        assert_eq!(validate_linux_exe_path(deleted), None);
        assert_eq!(resolve_linux_exe_from(None, Some(deleted), |_| true), None);
        assert_eq!(
            validate_linux_exe_path(Path::new("/opt/(deleted)/sambler")).as_deref(),
            Some("/opt/(deleted)/sambler")
        );

        // Control characters in APPIMAGE or current_exe are refused.
        assert_eq!(
            resolve_linux_exe_from(
                Some(OsStr::new("/home/user/Sambler\n.AppImage")),
                Some(Path::new("/usr/bin/sambler\r")),
                |_| true
            ),
            None
        );
    }

    const MACOS_EXE: &str = "/Applications/Sambler.app/Contents/MacOS/Sambler";

    #[test]
    fn macos_exe_path_must_survive_the_next_login() {
        let valid = |path: &str| validate_macos_exe_path(std::path::Path::new(path));
        for path in [
            MACOS_EXE,
            "/Users/Élodie/Applications/Sambler & Co.app/Contents/MacOS/Sambler",
            // Only the mount point of a volume is temporary.
            "/Users/me/Volumes/Sambler.app/Contents/MacOS/Sambler",
        ] {
            assert_eq!(valid(path).as_deref(), Some(path));
        }
        for path in [
            "",
            "Sambler",
            "./Sambler.app/Contents/MacOS/Sambler",
            "/Applications/Sambler\n.app/Contents/MacOS/Sambler",
            "/Applications/Sambler\0",
            "/Volumes/Sambler/Sambler.app/Contents/MacOS/Sambler",
            "/private/var/folders/x/T/AppTranslocation/1B2C/d/Sambler.app/Contents/MacOS/Sambler",
        ] {
            assert_eq!(valid(path), None, "{path:?}");
        }
    }

    #[test]
    fn macos_launch_agent_generation_and_matching() {
        let plist = format_macos_launch_agent(MACOS_EXE).expect("valid agent");
        assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist"));
        let compact: String = plist.split_whitespace().collect();
        assert!(compact.contains("<key>Label</key><string>org.sambler.app</string>"));
        assert!(compact.contains(
            "<key>ProgramArguments</key><array>\
             <string>/Applications/Sambler.app/Contents/MacOS/Sambler</string>\
             <string>--autostart</string></array>"
        ));
        assert!(compact.contains("<key>RunAtLoad</key><true/>"));
        assert!(compact.contains("<key>ProcessType</key><string>Interactive</string>"));
        assert!(matches_macos_launch_agent(&plist, MACOS_EXE));
        assert!(!matches_macos_launch_agent(
            &plist,
            "/Users/me/Sambler.app/Contents/MacOS/Sambler"
        ));

        // Another layout, and no `--autostart`.
        let minimal = compact.replace("<string>--autostart</string>", "");
        assert!(matches_macos_launch_agent(&minimal, MACOS_EXE));
        for (from, to) in [
            ("<true/>", "<false/>"),
            ("<key>RunAtLoad</key><true/>", ""),
            ("<string>org.sambler.app<", "<string>org.other.app<"),
            ("<string>--autostart<", "<string>--unexpected<"),
            ("</array>", "<string>--extra</string></array>"),
            ("</dict>", "<key>Disabled</key><true/></dict>"),
            ("<array>", "<!--<array>"),
            ("<key>RunAtLoad</key>", "<!--<key>RunAtLoad</key><true/>-->"),
        ] {
            let edited = compact.replace(from, to);
            assert_ne!(edited, compact, "{from}");
            assert!(!matches_macos_launch_agent(&edited, MACOS_EXE), "{to}");
        }
        for broken in ["", "bplist00", "<key>Label</key>"] {
            assert!(!matches_macos_launch_agent(broken, MACOS_EXE));
        }
    }

    #[test]
    fn macos_launch_agent_escapes_xml_and_rejects_control_characters() {
        let special = r#"/Users/me/R&D <"it's">/&amp;/Sambler"#;
        let plist = format_macos_launch_agent(special).expect("escaped agent");
        assert!(plist.contains(
            "<string>/Users/me/R&amp;D &lt;&quot;it&apos;s&quot;&gt;/&amp;amp;/Sambler</string>"
        ));
        assert!(matches_macos_launch_agent(&plist, special));
        assert!(!matches_macos_launch_agent(&plist, MACOS_EXE));
        // `</string>` in a path cannot add an argument.
        let injection = "/a</string><string>--evil";
        let plist = format_macos_launch_agent(injection).expect("escaped agent");
        assert!(!plist.contains("<string>--evil"));
        assert!(matches_macos_launch_agent(&plist, injection));

        for exe in ["", "/a\n", "/a\r", "/a\0", "/a\x1b"] {
            assert!(format_macos_launch_agent(exe).is_none());
        }
    }
}
