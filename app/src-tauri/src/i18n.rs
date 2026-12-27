//! Backend localization (French and English).
//!
//! Resolves the OS UI language on Windows (`GetUserDefaultUILanguage`), macOS
//! (`CFLocaleCopyPreferredLanguages`) or POSIX (`LC_ALL`, `LC_MESSAGES`, `LANG`)
//! and provides lightweight helpers for all user-facing Rust strings (tray menu,
//! native dialogs, command errors, file transcription errors, and voice-command
//! descriptions).

use serde::{Deserialize, Serialize};

/// Resolved UI locale used across the Rust backend and pushed to WebViews.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Locale {
    #[default]
    Fr,
    En,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// Map a Windows `LANGID` to Sambler's supported UI locales: any French
/// sublanguage (`fr-FR`, `fr-CA`, `fr-BE`, `fr-CH`, …) yields `Locale::Fr`;
/// all other locales default to `Locale::En`.
#[cfg(any(windows, test))]
fn locale_from_win_langid(lang_id: u16) -> Locale {
    const LANG_FRENCH: u16 = 0x000c;
    let primary = lang_id & 0x03ff;
    if primary == LANG_FRENCH {
        Locale::Fr
    } else {
        Locale::En
    }
}

/// Map a POSIX locale string (e.g. `fr_FR.UTF-8`, `en_US.UTF-8`, `C`) to a
/// supported UI locale.
#[cfg(any(not(windows), test))]
fn locale_from_posix(value: &str) -> Locale {
    let trimmed = value.trim();
    // `get`: the value may start with a character longer than one byte.
    if trimmed
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("fr"))
    {
        Locale::Fr
    } else {
        Locale::En
    }
}

/// Map an Apple language tag (`fr-FR`, `fr-CA`, `fr`, `en-FR`) to a supported UI
/// locale. Only the language counts: `en-FR` is English used in France.
#[cfg(any(target_os = "macos", test))]
fn locale_from_apple_language(tag: &str) -> Locale {
    let language = tag.trim().split(['-', '_']).next().unwrap_or_default();
    if language.eq_ignore_ascii_case("fr") {
        Locale::Fr
    } else {
        Locale::En
    }
}

/// First of the user's preferred languages (System Settings > General >
/// Language & Region). An application started from Finder has no `LANG`.
#[cfg(target_os = "macos")]
fn preferred_apple_language() -> Option<String> {
    use objc2_core_foundation::{CFLocale, CFString};
    let languages = CFLocale::preferred_languages()?;
    // SAFETY: documented to be an array of `CFString` language identifiers.
    let languages = unsafe { languages.cast_unchecked::<CFString>() };
    let first = languages.get(0)?.to_string();
    (!first.trim().is_empty()).then_some(first)
}

/// Detect the operating system's current UI locale.
pub fn system_locale() -> Locale {
    #[cfg(windows)]
    {
        // SAFETY: `GetUserDefaultUILanguage` takes no arguments and returns a LANGID.
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        locale_from_win_langid(lang_id)
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        if let Some(tag) = preferred_apple_language() {
            return locale_from_apple_language(&tag);
        }
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(value) = std::env::var(var)
                && !value.trim().is_empty()
            {
                return locale_from_posix(&value);
            }
        }
        Locale::En
    }
}

/// Pick between a French and an English value for `locale`.
#[inline]
pub fn pick<T>(locale: Locale, fr: T, en: T) -> T {
    match locale {
        Locale::Fr => fr,
        Locale::En => en,
    }
}

/// Pick between a French and an English static string for `locale`.
#[inline]
pub fn t(locale: Locale, fr: &'static str, en: &'static str) -> &'static str {
    pick(locale, fr, en)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_langid_maps_all_french_variants_to_fr_and_others_to_en() {
        assert_eq!(locale_from_win_langid(0x040c), Locale::Fr); // fr-FR
        assert_eq!(locale_from_win_langid(0x0c0c), Locale::Fr); // fr-CA
        assert_eq!(locale_from_win_langid(0x080c), Locale::Fr); // fr-BE
        assert_eq!(locale_from_win_langid(0x100c), Locale::Fr); // fr-CH
        assert_eq!(locale_from_win_langid(0x0409), Locale::En); // en-US
        assert_eq!(locale_from_win_langid(0x0809), Locale::En); // en-GB
        assert_eq!(locale_from_win_langid(0x0407), Locale::En); // de-DE
        assert_eq!(locale_from_win_langid(0x0411), Locale::En); // ja-JP
    }

    #[test]
    fn posix_locale_maps_french_and_non_french() {
        assert_eq!(locale_from_posix("fr_FR.UTF-8"), Locale::Fr);
        assert_eq!(locale_from_posix("FR-ca"), Locale::Fr);
        assert_eq!(locale_from_posix("en_US.UTF-8"), Locale::En);
        assert_eq!(locale_from_posix("C"), Locale::En);
        assert_eq!(locale_from_posix(""), Locale::En);
        assert_eq!(locale_from_posix("f"), Locale::En);
        assert_eq!(locale_from_posix("f\u{e9}"), Locale::En);
        assert_eq!(locale_from_posix("\u{65e5}\u{672c}"), Locale::En);
    }

    #[test]
    fn apple_language_follows_the_language_not_the_region() {
        for tag in ["fr-FR", "fr-CA", "fr", "FR-be", "fr_CH", " fr-FR "] {
            assert_eq!(locale_from_apple_language(tag), Locale::Fr, "{tag}");
        }
        // `en-FR`: English in France. `frp`, `fro`: other languages.
        for tag in ["en-FR", "en-US", "de-DE", "zh-Hans-FR", "frp-FR", "f", ""] {
            assert_eq!(locale_from_apple_language(tag), Locale::En, "{tag}");
        }
    }

    #[test]
    fn locale_serde_roundtrip() {
        assert_eq!(serde_json::to_string(&Locale::Fr).unwrap(), "\"fr\"");
        assert_eq!(serde_json::to_string(&Locale::En).unwrap(), "\"en\"");
        assert_eq!(
            serde_json::from_str::<Locale>("\"fr\"").unwrap(),
            Locale::Fr
        );
        assert_eq!(
            serde_json::from_str::<Locale>("\"en\"").unwrap(),
            Locale::En
        );
    }

    #[test]
    fn pick_and_t_select_matching_branch() {
        assert_eq!(t(Locale::Fr, "Bonjour", "Hello"), "Bonjour");
        assert_eq!(t(Locale::En, "Bonjour", "Hello"), "Hello");
        assert_eq!(pick(Locale::Fr, 1, 2), 1);
        assert_eq!(pick(Locale::En, 1, 2), 2);
    }
}
