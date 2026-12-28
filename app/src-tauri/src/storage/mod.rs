//! Data directory (installed vs portable), settings file and protected values.
//!
//! Resolved in Rust before the first WebView (docs/windows/09, "Décider du
//! profil avant la première WebView"):
//! - `portable.flag` next to the executable → `<exe dir>\Data\` (absolute path,
//!   independent of the working directory);
//! - otherwise the installed edition → `%LOCALAPPDATA%\org.sambler.app\`
//!   (the program itself is installed in `%LOCALAPPDATA%\Sambler\`), or its
//!   equivalent: `$XDG_DATA_HOME` on Linux, `~/Library/Application Support` on
//!   macOS.
//!
//! The directory is checked by creating, writing and renaming a small file.
//! If that fails the app may run in ephemeral mode: readable settings are
//! loaded, nothing is written, and WebView2 uses a private temp folder.
//!
//! Ordinary settings are plain versioned JSON written atomically. Consent and
//! remembered Rambler access are protected with DPAPI (user scope). In the
//! portable edition the access is never written to disk.

#[path = "../history/mod.rs"]
pub(crate) mod history;
pub(crate) mod notes;
mod personal;
mod startup;
pub(crate) mod stats;

pub use startup::AUTOSTART_ARG;
pub(crate) use startup::{StartupError, set_startup, startup_enabled};

use crate::ipc::{AccessInput, AccessSource, AccessStatus};
use crate::ports::{ProtectError, Protector};
use crate::rambler::{AccessError, RamblerAccess};
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;

pub const PORTABLE_FLAG: &str = "portable.flag";
/// Installed-edition data folder under `%LOCALAPPDATA%` (the bundle identifier).
pub const INSTALLED_DATA_DIR: &str = "org.sambler.app";
const SETTINGS_FILE: &str = "settings.json";
const CONSENT_FILE: &str = "consent.bin";
pub(super) const CONSENT_VERSION: u32 = 2;
const ACCESS_FILE: &str = "access.bin";
/// Every file made of one protected blob.
const PROTECTED_FILES: [&str; 6] = [
    CONSENT_FILE,
    personal::HISTORY_POLICY,
    ACCESS_FILE,
    personal::RULES_FILE,
    notes::NOTES_FILE,
    notes::NOTES_BACKUP_FILE,
];
/// The history protects each of its rows. The files next to the database belong
/// to it: SQLite would apply them to a new one.
const HISTORY_FILES: [&str; 4] = [
    history::HISTORY_FILE,
    "history.sqlite3-wal",
    "history.sqlite3-shm",
    "history.sqlite3-journal",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Edition {
    Installed,
    Portable,
}

#[derive(Clone)]
pub struct DataRoot {
    pub edition: Edition,
    /// Where settings and protected files live (may be unwritable if ephemeral).
    pub dir: PathBuf,
    /// Folder handed to WebView2 for its user data.
    pub webview_dir: PathBuf,
    /// Nothing is persisted this session.
    pub ephemeral: bool,
}

impl std::fmt::Debug for DataRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataRoot")
            .field("edition", &self.edition)
            .field("ephemeral", &self.ephemeral)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RootError {
    #[error("cannot locate the executable")]
    Executable,
    #[error("cannot locate the local application data folder")]
    LocalAppData,
    #[error("data folder is not writable")]
    NotWritable { root: DataRoot },
}

/// Pick the edition and data directory. Call before creating any WebView.
pub fn resolve_root() -> Result<DataRoot, RootError> {
    let exe = std::env::current_exe().map_err(|_| RootError::Executable)?;
    let exe_dir = exe.parent().ok_or(RootError::Executable)?.to_path_buf();
    let (edition, dir) = if exe_dir.join(PORTABLE_FLAG).is_file() {
        (Edition::Portable, exe_dir.join("Data"))
    } else {
        let local = installed_data_base().ok_or(RootError::LocalAppData)?;
        // Not `%LOCALAPPDATA%\Sambler`: the per-user NSIS installer puts the
        // program files there. The bundle identifier keeps data separate and is
        // what the uninstaller's "delete application data" option removes.
        (Edition::Installed, local.join(INSTALLED_DATA_DIR))
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let webview_dir = dir.join("WebKit");
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let webview_dir = dir.join("WebView2");
    let root = DataRoot {
        edition,
        webview_dir,
        dir,
        ephemeral: false,
    };
    match probe_writable(&root.dir) {
        Ok(()) => Ok(root),
        Err(_) => Err(RootError::NotWritable { root }),
    }
}

#[cfg(target_os = "linux")]
fn installed_data_base() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local").join("share"))
        })
}

#[cfg(target_os = "macos")]
fn installed_data_base() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join("Library").join("Application Support"))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn installed_data_base() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(windows_local_app_data)
}

/// Where the folder of a temporary session goes. On Linux `/tmp` is shared by
/// every user, unlike the runtime folder of the session.
#[cfg(target_os = "linux")]
fn session_temp_base(runtime_dir: Option<std::ffi::OsString>) -> PathBuf {
    runtime_dir
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
}

#[cfg(target_os = "linux")]
fn create_session_dir(name: &str) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let mut private = fs::DirBuilder::new();
    private.mode(0o700);
    let dir = session_temp_base(std::env::var_os("XDG_RUNTIME_DIR")).join(name);
    if private.create(&dir).is_ok() {
        return dir;
    }
    let fallback = std::env::temp_dir().join(name);
    let _ = private.create(&fallback);
    fallback
}

/// Ephemeral variant of a root whose folder is not writable: WebView2 data goes
/// to a private, unique temp subfolder removed at exit.
pub fn ephemeral_root(mut root: DataRoot) -> DataRoot {
    let unique = format!(
        "Sambler-session-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    );
    #[cfg(target_os = "linux")]
    {
        root.webview_dir = create_session_dir(&unique);
    }
    #[cfg(not(target_os = "linux"))]
    {
        root.webview_dir = std::env::temp_dir().join(unique);
    }
    root.ephemeral = true;
    root
}

/// Remove orphaned `%TEMP%\Sambler-session-<pid>-*` folders whose owning
/// process is no longer alive. Never removes folders belonging to this process
/// or to any still-running (or inaccessible) process.
pub fn cleanup_stale_ephemeral_dirs() {
    let temp = std::env::temp_dir();
    cleanup_stale_ephemeral_dirs_in(&temp, is_process_alive);
    #[cfg(target_os = "linux")]
    {
        let base = session_temp_base(std::env::var_os("XDG_RUNTIME_DIR"));
        if base != temp {
            cleanup_stale_ephemeral_dirs_in(&base, is_process_alive);
        }
    }
}

fn cleanup_stale_ephemeral_dirs_in(base: &Path, is_alive: impl Fn(u32) -> bool) {
    const PREFIX: &str = "Sambler-session-";
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    let current_pid = std::process::id();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(PREFIX) else {
            continue;
        };
        let Some((pid_part, suffix)) = rest.split_once('-') else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_part.parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid == current_pid || is_alive(pid) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: OpenProcess only queries process existence and exit status.
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => {
                let mut exit_code = 0_u32;
                let ok = GetExitCodeProcess(handle, &mut exit_code).is_ok();
                let _ = CloseHandle(handle);
                // If GetExitCodeProcess fails, err on the side of keeping the folder.
                !ok || exit_code == STILL_ACTIVE.0 as u32
            }
            Err(err) => {
                // ERROR_INVALID_PARAMETER means no process exists with this PID.
                // ERROR_ACCESS_DENIED (or any other error) means the process may
                // exist under another privilege/session: keep its folder safe.
                if err.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                    false
                } else {
                    let _ = ERROR_ACCESS_DENIED;
                    true
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    if pid <= 0 {
        return true;
    }
    // SAFETY: kill(pid, 0) sends no signal and only checks whether `pid` exists.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn is_process_alive(_pid: u32) -> bool {
    true
}

#[cfg(windows)]
fn windows_local_app_data() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };
    // SAFETY: SHGetKnownFolderPath allocates a NUL-terminated UTF-16 buffer
    // released via CoTaskMemFree.
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).ok()?;
        let path = OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.0.cast()));
        (!path.is_empty()).then(|| PathBuf::from(path))
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn windows_local_app_data() -> Option<PathBuf> {
    None
}

pub(crate) fn is_transient_io_lock(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// Read a file that an antivirus, a backup or a sync tool may briefly hold.
fn read_with_retry(path: &Path) -> io::Result<Vec<u8>> {
    const RETRIES: usize = 12;
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(40);
    let mut attempt = 0;
    loop {
        match fs::read(path) {
            Err(err) if attempt < RETRIES && is_transient_io_lock(&err) => {
                attempt += 1;
                std::thread::sleep(RETRY_DELAY);
            }
            result => return result,
        }
    }
}

/// Forget the values this version cannot read but knows how to repair, rather
/// than refuse the whole file for them.
fn drop_unreadable_values(settings: &mut serde_json::Value) {
    let Some(settings) = settings.as_object_mut() else {
        return;
    };
    if settings.get("language").is_some_and(|language| {
        serde_json::from_value::<crate::model::Language>(language.clone()).is_err()
    }) {
        settings.remove("language");
    }
    let fits = |value: &serde_json::Value, max: u64| value.as_u64().is_some_and(|n| n <= max);
    if settings
        .get("draftMinutes")
        .is_some_and(|minutes| !fits(minutes, u8::MAX.into()))
    {
        settings.remove("draftMinutes");
    }
    if let Some(history) = settings
        .get_mut("history")
        .and_then(serde_json::Value::as_object_mut)
        && history
            .get("retentionDays")
            .is_some_and(|days| !fits(days, u16::MAX.into()))
    {
        history.remove("retentionDays");
    }
}

fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn probe_writable(dir: &Path) -> io::Result<()> {
    create_private_dir_all(dir)?;
    let probe = dir.join(format!(".write-probe-{}", uuid::Uuid::new_v4()));
    write_atomic(&probe, b"ok")?;
    fs::remove_file(probe)
}

/// Write `bytes` to `path` atomically (temp file in the same folder + rename),
/// retrying transient Windows sharing/access locks (Defender, OneDrive, Search).
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    const BACKOFF_MS: [u64; 4] = [15, 30, 60, 120];

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)?;
    }
    let tmp = dir.join(format!(".sambler-write-{}.tmp", uuid::Uuid::new_v4()));
    let mut opts = fs::File::options();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| {
        let mut attempt = 0;
        loop {
            match fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(err) if attempt < BACKOFF_MS.len() && is_transient_io_lock(&err) => {
                    std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsentRecord {
    version: u32,
    rambler_dictation: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessRecord {
    authority: String,
    api_key: String,
    android_package: String,
    android_cert: String,
}

impl Drop for AccessRecord {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.api_key.zeroize();
        self.android_package.zeroize();
        self.android_cert.zeroize();
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("this session does not save changes")]
    Ephemeral,
    #[error("could not write the data folder")]
    Io,
    #[error("data protection failed")]
    Protect,
    #[error("the portable edition never saves the Rambler access")]
    PortableAccess,
}

/// Settings and protected values for one data root.
pub struct Store {
    root: DataRoot,
    protector: Arc<dyn Protector>,
    /// The settings file exists but could not be read: what is in memory are
    /// defaults, which must not replace it.
    settings_unread: AtomicBool,
}

impl Store {
    pub fn new(root: DataRoot, protector: Arc<dyn Protector>) -> Self {
        Self {
            root,
            protector,
            settings_unread: AtomicBool::new(false),
        }
    }

    pub fn root(&self) -> &DataRoot {
        &self.root
    }

    /// Missing or unreadable settings fall back to defaults. A corrupt file is
    /// kept aside (`settings.json.bad`) rather than overwritten silently.
    /// An unrecognized `language` value (e.g. from a newer version) falls back
    /// cleanly to `Language::default()` without discarding the rest of the file.
    pub fn load_settings(&self) -> Settings {
        self.load_settings_with_locale(crate::i18n::system_locale())
    }

    fn load_settings_with_locale(&self, locale: crate::i18n::Locale) -> Settings {
        let path = self.root.dir.join(SETTINGS_FILE);
        // Missing, or still held by another program: that says nothing about its
        // content, so the file stays where it is.
        let bytes = match read_with_retry(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                let unread = err.kind() != io::ErrorKind::NotFound;
                self.settings_unread.store(unread, Ordering::Release);
                return Settings::default_for_locale(locale);
            }
        };
        self.settings_unread.store(false, Ordering::Release);
        let parsed = serde_json::from_slice::<serde_json::Value>(&bytes)
            .and_then(|mut value| {
                drop_unreadable_values(&mut value);
                serde_json::from_value::<Settings>(value)
            })
            .ok()
            .and_then(|mut settings| {
                // Repair what can be before judging the rest.
                settings.normalize();
                settings.validate().is_ok().then_some(settings)
            });
        parsed.unwrap_or_else(|| {
            if !self.root.ephemeral {
                let _ = fs::rename(&path, path.with_extension("json.bad"));
            }
            Settings::default_for_locale(locale)
        })
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), StoreError> {
        if self.root.ephemeral {
            return Err(StoreError::Ephemeral);
        }
        let path = self.root.dir.join(SETTINGS_FILE);
        // The next start reads them again. Until then, changes only hold for
        // this session, and the interface says so.
        if self.settings_unread.load(Ordering::Acquire) && path.exists() {
            return Err(StoreError::Io);
        }
        let mut ordinary = settings.clone();
        // Consent to archival is profile-bound, never trusted from plain JSON.
        ordinary.history.enabled = false;
        let bytes = serde_json::to_vec_pretty(&ordinary).map_err(|_| StoreError::Io)?;
        write_atomic(&path, &bytes).map_err(|_| StoreError::Io)
    }

    /// `false` when absent, unreadable under this Windows account, or from an
    /// older consent scope version (`< CONSENT_VERSION`).
    pub fn load_consent(&self) -> bool {
        let Ok(blob) = fs::read(self.root.dir.join(CONSENT_FILE)) else {
            return false;
        };
        let Ok(plain) = self.protector.unprotect(&blob) else {
            return false;
        };
        serde_json::from_slice::<ConsentRecord>(&plain)
            .map(|r| r.version == CONSENT_VERSION && r.rambler_dictation)
            .unwrap_or(false)
    }

    pub fn save_consent(&self, enabled: bool) -> Result<(), StoreError> {
        if self.root.ephemeral {
            return Err(StoreError::Ephemeral);
        }
        let record = ConsentRecord {
            version: CONSENT_VERSION,
            rambler_dictation: enabled,
        };
        let plain = Zeroizing::new(serde_json::to_vec(&record).map_err(|_| StoreError::Io)?);
        let blob = self
            .protector
            .protect(&plain)
            .map_err(|_| StoreError::Protect)?;
        write_atomic(&self.root.dir.join(CONSENT_FILE), &blob).map_err(|_| StoreError::Io)
    }

    pub fn can_remember_access(&self) -> bool {
        self.root.edition == Edition::Installed && !self.root.ephemeral
    }

    /// Remembered access (installed edition only).
    pub fn load_access(&self) -> Option<RamblerAccess> {
        if self.root.edition != Edition::Installed {
            return None;
        }
        let blob = fs::read(self.root.dir.join(ACCESS_FILE)).ok()?;
        let plain = self.protector.unprotect(&blob).ok()?;
        let record: AccessRecord = serde_json::from_slice(&plain).ok()?;
        RamblerAccess::new(
            &record.authority,
            Zeroizing::new(record.api_key.clone()),
            Zeroizing::new(record.android_package.clone()),
            Zeroizing::new(record.android_cert.clone()),
        )
        .ok()
    }

    pub fn save_access(&self, input: &AccessInput) -> Result<(), StoreError> {
        if !self.can_remember_access() {
            return Err(StoreError::PortableAccess);
        }
        let record = AccessRecord {
            authority: input.authority.trim().to_owned(),
            api_key: input.api_key.trim().to_owned(),
            android_package: input.android_package.trim().to_owned(),
            android_cert: input.android_cert.trim().to_owned(),
        };
        let plain = Zeroizing::new(serde_json::to_vec(&record).map_err(|_| StoreError::Io)?);
        let blob = self
            .protector
            .protect(&plain)
            .map_err(|_| StoreError::Protect)?;
        write_atomic(&self.root.dir.join(ACCESS_FILE), &blob).map_err(|_| StoreError::Io)
    }

    pub fn forget_access(&self) -> Result<(), StoreError> {
        if !self.can_remember_access() {
            return Ok(()); // This session has no authority to modify remembered access.
        }
        match fs::remove_file(self.root.dir.join(ACCESS_FILE)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(StoreError::Io),
        }
    }

    /// Whether the only way out for this profile is to start it over: its key no
    /// longer exists, or the stored one opens none of its files. A key that is
    /// merely locked or denied does not count: it may come back.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn protected_profile_recoverable(&self) -> bool {
        let (mut mismatched, mut unreadable) = (false, false);
        for name in PROTECTED_FILES {
            let blob = match fs::read(self.root.dir.join(name)) {
                Ok(blob) => blob,
                Err(error) => {
                    unreadable |= error.kind() != io::ErrorKind::NotFound;
                    continue;
                }
            };
            match self.protector.unprotect(&blob) {
                Err(ProtectError::KeyMissing) => return true,
                // One key protects them all.
                Ok(_) => return false,
                Err(ProtectError::KeyMismatch) => mismatched = true,
                Err(ProtectError::Unreadable | ProtectError::Protect) => unreadable = true,
            }
        }
        mismatched && !unreadable
    }

    /// Set the protected files of this profile aside, as
    /// `<name>.unreadable-<unix time>`, so that new ones can be created. Nothing
    /// is deleted.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn quarantine_unreadable_protected_files(&self) -> io::Result<()> {
        if self.root.ephemeral {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.protector
            .discard_malformed_key()
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        // The protected files last: they are what asks for a recovery again at
        // the next launch, should one of these moves fail.
        let names = || HISTORY_FILES.into_iter().chain(PROTECTED_FILES);
        let aside =
            |name: &str, stamp: u64| self.root.dir.join(format!("{name}.unreadable-{stamp}"));
        let mut stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        // Never over an earlier archive.
        while names().any(|name| aside(name, stamp).exists()) {
            stamp += 1;
        }
        for name in names() {
            match fs::rename(self.root.dir.join(name), aside(name, stamp)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Return the temporary folder to remove after the WebView has shut down.
    pub fn ephemeral_webview_dir(&self) -> Option<PathBuf> {
        self.root.ephemeral.then(|| self.root.webview_dir.clone())
    }
}

/// Access chosen at startup: the `RAMBLER_*` environment, then an access the
/// person replaced it with in Réglages, then the access built into Sambler
/// (so a first launch asks for nothing).
pub fn initial_access(store: &Store) -> (Option<RamblerAccess>, AccessSource, Option<AccessError>) {
    if matches!(RamblerAccess::from_environment(), Ok(None))
        && let Some(access) = store.load_access()
    {
        return (Some(access), AccessSource::Saved, None);
    }
    access_without_profile()
}

/// [`initial_access`] of a session whose profile must not be opened: it can
/// still dictate, but never with the access saved there.
pub fn access_without_profile() -> (Option<RamblerAccess>, AccessSource, Option<AccessError>) {
    match RamblerAccess::from_environment() {
        Ok(Some(access)) => (Some(access), AccessSource::Environment, None),
        Ok(None) => builtin_access(),
        Err(error) => (None, AccessSource::None, Some(error)),
    }
}

/// The access built into Sambler, as the startup triple.
pub fn builtin_access() -> (Option<RamblerAccess>, AccessSource, Option<AccessError>) {
    match RamblerAccess::builtin() {
        Ok(access) => (Some(access), AccessSource::Builtin, None),
        Err(error) => (None, AccessSource::None, Some(error)),
    }
}

pub fn access_status(
    access: Option<&RamblerAccess>,
    source: AccessSource,
    store: &Store,
) -> AccessStatus {
    AccessStatus {
        configured: access.is_some(),
        source: if access.is_some() {
            source
        } else {
            AccessSource::None
        },
        authority: access.map(|a| a.authority().to_owned()),
        can_remember: store.can_remember_access(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_access_is_valid_and_configures_a_first_launch() {
        let (access, source, error) = builtin_access();
        assert!(access.is_some() && error.is_none());
        assert_eq!(source, AccessSource::Builtin);
    }

    /// Test-only reversible protector (XOR), never used by the app.
    struct XorProtector;
    impl Protector for XorProtector {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
            Ok(plain.iter().map(|b| b ^ 0x5a).collect())
        }
        fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
            Ok(Zeroizing::new(blob.iter().map(|b| b ^ 0x5a).collect()))
        }
    }

    fn temp_root(edition: Edition) -> DataRoot {
        let dir = std::env::temp_dir().join(format!(
            "sambler-store-test-{}-{:?}-{}",
            std::process::id(),
            edition,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        DataRoot {
            edition,
            webview_dir: dir.join("WebView2"),
            dir,
            ephemeral: false,
        }
    }

    #[test]
    fn settings_round_trip_and_corrupt_file_is_set_aside() {
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        assert_eq!(
            store.load_settings(),
            Settings::default_for_locale(crate::i18n::system_locale())
        );
        let s = Settings {
            draft_minutes: 5,
            ..Settings::default()
        };
        store.save_settings(&s).unwrap();
        assert_eq!(store.load_settings().draft_minutes, 5);
        fs::write(root.dir.join(SETTINGS_FILE), b"{not json").unwrap();
        for locale in [crate::i18n::Locale::En, crate::i18n::Locale::Fr] {
            fs::write(root.dir.join(SETTINGS_FILE), b"{not json").unwrap();
            assert_eq!(
                store.load_settings_with_locale(locale),
                Settings::default_for_locale(locale)
            );
        }
        assert!(root.dir.join("settings.json.bad").exists());
        assert!(!root.dir.join(SETTINGS_FILE).exists());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn out_of_range_values_are_repaired_without_quarantining_settings() {
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        // Within the type of the field, then beyond it.
        for (minutes, days) in [("99", "999"), ("4000", "-1"), ("\"5\"", "1.5")] {
            fs::write(
                root.dir.join(SETTINGS_FILE),
                format!(
                    r#"{{"version":1,"language":"english","shortcut":"Alt+Space","draftMinutes":{minutes},"history":{{"enabled":false,"retentionDays":{days}}}}}"#
                ),
            )
            .unwrap();
            let loaded = store.load_settings();
            assert_eq!(loaded.draft_minutes, 10, "{minutes}");
            assert_eq!(loaded.history.retention_days, 7, "{days}");
            assert_eq!(loaded.language, crate::model::Language::English);
            assert_eq!(loaded.shortcut, "Alt+Space");
            assert!(root.dir.join(SETTINGS_FILE).exists());
            assert!(!root.dir.join("settings.json.bad").exists());
        }
        // Nothing can guess a shortcut.
        fs::write(
            root.dir.join(SETTINGS_FILE),
            br#"{"version":1,"shortcut":" "}"#,
        )
        .unwrap();
        store.load_settings();
        assert!(root.dir.join("settings.json.bad").exists());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_settings_file_is_never_set_aside() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        let path = root.dir.join(SETTINGS_FILE);
        fs::write(&path, br#"{"version":1,"shortcut":"Alt+Space"}"#).unwrap();
        let hold = || {
            fs::File::options()
                .read(true)
                .share_mode(4) // FILE_SHARE_DELETE only: it could be renamed.
                .open(&path)
                .unwrap()
        };
        let held = hold();
        assert_ne!(store.load_settings().shortcut, "Alt+Space");
        assert!(path.exists() && !root.dir.join("settings.json.bad").exists());
        drop(held);
        // Defaults never replace settings that were not read.
        assert!(store.save_settings(&Settings::default()).is_err());

        // Released shortly after: the settings are read after all.
        let held = hold();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            drop(held);
        });
        assert_eq!(store.load_settings().shortcut, "Alt+Space");
        release.join().unwrap();
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_temporary_session_has_a_private_folder_of_its_own() {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            session_temp_base(Some("/run/user/1000".into())),
            Path::new("/run/user/1000")
        );
        for unusable in [None, Some("".into()), Some("relative".into())] {
            assert_eq!(session_temp_base(unusable), std::env::temp_dir());
        }
        let root = temp_root(Edition::Installed);
        let session = ephemeral_root(root.clone());
        let mode = fs::metadata(&session.webview_dir)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        let _ = fs::remove_dir_all(&session.webview_dir);
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn fresh_install_settings_follow_locale_without_overwriting_existing_file() {
        use crate::i18n::Locale;
        use crate::model::{Language, UiLanguage};

        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(XorProtector));

        let en_fresh = store.load_settings_with_locale(Locale::En);
        assert_eq!(en_fresh.language, Language::English);
        assert_eq!(en_fresh.ui_language, UiLanguage::System);

        let fr_fresh = store.load_settings_with_locale(Locale::Fr);
        assert_eq!(fr_fresh.language, Language::French);
        assert_eq!(fr_fresh.ui_language, UiLanguage::System);

        fs::write(
            root.dir.join(SETTINGS_FILE),
            br#"{"version":1,"language":"french"}"#,
        )
        .unwrap();
        let preserved = store.load_settings_with_locale(Locale::En);
        assert_eq!(preserved.language, Language::French);
        assert_eq!(preserved.ui_language, UiLanguage::System);

        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn consent_is_protected_and_defaults_to_false() {
        let root = temp_root(Edition::Portable);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        assert!(!store.load_consent());
        store.save_consent(true).unwrap();
        let raw = fs::read(root.dir.join(CONSENT_FILE)).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("ramblerDictation"));
        assert!(store.load_consent());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn consent_v1_requires_fresh_confirmation_and_v2_round_trips() {
        let root = temp_root(Edition::Portable);
        let protector = Arc::new(XorProtector);
        let store = Store::new(root.clone(), protector.clone());
        let v1_plain = serde_json::to_vec(&ConsentRecord {
            version: 1,
            rambler_dictation: true,
        })
        .unwrap();
        let v1_blob = protector.protect(&v1_plain).unwrap();
        fs::write(root.dir.join(CONSENT_FILE), &v1_blob).unwrap();
        // A legacy v1 consent does not authorize the expanded v2 scope.
        assert!(!store.load_consent());

        store.save_consent(true).unwrap();
        let saved_blob = fs::read(root.dir.join(CONSENT_FILE)).unwrap();
        let saved_plain = protector.unprotect(&saved_blob).unwrap();
        let saved_record: ConsentRecord = serde_json::from_slice(&saved_plain).unwrap();
        assert_eq!(saved_record.version, CONSENT_VERSION);
        assert!(saved_record.rambler_dictation);
        assert!(store.load_consent());

        store.save_consent(false).unwrap();
        assert!(!store.load_consent());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn unknown_language_falls_back_to_french_without_quarantining_settings() {
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        fs::write(
            root.dir.join(SETTINGS_FILE),
            br#"{"version":1,"language":"klingon","shortcut":"Alt+Space","gesture":"toggle","draftMinutes":5}"#,
        )
        .unwrap();
        let loaded = store.load_settings();
        assert_eq!(loaded.language, crate::model::Language::French);
        assert_eq!(loaded.shortcut, "Alt+Space");
        assert_eq!(loaded.gesture, crate::model::Gesture::Toggle);
        assert_eq!(loaded.draft_minutes, 5);
        assert!(!root.dir.join("settings.json.bad").exists());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn portable_edition_never_writes_access() {
        let root = temp_root(Edition::Portable);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        let input = AccessInput {
            authority: "example.invalid:443".into(),
            api_key: "k".into(),
            android_package: "p".into(),
            android_cert: "c".into(),
            remember: true,
        };
        assert!(matches!(
            store.save_access(&input),
            Err(StoreError::PortableAccess)
        ));
        assert!(!root.dir.join(ACCESS_FILE).exists());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn rules_are_protected_conflicts_never_write_and_explicit_save_replaces_unreadable() {
        use crate::{ipc::PersonalRulesInput, text::LexiconEntry};
        let root = temp_root(Edition::Portable);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        let path = root.dir.join("personal-rules.bin");
        let mut rules = PersonalRulesInput {
            lexicon: vec![LexiconEntry {
                id: "one".into(),
                heard: "melusine".into(),
                written: "Mélusine privée".into(),
                enabled: true,
                apply_in_faithful: true,
            }],
            expressions: vec![],
        };
        assert!(store.save_personal_rules(&rules).unwrap().is_empty());
        let sealed = fs::read(&path).unwrap();
        assert!(
            !sealed
                .windows("Mélusine privée".len())
                .any(|w| w == "Mélusine privée".as_bytes())
        );
        assert_eq!(store.load_personal_rules().lexicon, rules.lexicon);
        let withheld = store.withheld_personal_rules();
        assert!(withheld.unreadable && withheld.lexicon.is_empty());
        let duplicate = LexiconEntry {
            id: "two".into(),
            written: "Other".into(),
            ..rules.lexicon[0].clone()
        };
        rules.lexicon.push(duplicate);
        assert!(!store.save_personal_rules(&rules).unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), sealed);
        fs::write(&path, b"unreadable profile").unwrap();
        assert!(store.load_personal_rules().unreadable);
        assert_eq!(fs::read(&path).unwrap(), b"unreadable profile");
        rules.lexicon.pop();
        let mut ephemeral = root.clone();
        ephemeral.ephemeral = true;
        assert!(
            Store::new(ephemeral, Arc::new(XorProtector))
                .save_personal_rules(&rules)
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read(&path).unwrap(), b"unreadable profile");
        assert!(store.save_personal_rules(&rules).unwrap().is_empty());
        assert!(!store.load_personal_rules().unreadable);
        assert!(matches!(
            set_startup(&root, true),
            Err(StartupError::Portable)
        ));
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn history_opt_in_is_profile_bound_and_invalid_policy_is_preserved() {
        let root = temp_root(Edition::Portable);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        let settings = Settings {
            history: crate::settings::HistoryOptions {
                enabled: true,
                retention_days: 30,
            },
            ..Settings::default()
        };
        store.save_settings(&settings).unwrap();
        assert!(!store.load_settings().history.enabled);
        assert!(store.load_history_options().unwrap().is_none());
        store.save_history_options(&settings.history).unwrap();
        assert_eq!(
            store.load_history_options().unwrap(),
            Some(settings.history)
        );
        assert!(!store.protected_profile_unreadable());
        let path = root.dir.join("history-policy.bin");
        fs::write(&path, b"foreign profile").unwrap();
        assert!(store.protected_profile_unreadable());
        assert_eq!(fs::read(&path).unwrap(), b"foreign profile");
        let _ = fs::remove_dir_all(&root.dir);
    }

    /// A protector whose answer to any read is fixed.
    struct Refusing(ProtectError);
    impl Protector for Refusing {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
            XorProtector.protect(plain)
        }
        fn unprotect(&self, _: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
            Err(self.0)
        }
    }

    #[test]
    fn a_missing_or_foreign_key_makes_a_profile_recoverable() {
        let root = temp_root(Edition::Installed);
        let store = |protector: Arc<dyn Protector>| Store::new(root.clone(), protector);
        let missing = || store(Arc::new(Refusing(ProtectError::KeyMissing)));
        // A first launch has no key either.
        let mismatched = || store(Arc::new(Refusing(ProtectError::KeyMismatch)));
        assert!(!missing().protected_profile_recoverable());
        assert!(!mismatched().protected_profile_recoverable());
        for name in PROTECTED_FILES {
            fs::write(root.dir.join(name), b"sealed").unwrap();
            assert!(missing().protected_profile_recoverable(), "{name}");
            assert!(mismatched().protected_profile_recoverable(), "{name}");
            assert!(!store(Arc::new(XorProtector)).protected_profile_recoverable());
            let locked = store(Arc::new(Refusing(ProtectError::Unreadable)));
            assert!(!locked.protected_profile_recoverable(), "{name}");
            fs::remove_file(root.dir.join(name)).unwrap();
        }
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn a_single_file_that_opens_or_is_withheld_keeps_a_mismatched_profile() {
        /// Answers according to the content of the file.
        struct ByContent;
        impl Protector for ByContent {
            fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
                Ok(plain.to_vec())
            }
            fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
                match blob {
                    b"good" => Ok(Zeroizing::new(blob.to_vec())),
                    b"locked" => Err(ProtectError::Unreadable),
                    b"gone" => Err(ProtectError::KeyMissing),
                    _ => Err(ProtectError::KeyMismatch),
                }
            }
        }
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(ByContent));
        for name in PROTECTED_FILES {
            fs::write(root.dir.join(name), b"other key").unwrap();
        }
        assert!(store.protected_profile_recoverable());
        for name in PROTECTED_FILES {
            for (content, recoverable) in [
                (b"good".as_slice(), false),
                (b"locked", false),
                (b"gone", true),
            ] {
                fs::write(root.dir.join(name), content).unwrap();
                assert_eq!(store.protected_profile_recoverable(), recoverable, "{name}");
            }
            fs::write(root.dir.join(name), b"other key").unwrap();
        }
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_quarantine_is_offered_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(Refusing(ProtectError::KeyMissing)));
        for name in PROTECTED_FILES.into_iter().chain(HISTORY_FILES) {
            fs::write(root.dir.join(name), b"sealed").unwrap();
        }
        // Another program holds the database, which cannot be moved.
        let held = fs::File::options()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ
            .open(root.dir.join(history::HISTORY_FILE))
            .unwrap();
        assert!(store.quarantine_unreadable_protected_files().is_err());
        assert!(store.protected_profile_recoverable());
        drop(held);
        store.quarantine_unreadable_protected_files().unwrap();
        assert!(!store.protected_profile_recoverable());
        assert!(!root.dir.join(history::HISTORY_FILE).exists());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn quarantine_sets_every_protected_file_aside_and_starts_afresh() {
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(Refusing(ProtectError::KeyMissing)));
        store.save_settings(&Settings::default()).unwrap();
        // Nothing to archive is not an error.
        store.quarantine_unreadable_protected_files().unwrap();
        let archives = |name: &str| -> Vec<Vec<u8>> {
            let prefix = format!("{name}.unreadable-");
            let mut found: Vec<_> = fs::read_dir(&root.dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .and_then(|name| name.strip_prefix(&prefix))
                        .is_some_and(|stamp| stamp.parse::<u64>().is_ok())
                })
                .map(|path| fs::read(path).unwrap())
                .collect();
            found.sort();
            found
        };

        // Twice within the same second: the first archives are kept.
        let present = || {
            PROTECTED_FILES
                .into_iter()
                .chain(["history.sqlite3", "history.sqlite3-wal"])
        };
        for generation in ["1", "2"] {
            for name in present() {
                fs::write(root.dir.join(name), format!("{generation}{name}")).unwrap();
            }
            store.quarantine_unreadable_protected_files().unwrap();
            assert!(!store.protected_profile_recoverable());
            assert!(!store.protected_profile_unreadable());
        }
        for name in present() {
            assert!(!root.dir.join(name).exists(), "{name}");
            let expected = [format!("1{name}"), format!("2{name}")].map(String::into_bytes);
            assert_eq!(archives(name), expected, "{name}");
        }
        assert!(archives("history.sqlite3-shm").is_empty());
        // Ordinary settings are readable: they stay.
        assert!(root.dir.join(SETTINGS_FILE).exists());

        // A session that saves nothing moves nothing.
        fs::write(root.dir.join(CONSENT_FILE), b"sealed").unwrap();
        let mut ephemeral = root.clone();
        ephemeral.ephemeral = true;
        let store = Store::new(ephemeral, Arc::new(XorProtector));
        assert!(store.quarantine_unreadable_protected_files().is_err());
        assert!(root.dir.join(CONSENT_FILE).exists());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn ephemeral_and_portable_sessions_leave_existing_access_untouched() {
        for (edition, ephemeral) in [(Edition::Installed, true), (Edition::Portable, false)] {
            let mut root = temp_root(edition);
            root.ephemeral = ephemeral;
            let path = root.dir.join(ACCESS_FILE);
            fs::write(&path, b"existing protected profile").unwrap();
            let store = Store::new(root.clone(), Arc::new(XorProtector));
            store.forget_access().unwrap();
            let preserved = fs::read(path).ok();
            fs::remove_dir_all(&root.dir).unwrap();
            assert_eq!(
                preserved.as_deref(),
                Some(b"existing protected profile".as_slice())
            );
        }
    }

    #[test]
    fn atomic_write_does_not_touch_a_preexisting_temp_file() {
        let root = temp_root(Edition::Installed);
        let path = root.dir.join(SETTINGS_FILE);
        let temp = path.with_extension("tmp");
        fs::write(&temp, b"other writer").unwrap();
        write_atomic(&path, b"updated").unwrap();
        let result = (fs::read(&path).unwrap(), fs::read(&temp).ok());
        fs::remove_dir_all(&root.dir).unwrap();
        assert_eq!(
            result,
            (b"updated".to_vec(), Some(b"other writer".to_vec()))
        );
    }

    #[test]
    fn installed_access_round_trip() {
        let root = temp_root(Edition::Installed);
        let store = Store::new(root.clone(), Arc::new(XorProtector));
        let input = AccessInput {
            authority: "example.invalid:443".into(),
            api_key: "invented-key".into(),
            android_package: "invented.package".into(),
            android_cert: "invented-cert".into(),
            remember: true,
        };
        store.save_access(&input).unwrap();
        let access = store.load_access().expect("access");
        assert_eq!(access.authority(), "example.invalid:443");
        store.forget_access().unwrap();
        assert!(store.load_access().is_none());
        let _ = fs::remove_dir_all(&root.dir);
    }

    #[test]
    fn cleanup_stale_ephemeral_dirs_only_removes_dead_pids() {
        let base = std::env::temp_dir().join(format!(
            "sambler-ephemeral-cleanup-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&base).unwrap();
        let current = base.join(format!("Sambler-session-{}-12345", std::process::id()));
        let alive_other = base.join("Sambler-session-424242-99999");
        let dead_other = base.join("Sambler-session-989898-11111");
        let unrelated = base.join("other-folder");
        for dir in [&current, &alive_other, &dead_other, &unrelated] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("marker.txt"), b"x").unwrap();
        }
        cleanup_stale_ephemeral_dirs_in(&base, |pid| pid == 424242);
        assert!(current.exists());
        assert!(alive_other.exists());
        assert!(!dead_other.exists());
        assert!(unrelated.exists());
        let _ = fs::remove_dir_all(&base);
    }
}
