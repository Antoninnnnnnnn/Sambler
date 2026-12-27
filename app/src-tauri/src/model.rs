//! Domain vocabulary shared by every module. No platform code, no I/O.
//!
//! Values that reach the WebView derive `Serialize`; their JSON shape is
//! mirrored by hand in `app/src/ipc/contract.ts`. Keep both in sync.

use serde::{Deserialize, Serialize};

/// Identity of one dictation attempt ("prise"). Monotonic for the process
/// lifetime and never reused: an event carrying an older id is stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TakeId(pub u64);

/// Interface language preference. `System` follows the OS UI language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiLanguage {
    #[default]
    System,
    Fr,
    En,
}

impl UiLanguage {
    pub fn resolve(self) -> crate::i18n::Locale {
        match self {
            Self::System => crate::i18n::system_locale(),
            Self::Fr => crate::i18n::Locale::Fr,
            Self::En => crate::i18n::Locale::En,
        }
    }
}

/// Dictation language, frozen at the start of each take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    /// French and English in the same take: Rambler recognizes both, and the
    /// local typography follows the language detected in each result.
    Auto,
    #[default]
    French,
    English,
    // Officially tuned Rambler languages
    German,
    Spanish,
    Italian,
    Portuguese,
    Russian,
    Arabic,
    Japanese,
    Korean,
    Hindi,
    // Supported Indian languages (Rambler / Gboard)
    Bengali,
    Gujarati,
    Kannada,
    Malayalam,
    Marathi,
    Punjabi,
    Tamil,
    Telugu,
    Urdu,
    // Additional languages supported via Rambler's multilingual Gemini backend
    ChineseSimplified,
    ChineseTraditional,
    Dutch,
    Polish,
    Turkish,
    Ukrainian,
    Indonesian,
    Vietnamese,
    Thai,
    Swedish,
    Czech,
    Romanian,
    Greek,
    Hebrew,
    Danish,
    Finnish,
    Norwegian,
    Hungarian,
    Catalan,
}

impl Language {
    /// Every supported language variant, in stable canonical order.
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::French,
        Self::English,
        Self::German,
        Self::Spanish,
        Self::Italian,
        Self::Portuguese,
        Self::Russian,
        Self::Arabic,
        Self::Japanese,
        Self::Korean,
        Self::Hindi,
        Self::Bengali,
        Self::Gujarati,
        Self::Kannada,
        Self::Malayalam,
        Self::Marathi,
        Self::Punjabi,
        Self::Tamil,
        Self::Telugu,
        Self::Urdu,
        Self::ChineseSimplified,
        Self::ChineseTraditional,
        Self::Dutch,
        Self::Polish,
        Self::Turkish,
        Self::Ukrainian,
        Self::Indonesian,
        Self::Vietnamese,
        Self::Thai,
        Self::Swedish,
        Self::Czech,
        Self::Romanian,
        Self::Greek,
        Self::Hebrew,
        Self::Danish,
        Self::Finnish,
        Self::Norwegian,
        Self::Hungarian,
        Self::Catalan,
    ];

    /// Primary BCP-47 code sent to Rambler in `ProtocolConfig::language`.
    pub fn code(self) -> &'static str {
        match self {
            Self::Auto | Self::French => "fr-FR",
            Self::English => "en-US",
            Self::German => "de-DE",
            Self::Spanish => "es-ES",
            Self::Italian => "it-IT",
            Self::Portuguese => "pt-BR",
            Self::Russian => "ru-RU",
            Self::Arabic => "ar-SA",
            Self::Japanese => "ja-JP",
            Self::Korean => "ko-KR",
            Self::Hindi => "hi-IN",
            Self::Bengali => "bn-IN",
            Self::Gujarati => "gu-IN",
            Self::Kannada => "kn-IN",
            Self::Malayalam => "ml-IN",
            Self::Marathi => "mr-IN",
            Self::Punjabi => "pa-IN",
            Self::Tamil => "ta-IN",
            Self::Telugu => "te-IN",
            Self::Urdu => "ur-IN",
            Self::ChineseSimplified => "zh-CN",
            Self::ChineseTraditional => "zh-TW",
            Self::Dutch => "nl-NL",
            Self::Polish => "pl-PL",
            Self::Turkish => "tr-TR",
            Self::Ukrainian => "uk-UA",
            Self::Indonesian => "id-ID",
            Self::Vietnamese => "vi-VN",
            Self::Thai => "th-TH",
            Self::Swedish => "sv-SE",
            Self::Czech => "cs-CZ",
            Self::Romanian => "ro-RO",
            Self::Greek => "el-GR",
            Self::Hebrew => "he-IL",
            Self::Danish => "da-DK",
            Self::Finnish => "fi-FI",
            Self::Norwegian => "nb-NO",
            Self::Hungarian => "hu-HU",
            Self::Catalan => "ca-ES",
        }
    }

    /// Secondary codes sent in `ProtocolConfig::secondary_languages`.
    pub fn secondary_codes(self) -> Vec<String> {
        match self {
            Self::Auto => vec!["en-US".into()],
            _ => Vec::new(),
        }
    }

    /// Whether ordinary prose separates words with ASCII spaces.
    /// CJK and Thai do not insert spaces after punctuation automatically.
    pub fn uses_word_spaces(self) -> bool {
        !matches!(
            self,
            Self::Japanese | Self::ChineseSimplified | Self::ChineseTraditional | Self::Thai
        )
    }

    /// Stable integer code for encrypted SQLite history rows.
    /// `0 = French`, `1 = English`, `2 = Auto` are frozen for backwards compatibility.
    pub fn to_storage_id(self) -> u8 {
        match self {
            Self::French => 0,
            Self::English => 1,
            Self::Auto => 2,
            Self::German => 3,
            Self::Spanish => 4,
            Self::Italian => 5,
            Self::Portuguese => 6,
            Self::Russian => 7,
            Self::Arabic => 8,
            Self::Japanese => 9,
            Self::Korean => 10,
            Self::Hindi => 11,
            Self::Bengali => 12,
            Self::Gujarati => 13,
            Self::Kannada => 14,
            Self::Malayalam => 15,
            Self::Marathi => 16,
            Self::Punjabi => 17,
            Self::Tamil => 18,
            Self::Telugu => 19,
            Self::Urdu => 20,
            Self::ChineseSimplified => 21,
            Self::ChineseTraditional => 22,
            Self::Dutch => 23,
            Self::Polish => 24,
            Self::Turkish => 25,
            Self::Ukrainian => 26,
            Self::Indonesian => 27,
            Self::Vietnamese => 28,
            Self::Thai => 29,
            Self::Swedish => 30,
            Self::Czech => 31,
            Self::Romanian => 32,
            Self::Greek => 33,
            Self::Hebrew => 34,
            Self::Danish => 35,
            Self::Finnish => 36,
            Self::Norwegian => 37,
            Self::Hungarian => 38,
            Self::Catalan => 39,
        }
    }

    /// Decode a persisted SQLite history language id (unknown ids fall back to English).
    pub fn from_storage_id(id: u8) -> Self {
        match id {
            0 => Self::French,
            1 => Self::English,
            2 => Self::Auto,
            3 => Self::German,
            4 => Self::Spanish,
            5 => Self::Italian,
            6 => Self::Portuguese,
            7 => Self::Russian,
            8 => Self::Arabic,
            9 => Self::Japanese,
            10 => Self::Korean,
            11 => Self::Hindi,
            12 => Self::Bengali,
            13 => Self::Gujarati,
            14 => Self::Kannada,
            15 => Self::Malayalam,
            16 => Self::Marathi,
            17 => Self::Punjabi,
            18 => Self::Tamil,
            19 => Self::Telugu,
            20 => Self::Urdu,
            21 => Self::ChineseSimplified,
            22 => Self::ChineseTraditional,
            23 => Self::Dutch,
            24 => Self::Polish,
            25 => Self::Turkish,
            26 => Self::Ukrainian,
            27 => Self::Indonesian,
            28 => Self::Vietnamese,
            29 => Self::Thai,
            30 => Self::Swedish,
            31 => Self::Czech,
            32 => Self::Romanian,
            33 => Self::Greek,
            34 => Self::Hebrew,
            35 => Self::Danish,
            36 => Self::Finnish,
            37 => Self::Norwegian,
            38 => Self::Hungarian,
            39 => Self::Catalan,
            _ => Self::English,
        }
    }
}

/// Text rendering profile, frozen at the start of each take.
/// Both profiles use `RenderPolicy::AsrOnly` on the SDK side; `Natural`
/// additionally applies the deterministic local rules of `crate::text`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RenderProfile {
    #[default]
    Natural,
    Faithful,
}

/// How the global shortcut drives a take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gesture {
    /// Press starts, release stops ("maintenir pour parler").
    #[default]
    Hold,
    /// First press starts, second press stops ("bascule").
    Toggle,
    /// Hybrid Wispr-like mode: a quick tap (< 300 ms) switches to hands-free
    /// toggle, while holding >= 300 ms stops automatically on release.
    Smart,
}

/// Which capture device to open for the next take.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum MicChoice {
    /// The Windows default capture endpoint, resolved at the start of each take.
    #[default]
    SystemDefault,
    /// A specific endpoint. `id` is the stable local endpoint id; `name` is for display.
    /// If it is missing, report it: never silently open another device.
    Named { id: String, name: String },
}

/// Edge of the configured global shortcut, as observed by the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyEdge {
    Pressed,
    Released,
}

/// Where the result of a take may go. Decided once, at the trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DestinationKind {
    /// The external field identified at the trigger (single insertion attempt).
    Field,
    /// Sambler's own draft (button "Dicter dans Sambler" or user choice).
    Sambler,
}

/// Session-level Windows events that interrupt dictation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemEvent {
    /// Workstation locked or session disconnected: stop the mic, disarm, erase the draft.
    SessionLocked,
    SessionUnlocked,
    /// System suspend: stop the mic and disarm.
    Suspending,
    Resumed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_languages_have_unique_storage_ids_valid_codes_and_serde_roundtrip() {
        assert_eq!(Language::ALL.len(), 40);
        assert_eq!(Language::French.to_storage_id(), 0);
        assert_eq!(Language::English.to_storage_id(), 1);
        assert_eq!(Language::Auto.to_storage_id(), 2);

        let mut seen_ids = HashSet::new();
        let mut seen_json = HashSet::new();
        for &lang in Language::ALL {
            let id = lang.to_storage_id();
            assert!(
                seen_ids.insert(id),
                "duplicate storage id {id} for {lang:?}"
            );
            assert_eq!(Language::from_storage_id(id), lang);

            let code = lang.code();
            assert!(
                code.contains('-'),
                "expected BCP-47 code for {lang:?}, got {code}"
            );

            let json = serde_json::to_string(&lang).unwrap();
            assert!(
                seen_json.insert(json.clone()),
                "duplicate serde value {json}"
            );
            let back: Language = serde_json::from_str(&json).unwrap();
            assert_eq!(back, lang);
        }

        assert_eq!(Language::Auto.secondary_codes(), vec!["en-US"]);
        assert!(Language::Japanese.secondary_codes().is_empty());
        assert!(!Language::Japanese.uses_word_spaces());
        assert!(!Language::ChineseSimplified.uses_word_spaces());
        assert!(!Language::Thai.uses_word_spaces());
        assert!(Language::French.uses_word_spaces());
        assert!(Language::Arabic.uses_word_spaces());
        assert!(Language::Hindi.uses_word_spaces());
    }

    #[test]
    fn ui_language_roundtrips_and_resolves() {
        assert_eq!(UiLanguage::default(), UiLanguage::System);
        assert_eq!(
            serde_json::to_string(&UiLanguage::System).unwrap(),
            "\"system\""
        );
        assert_eq!(serde_json::to_string(&UiLanguage::Fr).unwrap(), "\"fr\"");
        assert_eq!(serde_json::to_string(&UiLanguage::En).unwrap(), "\"en\"");
        assert_eq!(
            serde_json::from_str::<UiLanguage>("\"system\"").unwrap(),
            UiLanguage::System
        );
        assert_eq!(
            serde_json::from_str::<UiLanguage>("\"fr\"").unwrap(),
            UiLanguage::Fr
        );
        assert_eq!(
            serde_json::from_str::<UiLanguage>("\"en\"").unwrap(),
            UiLanguage::En
        );
        assert_eq!(UiLanguage::Fr.resolve(), crate::i18n::Locale::Fr);
        assert_eq!(UiLanguage::En.resolve(), crate::i18n::Locale::En);
        assert_eq!(UiLanguage::System.resolve(), crate::i18n::system_locale());
    }
}
