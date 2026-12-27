//! macOS permissions reported to the WebView (`get_platform_info`).

use super::{keyboard::can_create_active_tap, target::accessibility_trusted};
use crate::ipc::{MicrophonePermission, PlatformInfo};

/// Whether macOS really lets Sambler control other applications. The Accessibility
/// answer alone is stale once Sambler was removed from the list ("−" button):
/// it stays positive while every synthetic key is dropped.
pub(crate) fn can_control() -> bool {
    accessibility_trusted() && can_create_active_tap()
}

/// Accessibility permission, read without showing the system prompt.
pub fn accessibility_granted() -> bool {
    can_control()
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
