//! Ordinary (non-sensitive) preferences, with the dossier's default values
//! (docs/windows/03-produit-et-priorites.md, "Réglages et valeurs de départ").
//!
//! Stored as versioned JSON by `crate::storage`, written atomically. Consent,
//! Rambler access values, lexicon and expressions are NOT here: they are
//! protected separately with DPAPI.
//!
//! A change applies to the next take; withdrawing consent applies immediately.
//! Mirrored in `app/src/ipc/contract.ts` (`Settings`).

use crate::model::{Gesture, Language, MicChoice, RenderProfile, UiLanguage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SETTINGS_VERSION: u32 = 1;
#[cfg(target_os = "macos")]
pub const DEFAULT_SHORTCUT: &str = "Ctrl+Cmd";
#[cfg(target_os = "linux")]
pub const DEFAULT_SHORTCUT: &str = "Ctrl+Super";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub const DEFAULT_SHORTCUT: &str = "Ctrl+Win";
/// Allowed draft retention values, in minutes.
pub const DRAFT_MINUTES_CHOICES: [u8; 3] = [1, 5, 10];
/// Allowed history retention values, in days.
pub const HISTORY_DAYS_CHOICES: [u16; 3] = [1, 7, 30];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub version: u32,
    #[serde(default)]
    pub ui_language: UiLanguage,
    pub language: Language,
    pub microphone: MicChoice,
    pub gesture: Gesture,
    /// Tauri accelerator syntax, e.g. "Ctrl+Shift+F2".
    pub shortcut: String,
    /// While a take is active, Escape cancels it (global, only during the take).
    pub cancel_with_escape: bool,
    pub profile: RenderProfile,
    pub text: TextOptions,
    /// "Toujours garder le texte dans Sambler": never insert, always draft.
    pub always_keep_in_sambler: bool,
    pub indicator: IndicatorOptions,
    /// Draft kept in RAM for this many minutes (1, 5 or 10).
    pub draft_minutes: u8,
    pub history: HistoryOptions,
    /// Installed edition only; ignored by the portable edition.
    pub launch_at_startup: bool,
    /// How text reaches fields without an atomic editor API (browsers,
    /// Electron apps, Outlook…). Native Edit/RichEdit and Word keep their
    /// atomic paths whatever this says.
    pub insertion: InsertionMethod,
    /// Which field receives the text at the end of a take.
    pub insertion_target: InsertionTarget,
    /// Theme of the main window and the floating bar. Theme ids are defined by
    /// the web UI; the native side only stores and forwards them.
    pub appearance: AppearanceSettings,
    /// Per-application overrides of the rendering profile and light rules.
    /// At most 50, unique by `app.id` (the last one wins when normalizing).
    pub app_styles: Vec<AppStyle>,
    /// Microphone standby policy between takes.
    #[serde(default)]
    pub mic_warm_mode: MicWarmMode,
    /// Windows WASAPI audio processing mode for microphone capture.
    #[serde(default)]
    pub mic_audio_mode: MicAudioMode,
    /// Optional formatting/style instructions sent to Rambler at session start
    /// (`ProtocolConfig::preferences`). Empty by default.
    #[serde(default)]
    pub rambler_instructions: String,
}

pub const MAX_APP_STYLES: usize = 50;
pub const MAX_APP_IDENTITY_CHARS: usize = 128;
pub const MAX_RAMBLER_INSTRUCTIONS_CHARS: usize = 500;

/// Privacy-safe opt-in standby mode for faster microphone attachment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MicWarmMode {
    /// Open on demand only; zero capture while idle.
    OnDemand,
    /// Keep the WASAPI stream quietly warm for 20 s after a normal dictation end.
    #[default]
    WarmAfterUse,
    /// Keep a 300 ms zeroized RAM circular ring buffer while armed (non-Bluetooth only).
    PreRoll,
}

#[cfg(windows)]
impl From<MicWarmMode> for crate::platform::windows::microphone::MicWarmMode {
    fn from(mode: MicWarmMode) -> Self {
        match mode {
            MicWarmMode::OnDemand => Self::OnDemand,
            MicWarmMode::WarmAfterUse => Self::WarmAfterUse,
            MicWarmMode::PreRoll => Self::PreRoll,
        }
    }
}

/// Windows WASAPI audio processing mode for microphone capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MicAudioMode {
    /// Windows speech capture (`AudioCategory_Speech`): enables hardware
    /// beamforming, AGC and noise suppression on laptop microphone arrays.
    #[default]
    Speech,
    /// Raw unprocessed signal (`AUDCLNT_STREAMOPTIONS_RAW`): bypasses Windows
    /// APOs for studio USB/XLR microphones with dedicated hardware gain.
    Raw,
}

#[cfg(windows)]
impl From<MicAudioMode> for crate::platform::windows::microphone::MicAudioMode {
    fn from(mode: MicAudioMode) -> Self {
        match mode {
            MicAudioMode::Speech => Self::Speech,
            MicAudioMode::Raw => Self::Raw,
        }
    }
}

/// A target application as recorded locally (never sent to Rambler).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppIdentity {
    /// Lowercased executable name without extension, e.g. "winword".
    pub id: String,
    /// Display name, e.g. "Word".
    pub name: String,
}

/// Fields left `None` keep the global value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStyle {
    pub app: AppIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<RenderProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextOptionsPatch>,
    /// Optional per-application Rambler instructions. `None` inherits the global
    /// setting; `Some("")` disables global instructions for this app; `Some(s)`
    /// sends `s` instead of the global setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rambler_instructions: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TextOptionsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light_punctuation: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typographic_spaces: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sentence_case: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_commands: Option<bool>,
}

pub const DEFAULT_THEME: &str = "doux-rond";
/// Same limits as `themes/palette/palette.ts`.
pub const MAX_THEME_PALETTES: usize = 16;
pub const MAX_SAVED_PALETTES: usize = 24;
pub const MAX_PALETTE_NAME_CHARS: usize = 40;
const MAX_PALETTE_ID_CHARS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppearanceSettings {
    /// `^[a-z0-9-]{1,32}$`; anything else is replaced by [`DEFAULT_THEME`].
    pub theme: String,
    pub color_scheme: ColorSchemeChoice,
    /// Colours chosen for a theme, by theme id; a theme without an entry keeps
    /// its own. The web UI derives the rest of the theme from them.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub palettes: BTreeMap<String, ThemePalette>,
    /// Palettes the person named, at most [`MAX_SAVED_PALETTES`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saved_palettes: Vec<SavedPalette>,
}

/// Three `#rrggbb` colours. An invalid palette is dropped when normalizing, so
/// a hand-edited file never rejects the other settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ThemePalette {
    pub base: String,
    pub accent: String,
    pub second: String,
    /// Keep the theme's decor of light, if it has one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub glow: bool,
}

impl ThemePalette {
    fn is_valid(&self) -> bool {
        [&self.base, &self.accent, &self.second].iter().all(|c| {
            c.len() == 7 && c.starts_with('#') && c.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedPalette {
    pub id: String,
    pub theme: String,
    pub name: String,
    #[serde(flatten)]
    pub colors: ThemePalette,
}

impl AppearanceSettings {
    fn normalize(&mut self) {
        if !is_theme_id(&self.theme) {
            self.theme = DEFAULT_THEME.into();
        }
        let mut kept = 0;
        self.palettes.retain(|theme, palette| {
            let keep = kept < MAX_THEME_PALETTES && is_theme_id(theme) && palette.is_valid();
            kept += usize::from(keep);
            keep
        });
        for saved in &mut self.saved_palettes {
            saved.name = cap_chars(saved.name.trim(), MAX_PALETTE_NAME_CHARS);
        }
        self.saved_palettes.retain(|saved| {
            is_theme_id(&saved.theme)
                && saved.colors.is_valid()
                && !saved.name.is_empty()
                && (1..=MAX_PALETTE_ID_CHARS).contains(&saved.id.len())
        });
        self.saved_palettes.truncate(MAX_SAVED_PALETTES);
    }
}

fn is_theme_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.into(),
            color_scheme: ColorSchemeChoice::System,
            palettes: BTreeMap::new(),
            saved_palettes: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorSchemeChoice {
    /// Follow the operating system's light/dark preference.
    #[default]
    System,
    Light,
    Dark,
}

/// Where the text goes when the take ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InsertionTarget {
    /// The field where the take started, provided it has the focus again at
    /// the end (leaving it and coming back during the take is fine).
    /// Otherwise the text stays in Sambler.
    #[default]
    OriginalField,
    /// Whatever eligible field has the focus when the take ends (Wispr-like).
    /// A password field or an unrecognized field keeps the text in Sambler.
    CursorAtEnd,
}

/// Insertion for fields without an atomic editor API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InsertionMethod {
    /// One paste: the clipboard is saved, the text pasted with Ctrl+V, then the
    /// previous clipboard restored (excluded from Win+V history and cloud sync).
    /// Instant, multi-line capable.
    #[default]
    Paste,
    /// Paced Unicode typing, never touches the clipboard; single-line only.
    Typing,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            ui_language: UiLanguage::System,
            language: Language::French,
            microphone: MicChoice::SystemDefault,
            gesture: Gesture::Hold,
            shortcut: DEFAULT_SHORTCUT.into(),
            cancel_with_escape: true,
            profile: RenderProfile::Natural,
            text: TextOptions::default(),
            always_keep_in_sambler: false,
            indicator: IndicatorOptions::default(),
            draft_minutes: 10,
            history: HistoryOptions::default(),
            launch_at_startup: false,
            insertion: InsertionMethod::Paste,
            insertion_target: InsertionTarget::OriginalField,
            appearance: AppearanceSettings::default(),
            app_styles: Vec::new(),
            mic_warm_mode: MicWarmMode::WarmAfterUse,
            mic_audio_mode: MicAudioMode::Speech,
            rambler_instructions: String::new(),
        }
    }
}

/// Light rules of the Natural profile. All on in Natural, all ignored in Faithful.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TextOptions {
    pub light_punctuation: bool,
    pub typographic_spaces: bool,
    pub sentence_case: bool,
    /// Spoken layout commands (« à la ligne », « ouvrez les guillemets »…),
    /// Naturel only. Field-level default `false`: settings files written before
    /// 0.11 keep today's behaviour; new settings get `true` from `Default`.
    #[serde(default)]
    pub voice_commands: bool,
}

impl Default for TextOptions {
    fn default() -> Self {
        Self {
            light_punctuation: true,
            typographic_spaces: true,
            sentence_case: true,
            voice_commands: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IndicatorPosition {
    #[default]
    BottomCenter,
    TopCenter,
    NearCursor,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IndicatorOptions {
    pub sound: bool,
    pub position: IndicatorPosition,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HistoryOptions {
    /// Off at installation, including in the portable edition.
    pub enabled: bool,
    /// Applied when enabled: 1, 7 or 30 days.
    pub retention_days: u16,
}

impl Default for HistoryOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            retention_days: 7,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("invalid draft retention")]
    DraftMinutes,
    #[error("invalid history retention")]
    HistoryDays,
    #[error("invalid shortcut")]
    Shortcut,
}

impl Settings {
    /// Defaults for a fresh installation under `locale`: English UI locales
    /// start with English dictation; French UI locales start with French.
    pub fn default_for_locale(locale: crate::i18n::Locale) -> Self {
        Self {
            language: match locale {
                crate::i18n::Locale::Fr => Language::French,
                crate::i18n::Locale::En => Language::English,
            },
            ..Self::default()
        }
    }

    /// Repair values that must never reject a whole settings file: an invalid
    /// theme id falls back to the default theme, out-of-range retention values
    /// fall back to defaults, and app identities are trimmed and length-capped.
    pub fn normalize(&mut self) {
        self.appearance.normalize();
        if !DRAFT_MINUTES_CHOICES.contains(&self.draft_minutes) {
            self.draft_minutes = 10;
        }
        if !HISTORY_DAYS_CHOICES.contains(&self.history.retention_days) {
            self.history.retention_days = 7;
        }
        self.rambler_instructions = cap_chars(
            self.rambler_instructions.trim(),
            MAX_RAMBLER_INSTRUCTIONS_CHARS,
        );
        // Unique by app id (last wins), length-capped, at most MAX_APP_STYLES, order kept.
        let mut seen = std::collections::HashSet::new();
        let mut unique: Vec<AppStyle> = self
            .app_styles
            .drain(..)
            .rev()
            .filter_map(|mut style| {
                style.app.id = cap_chars(style.app.id.trim(), MAX_APP_IDENTITY_CHARS);
                style.app.name = cap_chars(style.app.name.trim(), MAX_APP_IDENTITY_CHARS);
                style.rambler_instructions = style
                    .rambler_instructions
                    .map(|text| cap_chars(text.trim(), MAX_RAMBLER_INSTRUCTIONS_CHARS));
                (!style.app.id.is_empty() && seen.insert(style.app.id.clone())).then_some(style)
            })
            .collect();
        unique.reverse();
        unique.truncate(MAX_APP_STYLES);
        self.app_styles = unique;
    }

    /// Reject values outside the documented choices. The shortcut is only
    /// checked for emptiness here; the shell validates registration.
    pub fn validate(&self) -> Result<(), SettingsError> {
        if !DRAFT_MINUTES_CHOICES.contains(&self.draft_minutes) {
            return Err(SettingsError::DraftMinutes);
        }
        if !HISTORY_DAYS_CHOICES.contains(&self.history.retention_days) {
            return Err(SettingsError::HistoryDays);
        }
        if self.shortcut.trim().is_empty() {
            return Err(SettingsError::Shortcut);
        }
        Ok(())
    }
}

fn cap_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_owned(),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_dossier() {
        let s = Settings::default();
        assert_eq!(s.ui_language, UiLanguage::System);
        assert_eq!(s.language, Language::French);
        assert_eq!(
            Settings::default_for_locale(crate::i18n::Locale::Fr).language,
            Language::French
        );
        assert_eq!(
            Settings::default_for_locale(crate::i18n::Locale::En).language,
            Language::English
        );
        assert_eq!(
            Settings::default_for_locale(crate::i18n::Locale::En).ui_language,
            UiLanguage::System
        );
        assert_eq!(s.gesture, Gesture::Hold);
        assert_eq!(s.shortcut, DEFAULT_SHORTCUT);
        assert_eq!(s.profile, RenderProfile::Natural);
        assert_eq!(s.draft_minutes, 10);
        assert!(!s.history.enabled);
        assert_eq!(s.history.retention_days, 7);
        assert!(!s.indicator.sound);
        assert!(!s.launch_at_startup);
        assert_eq!(s.mic_warm_mode, MicWarmMode::WarmAfterUse);
        assert_eq!(s.mic_audio_mode, MicAudioMode::Speech);
        assert!(s.rambler_instructions.is_empty());
        assert!(s.validate().is_ok());
    }

    #[test]
    fn invalid_theme_falls_back_to_the_default() {
        let mut s: Settings =
            serde_json::from_str(r#"{"appearance":{"theme":"Bad Theme!","colorScheme":"dark"}}"#)
                .unwrap();
        s.normalize();
        assert_eq!(s.appearance.theme, DEFAULT_THEME);
        assert_eq!(s.appearance.color_scheme, ColorSchemeChoice::Dark);
        let mut ok: Settings =
            serde_json::from_str(r#"{"appearance":{"theme":"papier-chaud"}}"#).unwrap();
        ok.normalize();
        assert_eq!(ok.appearance.theme, "papier-chaud");
        assert_eq!(Settings::default().appearance.theme, "doux-rond");
    }

    #[test]
    fn palettes_round_trip_and_default_to_none() {
        // Written before palettes: nothing to migrate, nothing new on disk.
        let old = r#"{"theme":"doux-rond","colorScheme":"dark"}"#;
        let a: AppearanceSettings = serde_json::from_str(old).unwrap();
        assert!(a.palettes.is_empty() && a.saved_palettes.is_empty());
        assert_eq!(serde_json::to_string(&a).unwrap(), old);

        let json = concat!(
            r##"{"theme":"verre-aurore","colorScheme":"system","palettes":{"verre-aurore":"##,
            r##"{"base":"#0a0a0c","accent":"#ff9a6a","second":"#6edbbf","glow":true}},"##,
            r##""savedPalettes":[{"id":"a1","theme":"doux-rond","name":"Forêt","##,
            r##""base":"#0d1613","accent":"#f5ae84","second":"#86dbb7"}]}"##
        );
        let mut a: AppearanceSettings = serde_json::from_str(json).unwrap();
        a.normalize();
        assert_eq!(serde_json::to_string(&a).unwrap(), json);
    }

    #[test]
    fn invalid_palettes_are_dropped_without_losing_the_rest() {
        let colors = r##""base":"#0a0a0c","accent":"#FF9A6A","second":"#6edbbf""##;
        let json = format!(
            r##"{{"theme":"obsidienne","palettes":{{
                "obsidienne":{{{colors}}},
                "Bad Theme":{{{colors}}},
                "doux-rond":{{"base":"red;}}","accent":"#ff9a6a","second":"#6edbbf"}},
                "verre-aurore":{{"base":"#0a0a0c"}}
            }},"savedPalettes":[
                {{"id":"1","theme":"doux-rond","name":"  Nuit  ",{colors}}},
                {{"id":"2","theme":"doux-rond","name":"   ",{colors}}},
                {{"id":"","theme":"doux-rond","name":"Sans id",{colors}}},
                {{"id":"3","theme":"doux-rond","name":"Noire","base":"#0"}}
            ]}}"##
        );
        let mut a: AppearanceSettings = serde_json::from_str(&json).unwrap();
        a.normalize();
        assert_eq!(a.theme, "obsidienne");
        assert_eq!(a.palettes.keys().collect::<Vec<_>>(), ["obsidienne"]);
        assert_eq!(a.saved_palettes.len(), 1);
        assert_eq!(a.saved_palettes[0].name, "Nuit");

        a.saved_palettes = vec![a.saved_palettes[0].clone(); MAX_SAVED_PALETTES + 5];
        a.saved_palettes[0].name = "é".repeat(60);
        a.normalize();
        assert_eq!(a.saved_palettes.len(), MAX_SAVED_PALETTES);
        assert_eq!(
            a.saved_palettes[0].name.chars().count(),
            MAX_PALETTE_NAME_CHARS
        );
    }

    #[test]
    fn missing_fields_take_defaults() {
        let s: Settings = serde_json::from_str(r#"{"version":1,"gesture":"toggle"}"#).unwrap();
        assert_eq!(s.gesture, Gesture::Toggle);
        assert_eq!(s.shortcut, DEFAULT_SHORTCUT);
        assert_eq!(s.language, Language::French);
        assert_eq!(s.mic_warm_mode, MicWarmMode::WarmAfterUse);
        assert_eq!(s.mic_audio_mode, MicAudioMode::Speech);
        assert!(s.rambler_instructions.is_empty());
    }

    #[test]
    fn mic_warm_mode_audio_mode_and_smart_gesture_json_roundtrip() {
        for (mode, expected) in [
            (MicWarmMode::OnDemand, "on-demand"),
            (MicWarmMode::WarmAfterUse, "warm-after-use"),
            (MicWarmMode::PreRoll, "pre-roll"),
        ] {
            for (audio_mode, expected_audio) in
                [(MicAudioMode::Speech, "speech"), (MicAudioMode::Raw, "raw")]
            {
                let s = Settings {
                    gesture: Gesture::Smart,
                    mic_warm_mode: mode,
                    mic_audio_mode: audio_mode,
                    rambler_instructions: "Style concis.".into(),
                    ..Settings::default()
                };
                let val = serde_json::to_value(&s).unwrap();
                assert_eq!(val["gesture"], "smart");
                assert_eq!(val["micWarmMode"], expected);
                assert_eq!(val["micAudioMode"], expected_audio);
                assert_eq!(val["ramblerInstructions"], "Style concis.");
                let parsed: Settings = serde_json::from_value(val).unwrap();
                assert_eq!(parsed.gesture, Gesture::Smart);
                assert_eq!(parsed.mic_warm_mode, mode);
                assert_eq!(parsed.mic_audio_mode, audio_mode);
                assert_eq!(parsed.rambler_instructions, "Style concis.");
            }
        }
    }

    #[test]
    fn normalize_caps_app_identities_instructions_and_repairs_out_of_range_retentions() {
        let mut s = Settings {
            draft_minutes: 99,
            history: HistoryOptions {
                enabled: false,
                retention_days: 999,
            },
            rambler_instructions: format!("  {}  ", "x".repeat(700)),
            app_styles: vec![
                AppStyle {
                    app: AppIdentity {
                        id: format!("  {}  ", "a".repeat(200)),
                        name: "é".repeat(200),
                    },
                    profile: Some(RenderProfile::Faithful),
                    text: None,
                    rambler_instructions: Some(format!("  {}  ", "z".repeat(700))),
                },
                AppStyle {
                    app: AppIdentity {
                        id: "code".into(),
                        name: "Visual Studio Code".into(),
                    },
                    profile: None,
                    text: None,
                    rambler_instructions: Some("   ".into()),
                },
            ],
            ..Settings::default()
        };
        // validate() remains strict for save_settings.
        assert_eq!(s.validate(), Err(SettingsError::DraftMinutes));
        s.normalize();
        assert_eq!(s.draft_minutes, 10);
        assert_eq!(s.history.retention_days, 7);
        assert_eq!(
            s.rambler_instructions.chars().count(),
            MAX_RAMBLER_INSTRUCTIONS_CHARS
        );
        assert_eq!(s.app_styles.len(), 2);
        assert_eq!(
            s.app_styles[0].app.id.chars().count(),
            MAX_APP_IDENTITY_CHARS
        );
        assert_eq!(
            s.app_styles[0].app.name.chars().count(),
            MAX_APP_IDENTITY_CHARS
        );
        assert_eq!(
            s.app_styles[0]
                .rambler_instructions
                .as_deref()
                .unwrap()
                .chars()
                .count(),
            MAX_RAMBLER_INSTRUCTIONS_CHARS
        );
        // Explicit empty string override (`Some("")`) is preserved after trim.
        assert_eq!(s.app_styles[1].rambler_instructions.as_deref(), Some(""));
        assert!(s.validate().is_ok());
    }
}
