//! Native Linux implementations of the dictation controller ports
//! (X11 + Wayland full support).

pub(crate) mod clipboard;
pub(crate) mod events;
pub(crate) mod insertion;
pub mod keyboard;
pub(crate) mod microphone;
pub(crate) mod protector;
pub(crate) mod session;
pub mod sound;
pub(crate) mod target;

pub use clipboard::LinuxClipboard;
pub use events::LogindSystemEvents;
pub use insertion::LinuxInserter;
pub use microphone::LinuxMicrophone;
pub use protector::LinuxProtector;
pub use target::LinuxTargetProbe;

static INSERTION_METHOD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Process-wide insertion preference (Paste vs Typing); set by the shell at
/// startup and whenever settings change.
pub fn set_insertion_method(method: crate::settings::InsertionMethod) {
    use crate::settings::InsertionMethod::*;
    let code = match method {
        Paste => 0,
        Typing => 1,
    };
    INSERTION_METHOD.store(code, std::sync::atomic::Ordering::Relaxed);
}

pub fn insertion_method() -> crate::settings::InsertionMethod {
    match INSERTION_METHOD.load(std::sync::atomic::Ordering::Relaxed) {
        1 => crate::settings::InsertionMethod::Typing,
        _ => crate::settings::InsertionMethod::Paste,
    }
}

/// Best-effort launch of the desktop environment's sound/microphone settings.
pub fn open_mic_privacy_settings() {
    use std::process::{Command, Stdio};
    let candidates: &[(&str, &[&str])] = &[
        ("gnome-control-center", &["sound"]),
        ("systemsettings", &["kcm_pulseaudio"]),
        ("systemsettings5", &["kcm_pulseaudio"]),
        ("pavucontrol", &[]),
        ("xfce4-settings-manager", &[]),
    ];
    for &(bin, args) in candidates {
        if let Ok(mut child) = Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            // Reap the spawned settings process on a detached thread so it never becomes a zombie.
            let _ = std::thread::Builder::new()
                .name("sambler-reap-settings".into())
                .spawn(move || {
                    let _ = child.wait();
                });
            return;
        }
    }
}
