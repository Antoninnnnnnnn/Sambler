//! Native macOS implementations of the dictation controller ports
//! (Apple Silicon & Intel, macOS 13 Ventura+).

pub(crate) mod clipboard;
pub(crate) mod events;
pub(crate) mod insertion;
pub mod keyboard;
pub(crate) mod microphone;
pub(crate) mod protector;
pub(crate) mod session;
pub mod sound;
pub(crate) mod target;

pub use clipboard::MacClipboard;
pub use events::MacSystemEvents;
pub use insertion::MacInserter;
pub use microphone::MacMicrophone;
pub use protector::MacProtector;
pub use target::MacTargetProbe;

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

fn open_system_settings_url(url: &str) {
    use std::process::{Command, Stdio};
    if let Ok(mut child) = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let _ = std::thread::Builder::new()
            .name("sambler-reap-open".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

/// Open macOS System Settings → Privacy & Security → Microphone.
pub fn open_mic_privacy_settings() {
    open_system_settings_url(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
    );
}

/// Ask macOS for the Accessibility permission. Its answer is not needed here:
/// this is what adds Sambler to the list of System Settings, where the user
/// would otherwise have to find the application by hand.
fn request_accessibility() {
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        static kAXTrustedCheckOptionPrompt: &'static CFString;
        fn AXIsProcessTrustedWithOptions(options: &CFDictionary) -> u8;
    }
    // SAFETY: a constant initialized when the framework loads.
    let prompt = unsafe { kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::from_slices(&[prompt], &[CFBoolean::new(true)]);
    // SAFETY: the documented option, with its documented type.
    unsafe { AXIsProcessTrustedWithOptions(options.as_opaque()) };
}

/// Open macOS System Settings → Privacy & Security → Accessibility, with
/// Sambler in the list.
pub fn open_accessibility_settings() {
    request_accessibility();
    open_system_settings_url(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
    );
}
