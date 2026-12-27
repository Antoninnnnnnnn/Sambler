//! Tauri shell: windows, commands, global shortcuts, tray and native indicator.
//!
//! Startup order matters: the data root (installed or portable) is resolved
//! before any WebView exists, then the main window is created from Rust with
//! its WebView2 data folder inside that root.

mod commands;
mod hotkey;
#[cfg(windows)]
mod indicator;
mod mic_test;
mod overlay;
mod relay;
#[path = "../transcribe/mod.rs"]
mod transcribe;
mod tray;
#[cfg_attr(not(windows), allow(dead_code))]
mod webview2;

use crate::controller::{Controller, ControllerDeps, ControllerHandle, ControllerInit};
use crate::i18n::{Locale, system_locale, t};
use crate::ipc::{AccessSource, PersonalRules};
use crate::model::SystemEvent;
use crate::ports::{Microphone, SystemEvents};
use crate::rambler::RamblerAccess;
use crate::settings::Settings;
use crate::storage::history::History;
use crate::storage::{self, DataRoot, RootError, Store};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Manager, WebviewWindowBuilder, WindowEvent};

pub const MAIN_WINDOW: &str = "main";

/// Access currently in effect and where it came from.
pub struct AccessState {
    pub access: Option<RamblerAccess>,
    pub source: AccessSource,
}

/// Shared by every command and background task.
pub struct AppState {
    pub controller: ControllerHandle,
    pub store: Store,
    pub settings: Mutex<Settings>,
    pub settings_notify: Arc<tokio::sync::Notify>,
    pub(crate) personal_rules: Mutex<Arc<PersonalRules>>,
    pub(crate) history: History,
    notes: Arc<storage::notes::Notes>,
    /// Private clipboard writer (excluded from Win+V history and cloud sync).
    clipboard: Arc<dyn crate::ports::Clipboard>,
    pub consent: Mutex<bool>,
    consent_write: Mutex<()>,
    settings_write: Mutex<()>,
    access_write: Mutex<()>,
    rules_write: Mutex<()>,
    exit_ready: AtomicBool,
    /// Kept here because asking the window goes through the UI thread.
    pub main_window_visible: Arc<AtomicBool>,
    pub access: Mutex<AccessState>,
    pub microphone: Arc<dyn Microphone>,
    mic_test: Arc<mic_test::MicTest>,
    transcriptions: Arc<transcribe::Transcriptions>,
    #[cfg(windows)]
    wasapi: Arc<crate::platform::windows::WasapiMicrophone>,
    #[cfg(windows)]
    pub(crate) keyboard_hook: Option<Arc<crate::platform::windows::keyboard::KeyboardHook>>,
    #[cfg(target_os = "linux")]
    linux_mic: Arc<crate::platform::linux::LinuxMicrophone>,
    #[cfg(target_os = "linux")]
    pub(crate) linux_keyboard_hook:
        Option<Arc<crate::platform::linux::keyboard::LinuxKeyboardHook>>,
    #[cfg(target_os = "macos")]
    mac_mic: Arc<crate::platform::macos::MacMicrophone>,
    #[cfg(target_os = "macos")]
    mac_inserter: Arc<crate::platform::macos::MacInserter>,
    #[cfg(target_os = "macos")]
    pub(crate) mac_keyboard_hook: Option<Arc<crate::platform::macos::keyboard::MacKeyboardHook>>,
    /// Keeps the lock/suspend subscription alive.
    pub _system_events: Mutex<Option<crate::ports::Subscription>>,
}

/// A Wayland compositor ignores where the floating bar asks to be and gives it
/// the focus, away from the field being dictated into. Through XWayland it is
/// placed exactly and never focused. An explicit `GDK_BACKEND` is respected.
#[cfg(any(target_os = "linux", test))]
fn prefers_xwayland(
    wayland_display: Option<&std::ffi::OsStr>,
    display: Option<&std::ffi::OsStr>,
    gdk_backend: Option<&std::ffi::OsStr>,
) -> bool {
    let set = |value: Option<&std::ffi::OsStr>| value.is_some_and(|value| !value.is_empty());
    set(wayland_display) && set(display) && gdk_backend.is_none()
}

pub fn run() {
    #[cfg(target_os = "linux")]
    {
        let var = |name: &str| std::env::var_os(name);
        if prefers_xwayland(
            var("WAYLAND_DISPLAY").as_deref(),
            var("DISPLAY").as_deref(),
            var("GDK_BACKEND").as_deref(),
        ) {
            // SAFETY: first statement of the program, before GTK starts and
            // before any other thread exists.
            unsafe { std::env::set_var("GDK_BACKEND", "x11") };
        }
    }
    let sys_locale = system_locale();
    let _ = std::thread::Builder::new()
        .name("sambler-ephemeral-cleanup".into())
        .spawn(storage::cleanup_stale_ephemeral_dirs);
    match webview2::runtime_status() {
        webview2::RuntimeStatus::Ready => {}
        webview2::RuntimeStatus::Missing => {
            show_fatal(webview2::missing_message(sys_locale));
            return;
        }
        webview2::RuntimeStatus::Outdated => {
            show_fatal(webview2::outdated_message(sys_locale));
            return;
        }
    }
    let root = match storage::resolve_root() {
        Ok(root) => root,
        Err(RootError::NotWritable { root }) => {
            if ask_ephemeral_session(&root, sys_locale) {
                storage::ephemeral_root(root)
            } else {
                // Windows just asked; elsewhere, never quit without a word.
                #[cfg(not(windows))]
                show_fatal(t(
                    sys_locale,
                    "Sambler ne peut pas écrire dans son dossier de données. Vérifiez \
                     l’espace disque et les droits d’accès de ce dossier, puis relancez Sambler.",
                    "Sambler cannot write to its data folder. Check the free disk space and \
                     the permissions of that folder, then start Sambler again.",
                ));
                return;
            }
        }
        Err(_) => {
            show_fatal(t(
                sys_locale,
                "Sambler ne trouve pas son dossier de données.",
                "Sambler cannot locate its data folder.",
            ));
            return;
        }
    };

    let (cleanup, temporary_dirs) = std::sync::mpsc::channel();
    let mut shutting_down = false;
    let builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }));
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());
    builder
        .invoke_handler(tauri::generate_handler![
            commands::get_state,
            commands::get_settings,
            commands::save_settings,
            commands::list_microphones,
            commands::start_mic_test,
            commands::stop_mic_test,
            commands::set_shortcut_capture,
            commands::set_consent,
            commands::get_access,
            commands::set_access,
            commands::clear_access,
            commands::retry_connection,
            commands::dictate_in_sambler,
            commands::finish_take,
            commands::cancel_take,
            commands::get_draft,
            commands::get_recent_drafts,
            commands::copy_draft,
            commands::clear_draft,
            commands::get_stats,
            commands::get_activity,
            commands::get_known_apps,
            commands::open_mic_privacy_settings,
            commands::open_accessibility_settings,
            commands::get_platform_info,
            commands::copy_setup_command,
            commands::preview_render,
            commands::get_personal_rules,
            commands::save_personal_rules,
            commands::get_voice_commands,
            commands::list_notes,
            commands::get_note,
            commands::copy_note,
            commands::save_note,
            commands::delete_note,
            commands::get_history,
            commands::copy_history_entry,
            commands::delete_history_entry,
            commands::clear_history,
            commands::get_history_status,
            commands::skip_history_next_take,
            commands::set_launch_at_startup,
            commands::pick_audio_file,
            commands::transcribe_file,
            commands::cancel_transcription,
            commands::list_transcriptions,
        ])
        .setup(move |app| {
            setup(app, root.clone())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Sambler")
        .run_return(move |app, event| match event {
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                if let Some(state) = app.try_state::<AppState>() {
                    if state.exit_ready.load(Ordering::Acquire) {
                        return;
                    }
                    api.prevent_exit();
                    if !std::mem::replace(&mut shutting_down, true) {
                        #[cfg(windows)]
                        if let Some(hook) = &state.keyboard_hook {
                            hook.set_capture_paused(false);
                            hook.unbind();
                            hook.set_escape_active(false);
                        }
                        #[cfg(target_os = "linux")]
                        if let Some(hook) = &state.linux_keyboard_hook {
                            hook.set_capture_paused(false);
                            hook.unbind();
                            hook.set_escape_active(false);
                        }
                        #[cfg(target_os = "macos")]
                        release_mac_keyboard(&state);
                        state.mic_test.close();
                        state.controller.request_shutdown();
                        let app = app.clone();
                        // Keep the event loop pumping while capture, the engine,
                        // and storage finish their blocking work.
                        tauri::async_runtime::spawn(async move {
                            let state = app.state::<AppState>();
                            let _ = tokio::join!(
                                state.controller.shutdown(),
                                // A test may be waiting for the answer to the
                                // system microphone prompt.
                                tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    state.mic_test.drain(),
                                ),
                                state.transcriptions.shutdown(),
                            );
                            #[cfg(windows)]
                            {
                                let wasapi = state.wasapi.clone();
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(3),
                                    tauri::async_runtime::spawn_blocking(move || {
                                        wasapi.join_late_open()
                                    }),
                                )
                                .await;
                            }
                            #[cfg(target_os = "linux")]
                            {
                                state.linux_mic.disarm_standby();
                            }
                            #[cfg(target_os = "macos")]
                            {
                                state.mac_mic.disarm_standby();
                            }
                            state.exit_ready.store(true, Ordering::Release);
                            app.exit(code.unwrap_or(0));
                        });
                    }
                }
            }
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } => {
                // The floating bar counts as a visible window.
                let shown = app
                    .try_state::<AppState>()
                    .is_some_and(|state| state.main_window_visible.load(Ordering::Acquire));
                let minimized = app
                    .get_webview_window(MAIN_WINDOW)
                    .is_some_and(|window| window.is_minimized().unwrap_or(false));
                if !has_visible_windows || !shown || minimized {
                    show_main_window(app);
                }
            }
            tauri::RunEvent::Exit => {
                // "Quit" of the Dock and logging out end the application without
                // `ExitRequested`.
                #[cfg(target_os = "macos")]
                if let Some(state) = app.try_state::<AppState>()
                    && !state.exit_ready.load(Ordering::Acquire)
                {
                    shut_down_mac_now(&state);
                }
                // So does the end of a Windows session.
                #[cfg(windows)]
                if let Some(state) = app.try_state::<AppState>()
                    && !state.exit_ready.load(Ordering::Acquire)
                {
                    shut_down_windows_now(&state);
                }
                if let Some(dir) = app
                    .try_state::<AppState>()
                    .and_then(|state| state.store.ephemeral_webview_dir())
                {
                    let _ = cleanup.send(dir);
                }
            }
            _ => (),
        });
    // WebView2 may release its user-data locks shortly after its controller
    // closes. Never attempt this while the live WebView still owns the files.
    if let Ok(dir) = temporary_dirs.try_recv() {
        for _ in 0..20 {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        eprintln!("Sambler: temporary WebView profile cleanup failed");
    }
}

#[cfg(target_os = "macos")]
fn release_mac_keyboard(state: &AppState) {
    if let Some(hook) = &state.mac_keyboard_hook {
        hook.set_capture_paused(false);
        hook.unbind();
        hook.set_escape_active(false);
    }
}

/// Clean shutdown when macOS leaves no time for the usual one. Blocks the main
/// thread, for a bounded time: the process ends when this returns.
#[cfg(target_os = "macos")]
fn shut_down_mac_now(state: &AppState) {
    release_mac_keyboard(state);
    state.mic_test.close();
    state.controller.request_shutdown();
    let (microphone, inserter) = (state.mac_mic.clone(), state.mac_inserter.clone());
    let finished = async {
        let native = tauri::async_runtime::spawn_blocking(move || {
            microphone.disarm_standby();
            inserter.flush_pending_restore();
        });
        let _ = tokio::join!(
            state.controller.shutdown(),
            state.transcriptions.shutdown(),
            native,
        );
    };
    let _ = tauri::async_runtime::block_on(async {
        tokio::time::timeout(std::time::Duration::from_millis(2500), finished).await
    });
    // `run` may never get to its own cleanup.
    if let Some(dir) = state.store.ephemeral_webview_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Clean shutdown when Windows leaves no time for the usual one. Blocks the UI
/// thread, for a bounded time: the process ends when this returns.
#[cfg(windows)]
fn shut_down_windows_now(state: &AppState) {
    if let Some(hook) = &state.keyboard_hook {
        hook.set_capture_paused(false);
        hook.unbind();
        hook.set_escape_active(false);
    }
    state.mic_test.close();
    state.controller.request_shutdown();
    state.wasapi.disarm_standby();
    let finished = async {
        // On its own: whatever delays the controller, the user gets their
        // clipboard back.
        let clipboard = tauri::async_runtime::spawn_blocking(
            crate::platform::windows::clipboard::flush_pending_restore,
        );
        let _ = tokio::join!(
            state.controller.shutdown(),
            state.transcriptions.shutdown(),
            clipboard,
        );
    };
    let _ = tauri::async_runtime::block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(2), finished).await
    });
    // `run` may never get to its own cleanup. WebView2 may still hold some files,
    // left to the next launch.
    if let Some(dir) = state.store.ephemeral_webview_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn setup(app: &mut tauri::App, root: DataRoot) -> Result<(), Box<dyn std::error::Error>> {
    let platform = Platform::new();
    let store = Store::new(root.clone(), platform.protector.clone());
    let foreign = store.protected_profile_unreadable();
    // On macOS the key itself may be gone or replaced: a permanent read-only
    // session would then be the only thing left, unless the user starts over.
    #[cfg(target_os = "macos")]
    let (foreign, key_lost) = if !root.ephemeral && store.protected_profile_recoverable() {
        (!reset_mac_profile(&store, system_locale()), true)
    } else {
        (foreign, false)
    };
    let root = if foreign && !root.ephemeral {
        #[cfg(windows)]
        {
            use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO};
            if message_box(
                t(
                    system_locale(),
                    "Les choix protégés de ce profil sont illisibles. Ouvrir pour cette session sans modifier les données existantes ?",
                    "The protected settings in this profile cannot be read. Open for this session without modifying existing data?",
                ),
                MB_ICONWARNING | MB_YESNO,
            ) != IDYES.0
            {
                app.handle().exit(0);
                return Ok(());
            }
        }
        #[cfg(target_os = "linux")]
        show_notice(t(
            system_locale(),
            "Le trousseau système est verrouillé ou illisible. Sambler s’ouvre pour cette session \
             sans modifier vos données : déverrouillez le trousseau, puis relancez Sambler pour \
             retrouver votre accès, vos règles et votre historique.",
            "The system keyring is locked or cannot be read. Sambler is opening for this session \
             without modifying your data: unlock the keyring, then restart Sambler to get your \
             access, rules and history back.",
        ));
        #[cfg(target_os = "macos")]
        if !key_lost {
            show_mac_notice(t(
                system_locale(),
                "Le trousseau macOS est verrouillé ou illisible. Sambler s’ouvre pour cette \
                 session sans modifier vos données : déverrouillez votre trousseau, puis relancez \
                 Sambler pour retrouver votre accès, vos règles et votre historique.",
                "The macOS Keychain is locked or cannot be read. Sambler is opening for this \
                 session without modifying your data: unlock your Keychain, then restart Sambler \
                 to get your access, rules and history back.",
            ));
        }
        storage::ephemeral_root(root)
    } else {
        root
    };
    let store = Store::new(root.clone(), platform.protector.clone());
    let mut settings = store.load_settings();
    settings.history = if root.ephemeral {
        crate::settings::HistoryOptions::default()
    } else {
        store
            .load_history_options()
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    settings.launch_at_startup = storage::startup_enabled(&root);
    #[cfg(windows)]
    {
        crate::platform::windows::set_insertion_method(settings.insertion);
        platform
            .wasapi
            .set_audio_mode(settings.mic_audio_mode.into());
    }
    #[cfg(target_os = "linux")]
    {
        crate::platform::linux::set_insertion_method(settings.insertion);
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::set_insertion_method(settings.insertion);
    }
    let consent = !foreign && store.load_consent();
    let personal_rules = Arc::new(if foreign {
        store.withheld_personal_rules()
    } else {
        store.load_personal_rules()
    });
    let history = History::spawn(
        (!root.ephemeral).then(|| root.dir.join(storage::history::HISTORY_FILE)),
        &settings.history,
        platform.protector.clone(),
        platform.clipboard.clone(),
    );
    let (access, source, _env_error) = if foreign {
        // The saved access stays closed, but dictation still works.
        storage::access_without_profile()
    } else {
        storage::initial_access(&store)
    };

    let deps = ControllerDeps {
        microphone: platform.microphone.clone(),
        target: platform.target.clone(),
        inserter: platform.inserter.clone(),
        clipboard: platform.clipboard.clone(),
    };
    let init = ControllerInit {
        settings: settings.clone(),
        consent,
        access: access.clone(),
    };
    let controller_rules = personal_rules.clone();
    let controller_history = history.clone();
    let stats = storage::stats::Stats::load(&root);
    let controller = tauri::async_runtime::block_on(async move {
        Controller::spawn_with_profile(deps, init, controller_rules, controller_history, stats)
    });

    let mic_test = Arc::new(mic_test::MicTest::default());
    #[cfg(windows)]
    let keyboard_hook = {
        use crate::model::KeyEdge;
        use crate::platform::windows::keyboard::KeyboardHook;
        let make_callbacks = || {
            let ctl_key = controller.clone();
            let test_key = mic_test.clone();
            let on_shortcut = move |edge: KeyEdge| {
                if edge == KeyEdge::Pressed {
                    test_key.stop();
                }
                ctl_key.windows_hotkey(edge);
            };
            let ctl_cancel = controller.clone();
            let on_cancel = move || {
                ctl_cancel.cancel(None);
            };
            let ctl_abort = controller.clone();
            let on_abort = move || {
                ctl_abort.abort_chord();
            };
            (on_shortcut, on_cancel, on_abort)
        };
        let (on_shortcut, on_cancel, on_abort) = make_callbacks();
        let hook = match KeyboardHook::start(&settings.shortcut, on_shortcut, on_cancel, on_abort) {
            Ok(hook) => Some(Arc::new(hook)),
            Err(error) => {
                eprintln!("Sambler: dictation shortcut not registered ({error})");
                let (on_shortcut, on_cancel, on_abort) = make_callbacks();
                KeyboardHook::start_unbound(on_shortcut, on_cancel, on_abort)
                    .ok()
                    .map(Arc::new)
            }
        };
        if let Some(hook) = &hook {
            controller.set_keyboard_hook(hook.clone());
        }
        hook
    };
    #[cfg(target_os = "linux")]
    let linux_keyboard_hook = {
        use crate::model::KeyEdge;
        use crate::platform::linux::keyboard::LinuxKeyboardHook;
        let make_callbacks = || {
            let ctl_key = controller.clone();
            let test_key = mic_test.clone();
            let on_shortcut = move |edge: KeyEdge| {
                if edge == KeyEdge::Pressed {
                    test_key.stop();
                }
                ctl_key.hotkey(edge);
            };
            let ctl_cancel = controller.clone();
            let on_cancel = move || {
                ctl_cancel.cancel(None);
            };
            let ctl_abort = controller.clone();
            let on_abort = move || {
                ctl_abort.abort_chord();
            };
            (on_shortcut, on_cancel, on_abort)
        };
        let (on_shortcut, on_cancel, on_abort) = make_callbacks();
        let hook =
            match LinuxKeyboardHook::start(&settings.shortcut, on_shortcut, on_cancel, on_abort) {
                Ok(hook) => Some(Arc::new(hook)),
                Err(error) => {
                    eprintln!("Sambler: Linux dictation shortcut not registered ({error})");
                    let (on_shortcut, on_cancel, on_abort) = make_callbacks();
                    LinuxKeyboardHook::start_unbound(on_shortcut, on_cancel, on_abort)
                        .ok()
                        .map(Arc::new)
                }
            };
        if let Some(hook) = &hook {
            controller.set_linux_keyboard_hook(hook.clone());
        }
        hook
    };
    #[cfg(target_os = "macos")]
    let mac_keyboard_hook = {
        use crate::model::KeyEdge;
        use crate::platform::macos::keyboard::MacKeyboardHook;
        let make_callbacks = || {
            let ctl_key = controller.clone();
            let test_key = mic_test.clone();
            let on_shortcut = move |edge: KeyEdge| {
                if edge == KeyEdge::Pressed {
                    test_key.stop();
                }
                ctl_key.hotkey(edge);
            };
            let ctl_cancel = controller.clone();
            let on_cancel = move || {
                ctl_cancel.cancel(None);
            };
            let ctl_abort = controller.clone();
            let on_abort = move || {
                ctl_abort.abort_chord();
            };
            (on_shortcut, on_cancel, on_abort)
        };
        let (on_shortcut, on_cancel, on_abort) = make_callbacks();
        let hook =
            match MacKeyboardHook::start(&settings.shortcut, on_shortcut, on_cancel, on_abort) {
                Ok(hook) => Some(Arc::new(hook)),
                Err(error) => {
                    eprintln!("Sambler: macOS dictation shortcut not registered ({error})");
                    let (on_shortcut, on_cancel, on_abort) = make_callbacks();
                    MacKeyboardHook::start_unbound(on_shortcut, on_cancel, on_abort)
                        .ok()
                        .map(Arc::new)
                }
            };
        if let Some(hook) = &hook {
            controller.set_mac_keyboard_hook(hook.clone());
        }
        hook
    };
    let system_events = {
        let controller = controller.clone();
        let mic_test = mic_test.clone();
        #[cfg(windows)]
        let hook_for_events = keyboard_hook.clone();
        #[cfg(windows)]
        let wasapi_for_events = platform.wasapi.clone();
        #[cfg(target_os = "linux")]
        let linux_hook_for_events = linux_keyboard_hook.clone();
        #[cfg(target_os = "linux")]
        let linux_mic_for_events = platform.linux_mic.clone();
        #[cfg(target_os = "macos")]
        let mac_hook_for_events = mac_keyboard_hook.clone();
        #[cfg(target_os = "macos")]
        let mac_mic_for_events = platform.mac_mic.clone();
        platform.system_events.subscribe(Box::new(move |event| {
            match event {
                SystemEvent::SessionLocked | SystemEvent::Suspending => {
                    mic_test.stop();
                    #[cfg(windows)]
                    {
                        wasapi_for_events.disarm_standby();
                        if let Some(hook) = &hook_for_events {
                            hook.set_capture_paused(false);
                            hook.reset_keys();
                        }
                    }
                    #[cfg(target_os = "linux")]
                    {
                        linux_mic_for_events.disarm_standby();
                        if let Some(hook) = &linux_hook_for_events {
                            hook.set_capture_paused(false);
                            hook.reset_keys();
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        mac_mic_for_events.disarm_standby();
                        if let Some(hook) = &mac_hook_for_events {
                            hook.set_capture_paused(false);
                            hook.reset_keys();
                        }
                    }
                }
                SystemEvent::Resumed | SystemEvent::SessionUnlocked => {
                    #[cfg(windows)]
                    if let Some(hook) = &hook_for_events {
                        hook.reinstall_hook();
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(hook) = &mac_hook_for_events {
                        hook.ensure_started();
                    }
                }
            }
            controller.system(event);
        }))
    };

    // A finished (or partial) file transcription becomes a Carnet note whose
    // first line, and therefore title, is « Transcription · <file> ».
    let notes = Arc::new(storage::notes::Notes::new(
        &root,
        platform.protector.clone(),
    ));
    let transcriptions = {
        let notes = notes.clone();
        Arc::new(transcribe::Transcriptions::new(Arc::new(
            move |title: &str, text: &str| {
                notes
                    .save(crate::ipc::NoteInput {
                        id: None,
                        text: format!(
                            "{title}

{text}"
                        ),
                    })
                    .map(|meta| meta.id)
                    .map_err(|error| error.to_string())
            },
        )))
    };
    app.manage(AppState {
        controller: controller.clone(),
        store,
        settings: Mutex::new(settings.clone()),
        settings_notify: Arc::new(tokio::sync::Notify::new()),
        personal_rules: Mutex::new(personal_rules),
        history,
        notes,
        clipboard: platform.clipboard.clone(),
        consent: Mutex::new(consent),
        consent_write: Mutex::new(()),
        settings_write: Mutex::new(()),
        access_write: Mutex::new(()),
        rules_write: Mutex::new(()),
        exit_ready: AtomicBool::new(false),
        main_window_visible: Arc::new(AtomicBool::new(false)),
        access: Mutex::new(AccessState { access, source }),
        microphone: platform.microphone.clone(),
        #[cfg(windows)]
        wasapi: platform.wasapi.clone(),
        #[cfg(windows)]
        keyboard_hook,
        #[cfg(target_os = "linux")]
        linux_mic: platform.linux_mic.clone(),
        #[cfg(target_os = "linux")]
        linux_keyboard_hook,
        #[cfg(target_os = "macos")]
        mac_mic: platform.mac_mic.clone(),
        #[cfg(target_os = "macos")]
        mac_inserter: platform.mac_inserter.clone(),
        #[cfg(target_os = "macos")]
        mac_keyboard_hook,
        mic_test: mic_test.clone(),
        transcriptions: transcriptions.clone(),
        _system_events: Mutex::new(Some(system_events)),
    });

    #[cfg(target_os = "macos")]
    {
        install_mac_menu(app.handle(), settings.ui_language.resolve())?;
        // Once: the menu itself is replaced when the language changes.
        app.on_menu_event(|app, event| {
            if event.id().as_ref() == MAC_QUIT {
                app.exit(0);
            }
        });
    }

    // Main window, created from Rust with the profile's WebView2 folder.
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == MAIN_WINDOW)
        .cloned()
        .ok_or("missing main window config")?;
    let mut window_builder = WebviewWindowBuilder::from_config(app.handle(), &config)
        .map_err(|_| "cannot configure the Sambler window")?
        .general_autofill_enabled(false);
    #[cfg(not(target_os = "macos"))]
    {
        window_builder = window_builder.data_directory(root.webview_dir.clone());
    }
    #[cfg(target_os = "macos")]
    {
        window_builder = window_builder
            .decorations(true)
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            // Centers the buttons in the 44 px title bar drawn by the web UI.
            .traffic_light_position(tauri::LogicalPosition::new(16.0, 22.0));
    }
    if webview2::is_windows_10() {
        window_builder = window_builder.initialization_script(
            "if (document.documentElement) { document.documentElement.dataset.win10 = '1'; } \
             else { window.addEventListener('DOMContentLoaded', function () { document.documentElement.dataset.win10 = '1'; }, { once: true }); }",
        );
    }
    let window = window_builder
        .build()
        .map_err(|_| "cannot create the Sambler window")?;
    {
        let window_for_close = window.clone();
        window.on_window_event(move |event| {
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    // Closing the window keeps Sambler available in the tray.
                    api.prevent_close();
                    mic_test.stop();
                    #[cfg(windows)]
                    if let Some(state) = window_for_close.try_state::<AppState>()
                        && let Some(hook) = &state.keyboard_hook
                    {
                        hook.set_capture_paused(false);
                    }
                    #[cfg(target_os = "linux")]
                    if let Some(state) = window_for_close.try_state::<AppState>()
                        && let Some(hook) = &state.linux_keyboard_hook
                    {
                        hook.set_capture_paused(false);
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(state) = window_for_close.try_state::<AppState>()
                        && let Some(hook) = &state.mac_keyboard_hook
                    {
                        hook.set_capture_paused(false);
                    }
                    set_main_window_visible(window_for_close.app_handle(), false);
                    #[cfg(target_os = "macos")]
                    hide_mac_window(&window_for_close);
                    #[cfg(not(target_os = "macos"))]
                    let _ = window_for_close.hide();
                    #[cfg(windows)]
                    set_webview_memory_low(&window_for_close, true);
                }
                WindowEvent::Focused(false) => {
                    #[cfg(windows)]
                    if let Some(state) = window_for_close.try_state::<AppState>()
                        && let Some(hook) = &state.keyboard_hook
                    {
                        hook.set_capture_paused(false);
                    }
                    #[cfg(target_os = "linux")]
                    if let Some(state) = window_for_close.try_state::<AppState>()
                        && let Some(hook) = &state.linux_keyboard_hook
                    {
                        hook.set_capture_paused(false);
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(state) = window_for_close.try_state::<AppState>()
                        && let Some(hook) = &state.mac_keyboard_hook
                    {
                        hook.set_capture_paused(false);
                    }
                }
                WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                    use tauri::Emitter;
                    for path in paths {
                        if let Some(path) = transcriptions.allow(path) {
                            let _ = window_for_close.emit_to(
                                MAIN_WINDOW,
                                crate::ipc::EVENT_FILE_DROPPED,
                                path,
                            );
                        }
                    }
                }
                _ => (),
            }
        });
    }
    let autostart = std::env::args().any(|arg| arg == storage::AUTOSTART_ARG);
    if autostart && consent {
        // Launched with Windows after onboarding: stay discreetly in the tray.
        #[cfg(windows)]
        set_webview_memory_low(&window, true);
    } else {
        let _ = window.show();
        let _ = window.set_focus();
        set_main_window_visible(app.handle(), true);
    }

    let tray = tray::create(app.handle(), settings.ui_language.resolve())?;
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    if let Err(error) = hotkey::bind_dictation(
        app.handle(),
        &settings.shortcut,
        settings.ui_language.resolve(),
    ) {
        // Keep the app usable: the in-app button and tray still work.
        eprintln!("Sambler: dictation shortcut not registered ({error})");
    }
    relay::start(app.handle().clone(), controller, tray);
    Ok(())
}

pub fn show_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        #[cfg(windows)]
        set_webview_memory_low(&window, false);
        // Cmd+H hides the whole application, which showing a window does not undo.
        #[cfg(target_os = "macos")]
        let _ = app.show();
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        set_main_window_visible(app, true);
    }
}

/// Whether the window fills a full-screen Space, the animation to leave it
/// included: `is_fullscreen` already answers no when that one starts. Only call
/// it on the main thread.
#[cfg(target_os = "macos")]
fn fills_mac_space<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) -> bool {
    use objc2_app_kit::{NSWindow, NSWindowStyleMask};
    let Ok(raw) = window.ns_window() else {
        return false;
    };
    // SAFETY: the `NSWindow` of a live window, used on the main thread for the
    // time of this call.
    let ns_window = unsafe { raw.cast::<NSWindow>().as_ref() };
    ns_window.is_some_and(|ns_window| {
        ns_window
            .styleMask()
            .contains(NSWindowStyleMask::FullScreen)
    })
}

/// Hide the main window, on the main thread. One that fills a full-screen Space
/// must leave it first: ordered out directly, it leaves an empty black Space
/// behind.
#[cfg(target_os = "macos")]
fn hide_mac_window<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    use std::time::Duration;
    if !fills_mac_space(window) {
        let _ = window.hide();
        // Gives the focus back to the previous application. The floating bar is
        // not concerned (`setCanHide`).
        let _ = window.app_handle().hide();
        return;
    }
    let _ = window.set_fullscreen(false);
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        // The animation of macOS, longer on a busy Mac.
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let (answer, leaving) = tokio::sync::oneshot::channel();
            let asked = window.clone();
            let sent = window.run_on_main_thread(move || {
                let _ = answer.send(fills_mac_space(&asked));
            });
            if sent.is_err() || !leaving.await.unwrap_or(false) {
                break;
            }
        }
        let reopened = window
            .try_state::<AppState>()
            .is_some_and(|state| state.main_window_visible.load(Ordering::Acquire));
        if !reopened {
            let _ = window.hide();
        }
    });
}

fn set_main_window_visible<R: tauri::Runtime>(app: &tauri::AppHandle<R>, visible: bool) {
    if let Some(state) = app.try_state::<AppState>() {
        state.main_window_visible.store(visible, Ordering::Release);
    }
}

/// Hint WebView2 to reduce memory consumption while the main window is hidden
/// in the tray (`ICoreWebView2_19::SetMemoryUsageTargetLevel`). Fails silently
/// on older WebView2 runtimes.
#[cfg(windows)]
fn set_webview_memory_low<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>, low: bool) {
    let _ = window.with_webview(move |wv| {
        use std::ffi::c_void;
        use windows::core::{GUID, HRESULT, IUnknown, Interface};
        const IID_ICOREWEBVIEW2_19: GUID = GUID::from_u128(0x6921f954_79b0_437f_a997_c85811897c68);
        // Verified against WebView2 SDK ABI: IUnknown (3) + ICoreWebView2 (58) +
        // ICoreWebView2_2..18 (58) + MemoryUsageTargetLevel (1) -> slot 120.
        const VTBL_SET_MEMORY_USAGE_TARGET_LEVEL: usize = 120;
        let controller = wv.controller();
        let Ok(core_wv) = (unsafe { controller.CoreWebView2() }) else {
            return;
        };
        let mut raw_19: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { core_wv.query(&IID_ICOREWEBVIEW2_19, &mut raw_19) };
        if hr.is_ok() && !raw_19.is_null() {
            // SAFETY: `raw_19` is an AddRef'd COM pointer to ICoreWebView2_19;
            // wrapping in `IUnknown` guarantees Release() on drop.
            let unk = unsafe { IUnknown::from_raw(raw_19) };
            let vtbl_ptr = unsafe { *(unk.as_raw() as *const *const *const c_void) };
            let set_level: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT =
                unsafe { std::mem::transmute(*vtbl_ptr.add(VTBL_SET_MEMORY_USAGE_TARGET_LEVEL)) };
            let level = i32::from(low); // 0 = NORMAL, 1 = LOW
            let _ = unsafe { set_level(unk.as_raw(), level) };
        }
    });
}

/// Real platform implementations of the ports.
struct Platform {
    microphone: Arc<dyn Microphone>,
    #[cfg(windows)]
    wasapi: Arc<crate::platform::windows::WasapiMicrophone>,
    #[cfg(target_os = "linux")]
    linux_mic: Arc<crate::platform::linux::LinuxMicrophone>,
    #[cfg(target_os = "macos")]
    mac_mic: Arc<crate::platform::macos::MacMicrophone>,
    #[cfg(target_os = "macos")]
    mac_inserter: Arc<crate::platform::macos::MacInserter>,
    target: Arc<dyn crate::ports::TargetProbe>,
    inserter: Arc<dyn crate::ports::Inserter>,
    clipboard: Arc<dyn crate::ports::Clipboard>,
    protector: Arc<dyn crate::ports::Protector>,
    system_events: Arc<dyn SystemEvents>,
}

impl Platform {
    #[cfg(windows)]
    fn new() -> Self {
        use crate::platform::windows as w;
        let wasapi = Arc::new(w::WasapiMicrophone::new());
        Self {
            microphone: wasapi.clone(),
            wasapi,
            target: Arc::new(w::UiaTargetProbe::new()),
            inserter: Arc::new(w::SendInputInserter::new()),
            clipboard: Arc::new(w::WinClipboard::new()),
            protector: Arc::new(w::Dpapi::new()),
            system_events: Arc::new(w::WtsSystemEvents::new()),
        }
    }

    #[cfg(target_os = "linux")]
    fn new() -> Self {
        use crate::platform::linux as l;
        let linux_mic = Arc::new(l::LinuxMicrophone::new());
        let clipboard = Arc::new(l::LinuxClipboard::new());
        let target = Arc::new(l::LinuxTargetProbe::new());
        Self {
            microphone: linux_mic.clone(),
            linux_mic,
            inserter: Arc::new(l::LinuxInserter::new(clipboard.clone(), target.clone())),
            target,
            clipboard,
            protector: Arc::new(l::LinuxProtector::new()),
            system_events: Arc::new(l::LogindSystemEvents::new()),
        }
    }

    #[cfg(target_os = "macos")]
    fn new() -> Self {
        use crate::platform::macos as m;
        let mac_mic = Arc::new(m::MacMicrophone::new());
        let clipboard = Arc::new(m::MacClipboard::new());
        let target = Arc::new(m::MacTargetProbe::new());
        let mac_inserter = Arc::new(m::MacInserter::new(clipboard.clone(), target.clone()));
        Self {
            microphone: mac_mic.clone(),
            mac_mic,
            inserter: mac_inserter.clone(),
            mac_inserter,
            target,
            clipboard,
            protector: Arc::new(m::MacProtector::new()),
            system_events: Arc::new(m::MacSystemEvents::new()),
        }
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    fn new() -> Self {
        unimplemented!("Sambler targets Windows, Linux and macOS")
    }
}

/// Identifier of the "Quit" item of [`install_mac_menu`].
#[cfg(target_os = "macos")]
const MAC_QUIT: &str = "mac-quit";

/// Install the standard macOS menu bar so native Edit shortcuts
/// (`Cmd+C`/`V`/`X`/`A`/`Z`) and app/window actions work inside WKWebView inputs.
/// Replaces the previous one: call it again when the language changes.
#[cfg(target_os = "macos")]
fn install_mac_menu(handle: &tauri::AppHandle, locale: Locale) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem as Item, Submenu};
    let text = |fr, en| Some(t(locale, fr, en));
    // The predefined item ends the process at once, in the middle of a take or
    // of a write. This one goes through `ExitRequested`.
    let quit = MenuItem::with_id(
        handle,
        MAC_QUIT,
        t(locale, "Quitter Sambler", "Quit Sambler"),
        true,
        Some("CmdOrCtrl+Q"),
    )?;
    let app_menu = Submenu::with_items(
        handle,
        "Sambler",
        true,
        &[
            &Item::about(handle, text("À propos de Sambler", "About Sambler"), None)?,
            &Item::separator(handle)?,
            &Item::hide(handle, text("Masquer Sambler", "Hide Sambler"))?,
            &Item::hide_others(handle, text("Masquer les autres", "Hide Others"))?,
            &Item::show_all(handle, text("Tout afficher", "Show All"))?,
            &Item::separator(handle)?,
            &quit,
        ],
    )?;
    let edit_menu = Submenu::with_items(
        handle,
        t(locale, "Édition", "Edit"),
        true,
        &[
            &Item::undo(handle, text("Annuler", "Undo"))?,
            &Item::redo(handle, text("Rétablir", "Redo"))?,
            &Item::separator(handle)?,
            &Item::cut(handle, text("Couper", "Cut"))?,
            &Item::copy(handle, text("Copier", "Copy"))?,
            &Item::paste(handle, text("Coller", "Paste"))?,
            &Item::select_all(handle, text("Tout sélectionner", "Select All"))?,
        ],
    )?;
    let window_menu = Submenu::with_items(
        handle,
        t(locale, "Fenêtre", "Window"),
        true,
        &[
            &Item::minimize(handle, text("Placer dans le Dock", "Minimize"))?,
            &Item::close_window(handle, text("Fermer la fenêtre", "Close Window"))?,
        ],
    )?;
    let menu = Menu::with_items(handle, &[&app_menu, &edit_menu, &window_menu])?;
    handle.set_menu(menu)?;
    Ok(())
}

#[cfg(windows)]
fn message_box(
    text: &str,
    flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
) -> i32 {
    use windows::Win32::UI::WindowsAndMessaging::MessageBoxW;
    use windows::core::HSTRING;
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Sambler"), flags).0 }
}

fn ask_ephemeral_session(root: &DataRoot, locale: Locale) -> bool {
    let _ = (root, locale);
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO};
        let text = t(
            locale,
            "Le dossier de données de Sambler n'est pas accessible en écriture.\n\n\
             Oui : ouvrir pour cette session (réglages en mémoire, historique suspendu, \
             rien n'est enregistré).\nNon : quitter.",
            "Sambler's data folder is not writable.\n\n\
             Yes: open for this session (settings kept in memory, history paused, \
             nothing is saved).\nNo: quit.",
        );
        message_box(text, MB_YESNO | MB_ICONWARNING) == IDYES.0
    }
    #[cfg(not(windows))]
    false
}

fn show_fatal(text: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR;
        message_box(text, MB_ICONERROR);
    }
    #[cfg(target_os = "linux")]
    show_notice(text);
    #[cfg(target_os = "macos")]
    show_mac_notice(text);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    eprintln!("{text}");
}

/// The Keychain no longer holds the key of this profile. Offer to archive what it
/// protected and to start afresh. `false` when the profile stays as it is, for a
/// session that saves nothing.
#[cfg(target_os = "macos")]
fn reset_mac_profile(store: &Store, locale: Locale) -> bool {
    if !confirm_mac_reset(locale) {
        return false;
    }
    let archived = store.quarantine_unreadable_protected_files().is_ok();
    if !archived {
        show_mac_notice(t(
            locale,
            "Les anciens fichiers n’ont pas pu être archivés. Sambler s’ouvre pour cette \
             session sans rien enregistrer.",
            "The old files could not be archived. Sambler is opening for this session \
             without saving anything.",
        ));
    }
    archived
}

/// Ask, before any window exists, and wait for the answer. Closing the dialog,
/// or not answering, changes nothing.
#[cfg(target_os = "macos")]
fn confirm_mac_reset(locale: Locale) -> bool {
    use std::process::{Command, Stdio};
    // The texts come through `argv`, never interpolated into AppleScript.
    const SCRIPT: &str = "on run argv
set reply to display dialog (item 1 of argv) with title \"Sambler\" buttons {item 2 of argv, item 3 of argv} default button 2 with icon caution giving up after 600
if button returned of reply is (item 2 of argv) then return \"reset\"
return \"keep\"
end run";
    let text = t(
        locale,
        "La clé de Sambler est absente du trousseau macOS, ou ne correspond plus à ce profil : \
         l’accès enregistré, les règles, les notes et l’historique de ce Mac ne peuvent plus être \
         lus.\n\nRéinitialiser archive ces anciens fichiers (« .unreadable-… », dans le dossier de \
         données) et repart d’un profil vierge. La session en lecture seule n’y touche pas et \
         n’enregistre rien.",
        "The Sambler key is missing from the macOS Keychain, or no longer matches this profile: \
         the saved access, rules, notes and history of this Mac can no longer be read.\n\n\
         Resetting archives these old files (“.unreadable-…”, in the data folder) and starts with \
         an empty profile. A read-only session leaves them alone and saves nothing.",
    );
    let output = Command::new("/usr/bin/osascript")
        .args(["-e", SCRIPT, "--", text])
        .arg(t(
            locale,
            "Réinitialiser et démarrer",
            "Reset and start fresh",
        ))
        .arg(t(locale, "Session lecture seule", "Read-only session"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    output.is_ok_and(|output| output.status.success() && output.stdout.trim_ascii() == b"reset")
}

/// Log to stderr and show a non-blocking macOS alert. Passes the message via
/// `argv` (never interpolating into AppleScript) and reaps the child process.
#[cfg(target_os = "macos")]
fn show_mac_notice(text: &str) {
    use std::process::{Command, Stdio};
    eprintln!("Sambler: {text}");
    let child = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv\ndisplay alert \"Sambler\" message (item 1 of argv) as warning\nend run",
            "--",
            text,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        let _ = std::thread::Builder::new()
            .name("sambler-notice".into())
            .spawn(move || child.wait());
    }
}

/// Say it on stderr, and in a dialog of the desktop when it has one. Never
/// waits for the answer.
#[cfg(target_os = "linux")]
fn show_notice(text: &str) {
    use std::process::{Command, Stdio};
    eprintln!("Sambler: {text}");
    let graphical = ["DISPLAY", "WAYLAND_DISPLAY"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if !graphical {
        return;
    }
    let zenity: &[&str] = &[
        "--warning",
        "--title=Sambler",
        "--width=420",
        "--text",
        text,
    ];
    let kdialog: &[&str] = &["--title", "Sambler", "--sorry", text];
    for (program, args) in [("zenity", zenity), ("kdialog", kdialog)] {
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            // Collect it once closed, so that no zombie stays behind.
            let _ = std::thread::Builder::new()
                .name("sambler-notice".into())
                .spawn(move || child.wait());
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::prefers_xwayland;
    use std::ffi::OsStr;

    #[test]
    fn xwayland_is_preferred_only_when_available_and_not_overridden() {
        let some = |value: &'static str| Some(OsStr::new(value));
        assert!(prefers_xwayland(some("wayland-0"), some(":0"), None));
        // Nothing to fall back on, an X11 session, or the user's own choice.
        assert!(!prefers_xwayland(some("wayland-0"), None, None));
        assert!(!prefers_xwayland(some("wayland-0"), some(""), None));
        assert!(!prefers_xwayland(None, some(":0"), None));
        assert!(!prefers_xwayland(
            some("wayland-0"),
            some(":0"),
            some("wayland")
        ));
    }

    /// `build.rs` declares the commands, which makes Tauri refuse any that a
    /// window was not granted: all of them to the main window, none to the bar.
    #[test]
    fn every_command_is_granted_to_the_main_window_only() {
        let handler = include_str!("mod.rs")
            .split_once("generate_handler![")
            .and_then(|(_, rest)| rest.split_once(']'))
            .unwrap()
            .0;
        let mut commands: Vec<String> = handler
            .split(',')
            .filter_map(|line| line.trim().strip_prefix("commands::"))
            .map(|name| format!("allow-{}", name.replace('_', "-")))
            .collect();
        commands.sort();
        let mut declared: Vec<String> = include_str!("../../build.rs")
            .split_once("const COMMANDS: &[&str] = &[")
            .and_then(|(_, rest)| rest.split_once("];"))
            .unwrap()
            .0
            .split(',')
            .filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix('"'))
            .map(|name| format!("allow-{}", name.replace('_', "-")))
            .collect();
        declared.sort();
        assert_eq!(declared, commands);
        let granted = |capability: &str| -> Vec<String> {
            let capability: serde_json::Value = serde_json::from_str(capability).unwrap();
            let mut names: Vec<String> = capability["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap().to_owned())
                .filter(|name| !name.contains(':'))
                .collect();
            names.sort();
            names
        };
        assert!(commands.len() > 40);
        assert_eq!(
            granted(include_str!("../../capabilities/main.json")),
            commands
        );
        assert!(granted(include_str!("../../capabilities/overlay.json")).is_empty());
    }
}
