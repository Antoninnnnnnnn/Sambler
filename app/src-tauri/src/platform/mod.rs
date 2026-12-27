//! Real platform implementations of `crate::ports` for Windows and Linux.

pub(crate) mod pcm;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(windows)]
pub mod windows;

/// Cross-platform subtle acoustic confirmation earcons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Earcon {
    Start,
    Stop,
    Error,
}

/// Play a subtle acoustic earcon asynchronously without blocking the caller.
pub fn play_earcon(kind: Earcon) {
    #[cfg(windows)]
    {
        let mapped = match kind {
            Earcon::Start => windows::sound::Earcon::Start,
            Earcon::Stop => windows::sound::Earcon::Stop,
            Earcon::Error => windows::sound::Earcon::Error,
        };
        windows::sound::play(mapped);
    }
    #[cfg(target_os = "linux")]
    {
        linux::sound::play(kind);
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = kind;
}

/// Open the OS microphone privacy / sound input settings when available.
pub fn open_mic_privacy_settings() {
    #[cfg(windows)]
    windows::open_mic_privacy_settings();
    #[cfg(target_os = "linux")]
    linux::open_mic_privacy_settings();
}

/// Runtime platform metadata reported to the WebView (`get_platform_info`).
pub fn platform_info() -> crate::ipc::PlatformInfo {
    #[cfg(windows)]
    {
        crate::ipc::PlatformInfo::windows()
    }
    #[cfg(target_os = "linux")]
    {
        linux::session::platform_info()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        crate::ipc::PlatformInfo::windows()
    }
}
