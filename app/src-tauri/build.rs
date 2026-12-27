/// Every command of `shell::commands`. Declaring them makes Tauri refuse the
/// ones a window was not granted: `capabilities/main.json` grants them all to
/// the main window, and the floating bar gets none.
const COMMANDS: &[&str] = &[
    "get_state",
    "get_settings",
    "save_settings",
    "list_microphones",
    "start_mic_test",
    "stop_mic_test",
    "set_shortcut_capture",
    "set_consent",
    "get_access",
    "set_access",
    "clear_access",
    "retry_connection",
    "dictate_in_sambler",
    "finish_take",
    "cancel_take",
    "get_draft",
    "get_recent_drafts",
    "copy_draft",
    "clear_draft",
    "get_stats",
    "get_activity",
    "get_known_apps",
    "open_mic_privacy_settings",
    "open_accessibility_settings",
    "get_platform_info",
    "copy_setup_command",
    "preview_render",
    "get_personal_rules",
    "save_personal_rules",
    "get_voice_commands",
    "list_notes",
    "get_note",
    "copy_note",
    "save_note",
    "delete_note",
    "get_history",
    "copy_history_entry",
    "delete_history_entry",
    "clear_history",
    "get_history_status",
    "skip_history_next_take",
    "set_launch_at_startup",
    "pick_audio_file",
    "transcribe_file",
    "cancel_transcription",
    "list_transcriptions",
];

fn main() {
    let target = |name: &str| std::env::var(name).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "windows" && target("CARGO_CFG_TARGET_ENV") == "msvc" {
        // Windows N and KN come without Media Foundation. Linked the usual way,
        // it would keep Sambler from starting; it is only loaded to read an
        // audio file, after `transcribe::native` checked that it is there.
        for library in ["mfplat.dll", "mfreadwrite.dll"] {
            println!("cargo:rustc-link-arg=/DELAYLOAD:{library}");
        }
        println!("cargo:rustc-link-lib=delayimp");
    }
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("tauri-build failed");
}
