//! Local language guess for `Language::Auto`. Rambler recognizes French and
//! English in the same take but does not report which one it heard (the
//! response language fields are empty in practice), so the typography —
//! French spaces and guillemets, or English punctuation — follows the text
//! itself. Deterministic, no model: common function words, French elisions,
//! NFC-normalized accented letters, ignoring protected technical spans.

use super::prose::{self, Kind};
use crate::model::Language;
use icu_normalizer::ComposingNormalizerBorrowed;
use unicode_segmentation::UnicodeSegmentation;

// Words shared between both languages are intentionally excluded from both
// lists: "a" and "on", so that "Paul a dit..." never flips to English; "car",
// "son", "pour" and "ton", so that "My car broke!" stays English; "an", "or"
// and "me", so that "Bon nouvel an" and "On me demande" stay French.
const FRENCH: &[&str] = &[
    "le",
    "la",
    "les",
    "un",
    "une",
    "des",
    "du",
    "de",
    "et",
    "est",
    "je",
    "tu",
    "il",
    "elle",
    "nous",
    "vous",
    "ils",
    "elles",
    "que",
    "qui",
    "dans",
    "pas",
    "ne",
    "avec",
    "sur",
    "au",
    "aux",
    "ce",
    "cette",
    "ces",
    "mais",
    "ou",
    "donc",
    "mon",
    "ma",
    "mes",
    "ta",
    "tes",
    "sa",
    "ses",
    "leur",
    "leurs",
    "notre",
    "votre",
    "très",
    "bien",
    "merci",
    "bonjour",
    "oui",
    "non",
    "à",
    "été",
    "être",
    "avoir",
    "fait",
    "faire",
    "y",
    "en",
    "c'est",
    "j'ai",
    "qu'il",
    "n'est",
    "d'un",
    "d'une",
    "aujourd'hui",
    "demain",
];

const FRENCH_ELISIONS: &[&str] = &["l'", "d'", "s'", "qu'", "j'", "n'", "m'", "t'", "c'"];

const ENGLISH: &[&str] = &[
    "the",
    "and",
    "is",
    "are",
    "to",
    "of",
    "in",
    "you",
    "i",
    "it",
    "for",
    "with",
    "that",
    "this",
    "we",
    "be",
    "was",
    "were",
    "have",
    "has",
    "not",
    "do",
    "does",
    "can",
    "will",
    "would",
    "should",
    "my",
    "your",
    "our",
    "their",
    "they",
    "he",
    "she",
    "at",
    "from",
    "by",
    "but",
    "if",
    "so",
    "please",
    "thanks",
    "thank",
    "hello",
    "yes",
    "no",
    "what",
    "when",
    "where",
    "how",
    "why",
    "there",
    "here",
    "let's",
    "i'm",
    "it's",
    "don't",
    "can't",
    "today",
    "tomorrow",
    "meeting",
    "her",
    "his",
    "him",
    "us",
    "them",
    "could",
    "just",
    "good",
    "great",
    "sounds",
    // Spoken layout commands, which only run once English is recognized.
    "new",
    "line",
    "quote",
    "quotes",
    "paragraph",
    "parenthesis",
    "paren",
];

fn has_french_elision(word: &str) -> bool {
    FRENCH_ELISIONS.iter().any(|prefix| {
        word.strip_prefix(prefix)
            .is_some_and(|rest| rest.chars().next().is_some_and(char::is_alphabetic))
    })
}

fn score_slice(
    slice: &str,
    nfc: &ComposingNormalizerBorrowed<'_>,
    french: &mut i32,
    english: &mut i32,
) {
    for word in slice.unicode_words() {
        let normalized = if word.is_ascii() {
            word.to_ascii_lowercase()
        } else {
            nfc.normalize(word).to_lowercase().replace(['’', 'ʼ'], "'")
        };
        if FRENCH.contains(&normalized.as_str()) || has_french_elision(&normalized) {
            *french += 2;
        }
        if ENGLISH.contains(&normalized.as_str()) {
            *english += 2;
        }
        if normalized.chars().any(|c| "éèêëàâîïôûùüçœæ".contains(c)) {
            *french += 1;
        }
    }
}

/// French or English for the typography of `text`; ties and empty text go to
/// French, the product's first language.
pub(super) fn detect(text: &str) -> Language {
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    let mut french = 0_i32;
    let mut english = 0_i32;
    let mut cursor = 0;
    for (range, kind) in prose::special_units(text) {
        if kind == Kind::Opaque {
            if cursor < range.start {
                score_slice(&text[cursor..range.start], &nfc, &mut french, &mut english);
            }
            cursor = cursor.max(range.end);
        }
    }
    if cursor < text.len() {
        score_slice(&text[cursor..], &nfc, &mut french, &mut english);
    }
    if english > french {
        Language::English
    } else {
        Language::French
    }
}

#[cfg(test)]
mod tests {
    use super::detect;
    use crate::model::Language::{English, French};

    #[test]
    fn detects_the_language_of_typical_dictations() {
        assert_eq!(detect("Rendez-vous jeudi à 14 heures."), French);
        assert_eq!(detect("Let us meet on Thursday at 2:00 p.m."), English);
        assert_eq!(detect("Je ne pourrai pas venir demain."), French);
        assert_eq!(detect("Could you send me the invoice by Friday?"), English);
        assert_eq!(
            detect("Write a function that sorts the list by date."),
            English
        );
        assert_eq!(detect("Écris une fonction qui trie la liste."), French);
        // Mixed: the majority decides.
        assert_eq!(
            detect("On fait le point sur le pull request demain"),
            French
        );
        assert_eq!(detect("Please review the PR, merci"), English);
        assert_eq!(detect(""), French);
    }

    #[test]
    fn homographs_do_not_decide_the_language() {
        for english in [
            "My car broke!",
            "My son called?",
            "Pour the water!",
            "Call him or her?",
            "She could just ask them.",
            "Open quote test close quote",
            "Sounds good, new line",
            "Open paren test close paren",
        ] {
            assert_eq!(detect(english), English, "{english}");
        }
        for french in [
            "Je pars à New York en juin",
            "Bon nouvel an ?",
            "Pour demain ?",
            "Son avis compte !",
            "Ton or ou mon argent ?",
            "On me demande pourquoi.",
            "Je reste, car il pleut.",
        ] {
            assert_eq!(detect(french), French, "{french}");
        }
    }

    #[test]
    fn handles_french_verb_a_elisions_nfd_accents_and_protected_spans() {
        // French verb "a" must not flip short French sentences to English.
        assert_eq!(detect("Paul a dit bonjour !"), French);
        assert_eq!(detect("Pierre a fini !"), French);
        assert_eq!(detect("Marc a parlé."), French);
        // Elisions with straight or curly apostrophes score French.
        assert_eq!(detect("L'équipe a validé."), French);
        assert_eq!(detect("D’accord, l’objectif reste prioritaire."), French);
        assert_eq!(detect("Qu’attend-on ?"), French);
        assert_eq!(detect("S'il vient."), French);
        // Decomposed NFD accents normalize to NFC before voting.
        assert_eq!(detect("e\u{301}te\u{301} tre\u{300}s chaud"), French);
        assert_eq!(detect("A\u{300} biento\u{302}t !"), French);
        // URLs, paths and inline code with English words must not skew voting.
        assert_eq!(
            detect("Voir https://example.com/in/the/docs/for/you ?"),
            French
        );
        assert_eq!(
            detect("Regarde `if the user is in the list for you` !"),
            French
        );
        assert_eq!(detect(r#"Ouvre C:\Users\me\the\in\for\docs.txt !"#), French);
    }
}
