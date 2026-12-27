//! macOS permissions reported to the WebView (`get_platform_info`).

use crate::ipc::{MicrophonePermission, PlatformInfo};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    /// No argument, only reads the TCC state of this process. The result is a
    /// `Boolean`, i.e. an `unsigned char`.
    safe fn AXIsProcessTrusted() -> u8;
}

/// Accessibility permission, read without showing the system prompt.
pub fn accessibility_granted() -> bool {
    AXIsProcessTrusted() != 0
}

/// Microphone permission, read without showing the system prompt.
pub fn microphone_permission() -> MicrophonePermission {
    super::microphone::microphone_permission()
}

pub fn platform_info() -> PlatformInfo {
    PlatformInfo::macos(accessibility_granted(), microphone_permission())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::PlatformOs;

    #[test]
    fn platform_info_reports_macos_and_both_permissions() {
        let info = platform_info();
        assert_eq!(info.os, PlatformOs::Macos);
        assert_eq!(info.accessibility_granted, Some(accessibility_granted()));
        assert_eq!(info.microphone_permission, Some(microphone_permission()));
    }
}
