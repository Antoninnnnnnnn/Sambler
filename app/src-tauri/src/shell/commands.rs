//! Tauri commands of the main window. See `crate::ipc` for the contract.

use super::{AppState, hotkey};
use crate::controller::CopyError;
use crate::i18n::{Locale, t};
use crate::ipc::{
    AccessInput, AccessSource, AccessStatus, CommandError, DraftView, EVENT_MIC_TEST_LEVEL,
    HistoryPage, HistoryQuery, HistoryStatus, PersonalRules, PersonalRulesInput, SaveRulesResult,
    UiState, UsageStats,
};
use crate::model::{Language, TakeId};
use crate::ports::{ClipboardError, MicError, MicInfo};
use crate::rambler::{AccessError, RamblerAccess};
use crate::settings::{Settings, SettingsError};
use crate::storage::{self, history::HistoryError};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};
use zeroize::Zeroizing;

type CmdResult<T> = Result<T, CommandError>;

fn current_locale(state: &AppState) -> Locale {
    state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ui_language
        .resolve()
}

fn app_locale(app: &AppHandle) -> Locale {
    tauri::Manager::try_state::<AppState>(app)
        .map(|s| current_locale(&s))
        .unwrap_or_else(crate::i18n::system_locale)
}

fn internal_error(locale: Locale) -> CommandError {
    CommandError::new("internal", t(locale, "Erreur interne.", "Internal error."))
}

async fn blocking<T: Send + 'static>(
    locale: Locale,
    work: impl FnOnce() -> T + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| internal_error(locale))
}

fn current_state(state: &AppState) -> UiState {
    state.controller.state().borrow().clone()
}

fn settings_error_message(error: SettingsError, locale: Locale) -> String {
    let detail = match error {
        SettingsError::DraftMinutes => t(
            locale,
            "durée du brouillon invalide",
            "invalid draft retention",
        ),
        SettingsError::HistoryDays => t(
            locale,
            "durée de l’historique invalide",
            "invalid history retention",
        ),
        SettingsError::Shortcut => t(locale, "raccourci invalide", "invalid shortcut"),
    };
    match locale {
        Locale::Fr => format!("Réglage invalide : {detail}."),
        Locale::En => format!("Invalid setting: {detail}."),
    }
}

#[tauri::command]
pub fn get_state(state: State<'_, AppState>) -> UiState {
    current_state(&state)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, settings: Settings) -> CmdResult<Settings> {
    let locale = settings.ui_language.resolve();
    settings
        .validate()
        .map_err(|e| CommandError::new("invalid-settings", settings_error_message(e, locale)))?;
    blocking(locale, move || save_settings_inner(&app, settings)).await?
}

fn save_settings_inner(app: &AppHandle, mut settings: Settings) -> CmdResult<Settings> {
    settings.normalize();
    let locale = settings.ui_language.resolve();
    let state = tauri::Manager::state::<AppState>(app);
    let _write = state
        .settings_write
        .lock()
        .map_err(|_| internal_error(locale))?;
    let previous = state
        .settings
        .lock()
        .map_err(|_| internal_error(locale))?
        .clone();
    if !previous.shortcut.eq_ignore_ascii_case(&settings.shortcut) {
        hotkey::rebind_dictation(app, &previous.shortcut, &settings.shortcut, locale).map_err(
            |reason| {
                let message = match locale {
                    Locale::Fr => format!(
                        "Le raccourci n’a pas pu être enregistré ({reason}). L’ancien est conservé."
                    ),
                    Locale::En => format!(
                        "The shortcut could not be registered ({reason}). The previous one is kept."
                    ),
                };
                CommandError::new("shortcut", message)
            },
        )?;
    }
    let mut settings = settings;
    settings.version = crate::settings::SETTINGS_VERSION;
    settings.launch_at_startup = previous.launch_at_startup; // Only the dedicated command can change HKCU Run.
    let mut history_result = Ok(());
    if state.store.root().ephemeral {
        settings.history.enabled = false;
    } else if settings.history != previous.history {
        // Withdraw permission before storage work. Enabling requires a successfully
        // saved, account-bound opt-in before the native writer can admit a take.
        if !settings.history.enabled {
            history_result = state
                .history
                .configure(&settings.history)
                .map_err(|e| history_error(e, locale));
        }
        match state.store.save_history_options(&settings.history) {
            Ok(()) if settings.history.enabled => {
                history_result = state
                    .history
                    .configure(&settings.history)
                    .map_err(|e| history_error(e, locale));
                if history_result.is_err() {
                    settings.history = previous.history.clone();
                    let _ = state.store.save_history_options(&settings.history);
                    // Kept at least as long: nothing to erase, nothing to fail.
                    let _ = state.history.configure(&settings.history);
                }
            }
            Ok(()) => (),
            Err(_) => {
                // Turned off, it is off for this session. Turned on, or kept
                // longer, it is refused: the interface must not show it.
                let refused = settings.history.enabled;
                if refused {
                    settings.history = previous.history.clone();
                }
                history_result = Err(CommandError::new(
                    if refused {
                        "history-refused"
                    } else {
                        "save-failed"
                    },
                    t(
                        locale,
                        "Le choix d’historique n’a pas pu être enregistré de façon protégée.",
                        "The history setting could not be saved securely.",
                    ),
                ));
            }
        }
    }
    let persisted = state.store.save_settings(&settings);
    *state.settings.lock().map_err(|_| internal_error(locale))? = settings.clone();
    #[cfg(windows)]
    {
        crate::platform::windows::set_insertion_method(settings.insertion);
        state.wasapi.set_audio_mode(settings.mic_audio_mode.into());
    }
    #[cfg(target_os = "linux")]
    {
        crate::platform::linux::set_insertion_method(settings.insertion);
    }
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::set_insertion_method(settings.insertion);
    }
    #[cfg(target_os = "macos")]
    if previous.ui_language.resolve() != locale {
        // Menus belong to the main thread, which is not waited for here.
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let _ = super::install_mac_menu(&handle, locale);
        });
    }
    state.controller.apply_settings(settings.clone());
    state.settings_notify.notify_one();
    history_result?;
    match persisted {
        Ok(()) | Err(storage::StoreError::Ephemeral) => Ok(settings),
        Err(_) => Err(CommandError::new(
            "save-failed",
            t(
                locale,
                "Les réglages s’appliquent mais n’ont pas pu être enregistrés sur le disque.",
                "Settings are active for this session but could not be saved to disk.",
            ),
        )),
    }
}

fn mic_error(error: MicError, locale: Locale) -> CommandError {
    let message = match &error {
        MicError::NoInput => t(
            locale,
            "Aucun micro n’est disponible.",
            "No microphone is available.",
        )
        .to_string(),
        MicError::NotFound => t(
            locale,
            "Le micro choisi est introuvable.",
            "The selected microphone could not be found.",
        )
        .to_string(),
        MicError::AccessDenied => {
            #[cfg(target_os = "linux")]
            let msg = t(
                locale,
                "Le système refuse l’accès au micro. Vérifiez les permissions audio de votre bureau.",
                "The system denied microphone access. Check your desktop audio permissions.",
            );
            #[cfg(target_os = "macos")]
            let msg = t(
                locale,
                "macOS refuse l’accès au micro. Vérifiez « Réglages Système → Confidentialité et sécurité → Micro ».",
                "macOS denied microphone access. Check \"System Settings → Privacy & Security → Microphone\".",
            );
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let msg = t(
                locale,
                "Windows refuse l’accès au micro. Vérifiez « Confidentialité et sécurité → Microphone ».",
                "Windows denied microphone access. Check \"Privacy & security → Microphone\".",
            );
            msg.to_string()
        }
        MicError::UnsupportedFormat { format } => match locale {
            Locale::Fr => {
                format!("Format du micro non pris en charge ({format}). Choisissez un autre micro.")
            }
            Locale::En => {
                format!("Unsupported microphone format ({format}). Choose another microphone.")
            }
        },
        MicError::OpenTimeout => t(
            locale,
            "Le micro n’a pas démarré à temps.",
            "The microphone did not start in time.",
        )
        .to_string(),
        MicError::Disconnected => t(
            locale,
            "Le micro a été débranché.",
            "The microphone was disconnected.",
        )
        .to_string(),
        MicError::Other => t(locale, "Erreur du micro.", "Microphone error.").to_string(),
    };
    let code = serde_json::to_value(&error)
        .ok()
        .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
        .unwrap_or_else(|| "other".into());
    CommandError::new(&format!("mic-{code}"), message)
}

#[tauri::command]
pub async fn list_microphones(state: State<'_, AppState>) -> CmdResult<Vec<MicInfo>> {
    let locale = current_locale(&state);
    let microphone = state.microphone.clone();
    tauri::async_runtime::spawn_blocking(move || microphone.inputs())
        .await
        .map_err(|_| internal_error(locale))?
        .map_err(|e| mic_error(e, locale))
}

#[tauri::command]
pub async fn start_mic_test(app: AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    let locale = current_locale(&state);
    let choice = state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .microphone
        .clone();
    let microphone = state.microphone.clone();
    let test = state.mic_test.clone();
    let Some(stopped) = test.request() else {
        return Ok(());
    };
    let (opened, reply) = tokio::sync::oneshot::channel();
    // The worker, not the invoke future, owns teardown even if the view closes.
    tauri::async_runtime::spawn(async move {
        test.run(microphone, choice, stopped, opened, |level| {
            let _ = app.emit(EVENT_MIC_TEST_LEVEL, level);
        })
        .await;
    });
    reply
        .await
        .map_err(|_| internal_error(locale))?
        .map_err(|e| mic_error(e, locale))
}

#[tauri::command]
pub fn stop_mic_test(state: State<'_, AppState>) {
    state.mic_test.stop();
}

#[tauri::command]
pub fn set_shortcut_capture(state: State<'_, AppState>, active: bool) {
    #[cfg(windows)]
    if let Some(hook) = &state.keyboard_hook {
        hook.set_capture_paused(active);
    }
    #[cfg(target_os = "linux")]
    if let Some(hook) = &state.linux_keyboard_hook {
        hook.set_capture_paused(active);
    }
    #[cfg(target_os = "macos")]
    if let Some(hook) = &state.mac_keyboard_hook {
        hook.set_capture_paused(active);
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let _ = (state, active);
}

#[tauri::command]
pub async fn set_consent(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> CmdResult<UiState> {
    let locale = current_locale(&state);
    {
        let mut current = state.consent.lock().unwrap_or_else(|e| e.into_inner());
        *current = enabled;
        if !enabled {
            state.transcriptions.cancel_active();
        }
        state.controller.set_consent(enabled);
    }
    let saved = blocking(locale, move || {
        let state = tauri::Manager::state::<AppState>(&app);
        let _write = state
            .consent_write
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = *state.consent.lock().unwrap_or_else(|e| e.into_inner());
        state.store.save_consent(current)
    })
    .await?;
    match saved {
        Ok(()) | Err(storage::StoreError::Ephemeral) => Ok(current_state(&state)),
        Err(_) => Err(CommandError::new(
            "save-failed",
            t(
                locale,
                "Le choix s’applique pour cette session mais n’a pas pu être enregistré.",
                "This choice applies for this session but could not be saved.",
            ),
        )),
    }
}

fn access_status(state: &AppState) -> AccessStatus {
    let access = state.access.lock().unwrap_or_else(|e| e.into_inner());
    storage::access_status(access.access.as_ref(), access.source, &state.store)
}

#[tauri::command]
pub fn get_access(state: State<'_, AppState>) -> AccessStatus {
    access_status(&state)
}

#[tauri::command]
pub async fn set_access(app: AppHandle, access: AccessInput) -> CmdResult<AccessStatus> {
    let locale = app_locale(&app);
    let access = AccessOnDrop(access);
    blocking(locale, move || set_access_inner(&app, &access.0, locale)).await?
}

fn set_access_inner(
    app: &AppHandle,
    access: &AccessInput,
    locale: Locale,
) -> CmdResult<AccessStatus> {
    let state = tauri::Manager::state::<AppState>(app);
    let _write = state
        .access_write
        .lock()
        .map_err(|_| internal_error(locale))?;
    let parsed = RamblerAccess::new(
        &access.authority,
        Zeroizing::new(access.api_key.clone()),
        Zeroizing::new(access.android_package.clone()),
        Zeroizing::new(access.android_cert.clone()),
    )
    .map_err(|error| match error {
        AccessError::InvalidAuthority => CommandError::new(
            "invalid-authority",
            t(
                locale,
                "Adresse du service invalide (attendu : hôte:port).",
                "Invalid service address (expected: host:port).",
            ),
        ),
        AccessError::InvalidCredentials => CommandError::new(
            "invalid-access",
            t(
                locale,
                "Les trois valeurs d’accès sont requises et doivent être valides.",
                "All three access values are required and must be valid.",
            ),
        ),
    })?;
    let source = if access.remember && state.store.can_remember_access() {
        state.store.save_access(access).map_err(|_| {
            CommandError::new(
                "save-failed",
                t(
                    locale,
                    "L’accès n’a pas pu être enregistré de façon protégée.",
                    "Access credentials could not be saved securely.",
                ),
            )
        })?;
        AccessSource::Saved
    } else {
        AccessSource::Session
    };
    {
        let mut current = state.access.lock().unwrap_or_else(|e| e.into_inner());
        state.transcriptions.cancel_active();
        current.access = Some(parsed.clone());
        current.source = source;
    }
    state.controller.set_access(Some(parsed));
    Ok(access_status(&state))
}

struct AccessOnDrop(AccessInput);
impl Drop for AccessOnDrop {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.0.api_key.zeroize();
        self.0.android_package.zeroize();
        self.0.android_cert.zeroize();
    }
}

#[tauri::command]
pub async fn clear_access(app: AppHandle) -> CmdResult<AccessStatus> {
    let locale = app_locale(&app);
    blocking(locale, move || {
        let state = tauri::Manager::state::<AppState>(&app);
        let _write = state.access_write.lock().map_err(|_| internal_error(locale))?;
        // Removing a replacement access goes back to the one built into Sambler.
        let (fallback, fallback_source, _) = storage::builtin_access();
        {
            let mut current = state.access.lock().unwrap_or_else(|e| e.into_inner());
            state.transcriptions.cancel_active();
            current.access = fallback.clone();
            current.source = fallback_source;
        }
        state.controller.set_access(fallback);
        state.store.forget_access().map_err(|_| CommandError::new(
            "save-failed",
            t(
                locale,
                "L’accès a été retiré pour cette session, mais la copie protégée n’a pas pu être supprimée.",
                "Access was removed for this session, but the protected copy could not be deleted.",
            ),
        ))?;
        Ok(access_status(&state))
    }).await?
}

#[tauri::command]
pub fn retry_connection(state: State<'_, AppState>) -> UiState {
    state.controller.retry_connection();
    current_state(&state)
}

#[tauri::command]
pub async fn dictate_in_sambler(state: State<'_, AppState>) -> CmdResult<UiState> {
    state.mic_test.stop();
    // The note that asked for it must see the take, not the moment before.
    Ok(state.controller.start_in_sambler().await)
}

#[tauri::command]
pub fn finish_take(state: State<'_, AppState>, take: u64) -> UiState {
    state.controller.finish(TakeId(take));
    current_state(&state)
}

#[tauri::command]
pub fn cancel_take(state: State<'_, AppState>, take: u64) -> UiState {
    state.controller.cancel(Some(TakeId(take)));
    current_state(&state)
}

#[tauri::command]
pub async fn get_draft(state: State<'_, AppState>) -> CmdResult<Option<DraftView>> {
    Ok(state.controller.draft().await)
}

#[tauri::command]
pub async fn get_recent_drafts(state: State<'_, AppState>) -> CmdResult<Vec<DraftView>> {
    Ok(state.controller.recent_drafts().await)
}

#[tauri::command]
pub async fn get_stats(state: State<'_, AppState>) -> CmdResult<UsageStats> {
    let locale = current_locale(&state);
    state
        .controller
        .stats()
        .await
        .ok_or_else(|| internal_error(locale))
}

#[tauri::command]
pub async fn get_activity(state: State<'_, AppState>) -> CmdResult<crate::ipc::ActivityStats> {
    let locale = current_locale(&state);
    state
        .controller
        .activity()
        .await
        .ok_or_else(|| internal_error(locale))
}

#[tauri::command]
pub async fn get_known_apps(
    state: State<'_, AppState>,
) -> CmdResult<Vec<crate::settings::AppIdentity>> {
    let locale = current_locale(&state);
    state
        .controller
        .known_apps()
        .await
        .ok_or_else(|| internal_error(locale))
}

#[tauri::command]
pub async fn copy_draft(state: State<'_, AppState>, take: Option<u64>) -> CmdResult<()> {
    let locale = current_locale(&state);
    state
        .controller
        .copy_draft(take.map(TakeId))
        .await
        .map_err(|error| match error {
            CopyError::NoDraft => CommandError::new(
                "no-draft",
                t(locale, "Aucun texte à copier.", "No text to copy."),
            ),
            CopyError::Clipboard(ClipboardError::Busy) => CommandError::new(
                "clipboard-busy",
                t(
                    locale,
                    "Le presse-papiers est occupé par une autre application. Réessayez.",
                    "The clipboard is busy in another application. Try again.",
                ),
            ),
            CopyError::Clipboard(ClipboardError::ExclusionFailed) => CommandError::new(
                "clipboard-exclusion-failed",
                t(
                    locale,
                    "Copie annulée : impossible d’exclure le texte de l’historique du presse-papiers.",
                    "Copy cancelled: could not exclude the text from clipboard history.",
                ),
            ),
            CopyError::Clipboard(ClipboardError::Other) => CommandError::new(
                "clipboard-other",
                t(
                    locale,
                    "La copie a échoué. Le texte reste dans Sambler.",
                    "Copy failed. The text remains in Sambler.",
                ),
            ),
        })
}

#[tauri::command]
pub async fn clear_draft(state: State<'_, AppState>, take: Option<u64>) -> CmdResult<UiState> {
    Ok(state.controller.clear_draft(take.map(TakeId)).await)
}

/// Settings preview of the text rules on a sample sentence (no microphone, no network).
#[tauri::command]
pub async fn preview_render(
    state: State<'_, AppState>,
    sample: String,
    settings: Settings,
) -> CmdResult<String> {
    let locale = settings.ui_language.resolve();
    if sample.chars().count() > 500 {
        return Err(CommandError::new(
            "too-long",
            t(
                locale,
                "Phrase d’exemple trop longue.",
                "Sample sentence is too long.",
            ),
        ));
    }
    let personal = state
        .personal_rules
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    blocking(locale, move || {
        let mut rules = crate::text::TextRules::from_settings(&settings);
        rules.lexicon.clone_from(&personal.lexicon);
        rules.expressions.clone_from(&personal.expressions);
        crate::text::preview(&sample, &rules)
    })
    .await
}

#[tauri::command]
pub async fn open_mic_privacy_settings(app: AppHandle) -> CmdResult<()> {
    let locale = app_locale(&app);
    blocking(locale, crate::platform::open_mic_privacy_settings).await
}

#[tauri::command]
pub fn open_accessibility_settings() {
    crate::platform::open_accessibility_settings();
}

#[tauri::command]
pub fn get_platform_info(state: State<'_, AppState>) -> crate::ipc::PlatformInfo {
    let info = crate::platform::platform_info();
    #[cfg(target_os = "macos")]
    if info.accessibility_granted == Some(true)
        && let Some(hook) = &state.mac_keyboard_hook
    {
        hook.ensure_started();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = state;
    info
}

/// Longest command line that a setup hint may put on the clipboard.
const MAX_SETUP_COMMAND_CHARS: usize = 128;

/// One short line: pasted in a terminal, a line break would run it at once and
/// other control characters could hide what it does.
fn valid_setup_command(command: &str) -> bool {
    !command.trim().is_empty()
        && command.chars().count() <= MAX_SETUP_COMMAND_CHARS
        && !command.chars().any(char::is_control)
}

/// Copy the command shown in a setup hint, through the private clipboard path.
#[tauri::command]
pub async fn copy_setup_command(
    app: AppHandle,
    state: State<'_, AppState>,
    command: String,
) -> CmdResult<()> {
    let locale = app_locale(&app);
    if !valid_setup_command(&command) {
        return Err(CommandError::new(
            "invalid-command",
            t(
                locale,
                "Cette commande ne peut pas être copiée.",
                "This command cannot be copied.",
            ),
        ));
    }
    let clipboard = state.clipboard.clone();
    blocking(locale, move || {
        clipboard
            .copy_private(&command)
            .map_err(|error| copy_failed(error, locale))
    })
    .await?
}

fn copy_failed(error: ClipboardError, locale: Locale) -> CommandError {
    match error {
        ClipboardError::Busy => CommandError::new(
            "clipboard-busy",
            t(
                locale,
                "Le presse-papiers est occupé par une autre application. Réessayez.",
                "The clipboard is busy in another application. Try again.",
            ),
        ),
        ClipboardError::ExclusionFailed => CommandError::new(
            "clipboard-exclusion-failed",
            t(
                locale,
                "Copie annulée : impossible d’exclure le texte de l’historique du presse-papiers.",
                "Copy cancelled: could not exclude the text from clipboard history.",
            ),
        ),
        ClipboardError::Other => CommandError::new(
            "clipboard-other",
            t(
                locale,
                "La copie a échoué. Réessayez.",
                "Copy failed. Try again.",
            ),
        ),
    }
}

#[tauri::command]
pub fn get_personal_rules(state: State<'_, AppState>) -> PersonalRules {
    get_rules(&state)
}

fn get_rules(state: &AppState) -> PersonalRules {
    let rules = state
        .personal_rules
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    (*rules).clone()
}

#[tauri::command]
pub async fn save_personal_rules(
    app: AppHandle,
    rules: PersonalRulesInput,
) -> CmdResult<SaveRulesResult> {
    let locale = app_locale(&app);
    blocking(locale, move || {
        save_personal_rules_inner(&app, rules, locale)
    })
    .await?
}

fn save_personal_rules_inner(
    app: &AppHandle,
    rules: PersonalRulesInput,
    locale: Locale,
) -> CmdResult<SaveRulesResult> {
    let state = tauri::Manager::state::<AppState>(app);
    let _write = state
        .rules_write
        .lock()
        .map_err(|_| internal_error(locale))?;
    let conflicts = state.store.save_personal_rules(&rules).map_err(|_| {
        CommandError::new(
            "save-failed",
            t(
                locale,
                "Les règles personnelles n’ont pas pu être enregistrées de façon protégée.",
                "Personal rules could not be saved securely.",
            ),
        )
    })?;
    if !conflicts.is_empty() {
        return Ok(SaveRulesResult {
            saved: false,
            rules: get_rules(&state),
            conflicts,
        });
    }
    let updated = Arc::new(PersonalRules {
        lexicon: rules.lexicon,
        expressions: rules.expressions,
        unreadable: false,
    });
    *state
        .personal_rules
        .lock()
        .map_err(|_| internal_error(locale))? = updated.clone();
    state.controller.apply_personal_rules(updated.clone());
    Ok(SaveRulesResult {
        saved: true,
        rules: (*updated).clone(),
        conflicts,
    })
}

#[tauri::command]
pub fn get_voice_commands(
    state: State<'_, AppState>,
    language: Option<Language>,
) -> Vec<crate::ipc::VoiceCommandInfo> {
    let settings = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    let lang = language.unwrap_or(settings.language);
    let locale = settings.ui_language.resolve();
    crate::text::voice_commands(lang, locale)
}

fn notes_error(error: storage::notes::NotesError, locale: Locale) -> CommandError {
    use storage::notes::NotesError;
    let (code, message) = match error {
        NotesError::Unreadable => (
            "notes-unreadable",
            #[cfg(target_os = "linux")]
            t(
                locale,
                "Le Carnet est illisible avec le trousseau système actuel. Le fichier existant n’a pas été modifié.",
                "The Notebook cannot be read with the current system keyring. The existing file was not modified.",
            ),
            #[cfg(target_os = "macos")]
            t(
                locale,
                "Le Carnet est illisible avec le trousseau macOS actuel. Le fichier existant n’a pas été modifié.",
                "The Notebook cannot be read with the current macOS Keychain. The existing file was not modified.",
            ),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            t(
                locale,
                "Le Carnet est illisible sous ce compte Windows. Le fichier existant n’a pas été modifié.",
                "The Notebook cannot be read under this Windows account. The existing file was not modified.",
            ),
        ),
        NotesError::SaveFailed => (
            "notes-save-failed",
            t(
                locale,
                "Le Carnet n’a pas pu être enregistré de façon protégée.",
                "The Notebook could not be saved securely.",
            ),
        ),
        NotesError::NotFound => (
            "note-not-found",
            t(
                locale,
                "Cette note est introuvable.",
                "This note could not be found.",
            ),
        ),
        NotesError::TooLong => (
            "note-too-long",
            t(
                locale,
                "Une note ne peut pas dépasser 200 000 caractères.",
                "A note cannot exceed 200,000 characters.",
            ),
        ),
        NotesError::Full => (
            "notes-full",
            t(
                locale,
                "Le Carnet est limité à 1 000 notes.",
                "The Notebook is limited to 1,000 notes.",
            ),
        ),
        NotesError::Unavailable => (
            "notes-unavailable",
            t(
                locale,
                "Le Carnet est indisponible pour cette session.",
                "The Notebook is unavailable for this session.",
            ),
        ),
    };
    CommandError::new(code, message)
}

#[tauri::command]
pub async fn list_notes(state: State<'_, AppState>) -> CmdResult<Vec<crate::ipc::NoteMeta>> {
    let locale = current_locale(&state);
    let notes = state.notes.clone();
    blocking(locale, move || {
        notes.list().map_err(|e| notes_error(e, locale))
    })
    .await?
}

#[tauri::command]
pub async fn get_note(state: State<'_, AppState>, id: String) -> CmdResult<crate::ipc::Note> {
    let locale = current_locale(&state);
    let notes = state.notes.clone();
    blocking(locale, move || {
        notes.get(&id).map_err(|e| notes_error(e, locale))
    })
    .await?
}

/// Copy a Carnet note with the same private clipboard path as « Copier » in
/// Récents: excluded from Win+V history and cloud sync. The text never
/// crosses the WebView.
#[tauri::command]
pub async fn copy_note(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let locale = current_locale(&state);
    let notes = state.notes.clone();
    let clipboard = state.clipboard.clone();
    blocking(locale, move || {
        let note = notes.get(&id).map_err(|e| notes_error(e, locale))?;
        clipboard
            .copy_private(&note.text)
            .map_err(|error| copy_failed(error, locale))
    })
    .await?
}

#[tauri::command]
pub async fn save_note(
    state: State<'_, AppState>,
    note: crate::ipc::NoteInput,
) -> CmdResult<crate::ipc::NoteMeta> {
    let locale = current_locale(&state);
    let notes = state.notes.clone();
    blocking(locale, move || {
        notes.save(note).map_err(|e| notes_error(e, locale))
    })
    .await?
}

#[tauri::command]
pub async fn delete_note(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let locale = current_locale(&state);
    let notes = state.notes.clone();
    blocking(locale, move || {
        notes.delete(&id).map_err(|e| notes_error(e, locale))
    })
    .await?
}

fn history_error(error: HistoryError, locale: Locale) -> CommandError {
    match error {
        HistoryError::Unavailable => CommandError::new(
            "history-unavailable",
            t(
                locale,
                "L’historique est indisponible pour cette session.",
                "History is unavailable for this session.",
            ),
        ),
        HistoryError::Database | HistoryError::Protection => CommandError::new(
            "history-storage",
            t(
                locale,
                "L’opération sur l’historique n’a pas abouti. Vérifiez le dossier de données.",
                "The history operation failed. Check the data folder.",
            ),
        ),
        HistoryError::NoText => CommandError::new(
            "no-text",
            t(
                locale,
                "Cette dictée a expiré ou son texte est illisible.",
                "This dictation has expired or its text cannot be read.",
            ),
        ),
        HistoryError::Clipboard(ClipboardError::Busy) => CommandError::new(
            "clipboard-busy",
            t(
                locale,
                "Le presse-papiers est occupé. Réessayez.",
                "The clipboard is busy. Try again.",
            ),
        ),
        HistoryError::Clipboard(ClipboardError::ExclusionFailed) => CommandError::new(
            "clipboard-exclusion-failed",
            t(
                locale,
                "Copie annulée : impossible d’exclure le texte de l’historique du presse-papiers.",
                "Copy cancelled: could not exclude the text from clipboard history.",
            ),
        ),
        HistoryError::Clipboard(ClipboardError::Other) => CommandError::new(
            "clipboard-other",
            t(
                locale,
                "La copie a échoué. La dictée reste dans l’historique.",
                "Copy failed. The dictation remains in history.",
            ),
        ),
    }
}

async fn history_io<T: Send + 'static>(
    locale: Locale,
    work: impl FnOnce() -> Result<T, HistoryError> + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| history_error(HistoryError::Unavailable, locale))?
        .map_err(|e| history_error(e, locale))
}

#[tauri::command]
pub async fn get_history(
    state: State<'_, AppState>,
    query: HistoryQuery,
) -> CmdResult<HistoryPage> {
    let locale = current_locale(&state);
    let history = state.history.clone();
    history_io(locale, move || history.page(query)).await
}

#[tauri::command]
pub async fn copy_history_entry(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let locale = current_locale(&state);
    let history = state.history.clone();
    history_io(locale, move || history.copy(id)).await
}

#[tauri::command]
pub async fn delete_history_entry(
    state: State<'_, AppState>,
    id: String,
) -> CmdResult<HistoryStatus> {
    let locale = current_locale(&state);
    let history = state.history.clone();
    history_io(locale, move || history.delete(id)).await
}

#[tauri::command]
pub async fn clear_history(app: AppHandle, disable: bool) -> CmdResult<HistoryStatus> {
    let locale = app_locale(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let state = tauri::Manager::state::<AppState>(&app);
        let _write = state
            .settings_write
            .lock()
            .map_err(|_| internal_error(locale))?;
        let mut settings = state
            .settings
            .lock()
            .map_err(|_| internal_error(locale))?
            .clone();
        if disable {
            settings.history.enabled = false;
        }
        state.history.invalidate_for_clear(&settings.history);
        let saved = if disable {
            *state.settings.lock().map_err(|_| internal_error(locale))? = settings.clone();
            state.controller.apply_settings(settings.clone());
            state.store.save_history_options(&settings.history)
        } else {
            Ok(())
        };
        let cleared = state.history.clear();
        match saved {
            Ok(()) | Err(storage::StoreError::Ephemeral) => {
                cleared.map_err(|e| history_error(e, locale))
            }
            Err(_) => Err(CommandError::new(
                "save-failed",
                t(
                    locale,
                    "L’activation de l’historique n’a pas pu être modifiée sur le disque.",
                    "The history setting could not be updated on disk.",
                ),
            )),
        }
    })
    .await
    .map_err(|_| history_error(HistoryError::Unavailable, locale))?
}

#[tauri::command]
pub async fn get_history_status(state: State<'_, AppState>) -> CmdResult<HistoryStatus> {
    let locale = current_locale(&state);
    let history = state.history.clone();
    history_io(locale, move || Ok(history.status())).await
}

#[tauri::command]
pub async fn skip_history_next_take(
    state: State<'_, AppState>,
    skip: bool,
) -> CmdResult<HistoryStatus> {
    let locale = current_locale(&state);
    let history = state.history.clone();
    history_io(locale, move || Ok(history.skip_next(skip))).await
}

#[tauri::command]
pub async fn set_launch_at_startup(app: AppHandle, enabled: bool) -> CmdResult<()> {
    let locale = app_locale(&app);
    blocking(locale, move || {
        set_launch_at_startup_inner(&app, enabled, locale)
    })
    .await?
}

fn set_launch_at_startup_inner(app: &AppHandle, enabled: bool, locale: Locale) -> CmdResult<()> {
    let state = tauri::Manager::state::<AppState>(app);
    let _write = state
        .settings_write
        .lock()
        .map_err(|_| internal_error(locale))?;
    let mut settings = state
        .settings
        .lock()
        .map_err(|_| internal_error(locale))?
        .clone();
    storage::set_startup(state.store.root(), enabled).map_err(|error| match error {
        storage::StartupError::Portable => CommandError::new(
            "portable",
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            t(
                locale,
                "Le démarrage automatique est réservé à l’édition installée.",
                "Launching at login is only available in the installed edition.",
            ),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            t(
                locale,
                "Le démarrage avec Windows est réservé à l’édition installée.",
                "Launching at Windows startup is only available in the installed edition.",
            ),
        ),
        storage::StartupError::Ephemeral => CommandError::new(
            "ephemeral",
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            t(
                locale,
                "Le démarrage automatique ne peut pas être modifié pendant une session éphémère.",
                "Automatic startup cannot be changed during an ephemeral session.",
            ),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            t(
                locale,
                "Le démarrage avec Windows ne peut pas être modifié pendant une session éphémère.",
                "Windows startup cannot be changed during an ephemeral session.",
            ),
        ),
        storage::StartupError::Registry => CommandError::new(
            "startup",
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            t(
                locale,
                "Impossible de modifier le démarrage automatique de Sambler dans votre session.",
                "Could not update Sambler's automatic startup entry for your session.",
            ),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            t(
                locale,
                "Windows n’a pas pu modifier le démarrage automatique de Sambler.",
                "Windows could not update Sambler's automatic startup setting.",
            ),
        ),
    })?;
    settings.launch_at_startup = enabled;
    *state.settings.lock().map_err(|_| internal_error(locale))? = settings.clone();
    state.controller.apply_settings(settings.clone());
    state.store.save_settings(&settings).map_err(|_| {
        CommandError::new(
            "save-failed",
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            t(
                locale,
                "Le démarrage automatique a été modifié, mais les réglages n’ont pas pu être enregistrés.",
                "Automatic startup was updated, but settings could not be saved.",
            ),
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            t(
                locale,
                "Le démarrage Windows a été modifié, mais les réglages n’ont pas pu être enregistrés.",
                "Windows startup was updated, but settings could not be saved.",
            ),
        )
    })
}

#[tauri::command]
pub async fn pick_audio_file(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<Option<String>> {
    let locale = current_locale(&state);
    #[cfg(windows)]
    let path = {
        use tauri::Manager;
        let owner = app
            .get_webview_window(super::MAIN_WINDOW)
            .ok_or_else(|| internal_error(locale))?
            .hwnd()
            .map_err(|_| internal_error(locale))?
            .0 as isize;
        blocking(locale, move || super::transcribe::pick(owner, locale)).await??
    };
    #[cfg(target_os = "linux")]
    let path = {
        let _ = app;
        blocking(locale, move || super::transcribe::pick(locale)).await??
    };
    #[cfg(target_os = "macos")]
    let path = {
        use tauri::Manager;
        let main_window = app
            .get_webview_window(super::MAIN_WINDOW)
            .ok_or_else(|| internal_error(locale))?;
        super::transcribe::pick_macos(main_window, locale).await?
    };
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let path: Option<std::path::PathBuf> = {
        let _ = app;
        None
    };
    path.map(|path| {
        state.transcriptions.allow(&path).ok_or_else(|| {
            if super::transcribe::supported(&path) {
                CommandError::new(
                    "audio-picker",
                    t(
                        locale,
                        "Le chemin du fichier audio est illisible.",
                        "The audio file path cannot be read.",
                    ),
                )
            } else {
                unsupported_audio(locale)
            }
        })
    })
    .transpose()
}

fn unsupported_audio(locale: Locale) -> CommandError {
    CommandError::new(
        "unsupported-audio",
        t(
            locale,
            "Format non pris en charge : convertissez en WAV ou Ogg Opus.",
            "Unsupported format: convert to WAV or Ogg Opus.",
        ),
    )
}

#[tauri::command]
pub async fn transcribe_file(
    app: AppHandle,
    path: String,
) -> CmdResult<crate::ipc::FileTranscription> {
    let locale = app_locale(&app);
    blocking(locale, move || transcribe_file_inner(&app, path, locale)).await?
}

fn transcribe_file_inner(
    app: &AppHandle,
    path: String,
    locale: Locale,
) -> CmdResult<crate::ipc::FileTranscription> {
    if !super::transcribe::supported(std::path::Path::new(&path)) {
        return Err(unsupported_audio(locale));
    }
    let state = tauri::Manager::state::<AppState>(app);
    // Keep both locks until registration so revocation/credential changes
    // either precede admission or cancel that exact job afterwards.
    let consent = state.consent.lock().map_err(|_| internal_error(locale))?;
    if !*consent {
        return Err(CommandError::new(
            "consent-required",
            t(
                locale,
                "Autorisez l’envoi audio à Google dans Sambler avant de transcrire un fichier.",
                "Allow sending audio to Google in Sambler before transcribing a file.",
            ),
        ));
    }
    let access = state.access.lock().map_err(|_| internal_error(locale))?;
    let credentials = access.access.clone().ok_or_else(|| {
        CommandError::new(
            "access-required",
            t(
                locale,
                "Configurez l’accès à Rambler avant de transcrire un fichier.",
                "Configure Rambler access before transcribing a file.",
            ),
        )
    })?;
    let settings = state
        .settings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut rules = crate::text::TextRules::from_settings(&settings);
    {
        let personal = state
            .personal_rules
            .lock()
            .map_err(|_| internal_error(locale))?;
        rules.lexicon.clone_from(&personal.lexicon);
        rules.expressions.clone_from(&personal.expressions);
    }
    let app_for_emit = app.clone();
    state.transcriptions.start(
        path,
        credentials,
        rules,
        settings.rambler_instructions,
        locale,
        Arc::new(move |update| {
            let _ =
                app_for_emit.emit_to(super::MAIN_WINDOW, crate::ipc::EVENT_TRANSCRIPTION, update);
        }),
    )
}

#[tauri::command]
pub async fn cancel_transcription(
    state: State<'_, AppState>,
    id: String,
) -> CmdResult<crate::ipc::FileTranscription> {
    let locale = current_locale(&state);
    state.transcriptions.cancel(&id, locale).await
}

#[tauri::command]
pub fn list_transcriptions(state: State<'_, AppState>) -> Vec<crate::ipc::FileTranscription> {
    state.transcriptions.list()
}

#[allow(dead_code)]
fn _assert_send_sync() {
    fn check<T: Send + Sync>() {}
    check::<Arc<AppState>>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_command_is_one_short_visible_line() {
        assert!(valid_setup_command("sudo usermod -aG input $USER"));
        assert!(valid_setup_command(&"é".repeat(MAX_SETUP_COMMAND_CHARS)));
        for refused in [
            "",
            "   ",
            "sudo true\n",
            "true\rrm",
            "echo \u{1b}[8m",
            &"a".repeat(MAX_SETUP_COMMAND_CHARS + 1),
        ] {
            assert!(!valid_setup_command(refused), "{refused:?}");
        }
    }

    #[test]
    fn an_unsupported_file_names_the_formats_that_work() {
        for locale in [Locale::Fr, Locale::En] {
            assert!(
                unsupported_audio(locale)
                    .message
                    .ends_with("WAV ou Ogg Opus.")
                    || unsupported_audio(locale)
                        .message
                        .ends_with("WAV or Ogg Opus.")
            );
        }
    }
}
