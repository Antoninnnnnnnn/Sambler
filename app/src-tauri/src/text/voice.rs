//! French and English spoken layout commands, on the complete admitted take.
//! Explicit personal rules take precedence; technical spans and replacement
//! text are never candidates. Commands are interpreted once, before prose
//! formatting.

use super::{Piece, prose};
use crate::i18n::{Locale, t};
use crate::ipc::VoiceCommandInfo;
use crate::model::Language;
use regex::Regex;
use std::{ops::Range, sync::LazyLock};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Line,
    PeriodLine,
    Paragraph,
    OpenQuote,
    CloseQuote,
    OpenQuoteEn,
    CloseQuoteEn,
    OpenParen,
    CloseParen,
}

impl Layout {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Line => "\n",
            Self::PeriodLine => ".\n",
            Self::Paragraph => "\n\n",
            Self::OpenQuote => "«",
            Self::CloseQuote => "»",
            Self::OpenQuoteEn => "\"",
            Self::CloseQuoteEn => "\"",
            Self::OpenParen => "(",
            Self::CloseParen => ")",
        }
    }

    pub(super) fn is_break(self) -> bool {
        matches!(self, Self::Line | Self::PeriodLine | Self::Paragraph)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Guard {
    /// Phrase can appear in ordinary prose ("nouvelle ligne de métro",
    /// "j'ai ajouté une nouvelle ligne, et voilà", "add a line break"): require
    /// a boundary on BOTH sides (or start/end of text / adjacent command).
    BothSides,
    /// Classic French "à la ligne" guard: left boundary OR trailing comma, and
    /// never immediately before a number.
    LeftOrRightComma,
    /// English "new line" / "next line" / "new paragraph" / "next paragraph":
    /// left boundary OR trailing comma, never before a number, and never
    /// immediately preceded by an English determiner/modifier ("a new line",
    /// "the next line", "write a new paragraph").
    EnBreak,
    /// Unambiguous dictation break ("point à la ligne", "period new line",
    /// "full stop new line"): only reject an immediate following number.
    NotBeforeNumber,
    /// Delimiter command ("ouvrez/ouvre les guillemets", "open quote", etc.).
    Delimiter,
}

const EN_DETERMINERS: &[&str] = &[
    "a", "an", "the", "this", "that", "each", "every", "one", "my", "your", "his", "her", "our",
    "their", "another", "some", "any", "no", "first", "second", "third", "last",
];

type CatalogEntry = (&'static str, Layout, &'static str, &'static str);

// Canonical French catalog shown in Settings help.
const FR_CATALOG: &[CatalogEntry] = &[
    (
        "à la ligne",
        Layout::Line,
        "Saut de ligne (aussi : retour à la ligne, saut de ligne, point à la ligne).",
        "Line break (also: retour à la ligne, saut de ligne, point à la ligne).",
    ),
    (
        "nouvelle ligne",
        Layout::Line,
        "Saut de ligne, encadré par des pauses ou en début/fin de phrase.",
        "Line break, surrounded by pauses or at the start/end of a sentence.",
    ),
    (
        "nouveau paragraphe",
        Layout::Paragraph,
        "Deux sauts de ligne, encadré par des pauses ou en début/fin de phrase.",
        "Two line breaks, surrounded by pauses or at the start/end of a sentence.",
    ),
    (
        "ouvrez les guillemets",
        Layout::OpenQuote,
        "Ouvre les guillemets français (aussi : ouvre les guillemets).",
        "Opens French guillemets (also: ouvre les guillemets).",
    ),
    (
        "fermez les guillemets",
        Layout::CloseQuote,
        "Ferme les guillemets français (aussi : ferme les guillemets).",
        "Closes French guillemets (also: ferme les guillemets).",
    ),
    (
        "ouvrez la parenthèse",
        Layout::OpenParen,
        "Ouvre une parenthèse (aussi : ouvre la parenthèse).",
        "Opens a parenthesis (also: ouvre la parenthèse).",
    ),
    (
        "fermez la parenthèse",
        Layout::CloseParen,
        "Ferme une parenthèse (aussi : ferme la parenthèse).",
        "Closes a parenthesis (also: ferme la parenthèse).",
    ),
];

// Canonical English catalog shown in Settings help.
const EN_CATALOG: &[CatalogEntry] = &[
    (
        "new line",
        Layout::Line,
        "Saut de ligne (aussi : next line, line break).",
        "Line break (also: next line, line break).",
    ),
    (
        "period new line",
        Layout::PeriodLine,
        "Point suivi d’un saut de ligne (aussi : full stop new line).",
        "Period followed by a line break (also: full stop new line).",
    ),
    (
        "new paragraph",
        Layout::Paragraph,
        "Deux sauts de ligne (aussi : next paragraph).",
        "Two line breaks (also: next paragraph).",
    ),
    (
        "open quote",
        Layout::OpenQuoteEn,
        "Ouvre les guillemets anglais (aussi : open quotes).",
        "Opens quotation marks (also: open quotes).",
    ),
    (
        "close quote",
        Layout::CloseQuoteEn,
        "Ferme les guillemets anglais (aussi : close quotes).",
        "Closes quotation marks (also: close quotes).",
    ),
    (
        "open parenthesis",
        Layout::OpenParen,
        "Ouvre une parenthèse (aussi : open paren).",
        "Opens a parenthesis (also: open paren).",
    ),
    (
        "close parenthesis",
        Layout::CloseParen,
        "Ferme une parenthèse (aussi : close paren).",
        "Closes a parenthesis (also: close paren).",
    ),
];

// All recognized French spoken phrases (longer phrases precede shorter
// substrings so leftmost-first alternation matches e.g. "point à la ligne"
// before "à la ligne").
const FR_RULES: &[(&str, Layout, Guard)] = &[
    (
        "point à la ligne",
        Layout::PeriodLine,
        Guard::NotBeforeNumber,
    ),
    ("retour à la ligne", Layout::Line, Guard::BothSides),
    ("saut de ligne", Layout::Line, Guard::BothSides),
    ("à la ligne", Layout::Line, Guard::LeftOrRightComma),
    ("nouvelle ligne", Layout::Line, Guard::BothSides),
    ("nouveau paragraphe", Layout::Paragraph, Guard::BothSides),
    ("ouvrez les guillemets", Layout::OpenQuote, Guard::Delimiter),
    ("ouvre les guillemets", Layout::OpenQuote, Guard::Delimiter),
    (
        "fermez les guillemets",
        Layout::CloseQuote,
        Guard::Delimiter,
    ),
    ("ferme les guillemets", Layout::CloseQuote, Guard::Delimiter),
    ("ouvrez la parenthèse", Layout::OpenParen, Guard::Delimiter),
    ("ouvre la parenthèse", Layout::OpenParen, Guard::Delimiter),
    ("fermez la parenthèse", Layout::CloseParen, Guard::Delimiter),
    ("ferme la parenthèse", Layout::CloseParen, Guard::Delimiter),
];

// All recognized English spoken phrases (longest-first alternation).
const EN_RULES: &[(&str, Layout, Guard)] = &[
    (
        "full stop new line",
        Layout::PeriodLine,
        Guard::NotBeforeNumber,
    ),
    (
        "period new line",
        Layout::PeriodLine,
        Guard::NotBeforeNumber,
    ),
    ("new line", Layout::Line, Guard::EnBreak),
    ("next line", Layout::Line, Guard::EnBreak),
    ("line break", Layout::Line, Guard::BothSides),
    ("new paragraph", Layout::Paragraph, Guard::EnBreak),
    ("next paragraph", Layout::Paragraph, Guard::EnBreak),
    ("open quotes", Layout::OpenQuoteEn, Guard::Delimiter),
    ("open quote", Layout::OpenQuoteEn, Guard::Delimiter),
    ("close quotes", Layout::CloseQuoteEn, Guard::Delimiter),
    ("close quote", Layout::CloseQuoteEn, Guard::Delimiter),
    ("open parenthesis", Layout::OpenParen, Guard::Delimiter),
    ("open paren", Layout::OpenParen, Guard::Delimiter),
    ("close parenthesis", Layout::CloseParen, Guard::Delimiter),
    ("close paren", Layout::CloseParen, Guard::Delimiter),
];

pub(super) fn catalog(language: Language, ui_locale: Locale) -> Vec<VoiceCommandInfo> {
    let entries = match language {
        Language::French => FR_CATALOG,
        Language::English => EN_CATALOG,
        _ => match ui_locale {
            Locale::Fr => FR_CATALOG,
            Locale::En => EN_CATALOG,
        },
    };
    entries
        .iter()
        .map(|&(spoken, layout, desc_fr, desc_en)| VoiceCommandInfo {
            spoken: spoken.into(),
            result: match layout {
                Layout::Line => "↵",
                Layout::PeriodLine => ".↵",
                Layout::Paragraph => "↵↵",
                _ => layout.text(),
            }
            .into(),
            description: t(ui_locale, desc_fr, desc_en).into(),
        })
        .collect()
}

fn compile_rules(rules: &[(&str, Layout, Guard)]) -> Regex {
    let alternatives: Vec<_> = rules
        .iter()
        .map(|(spoken, _, _)| {
            let phrase = regex::escape(spoken)
                .replace(' ', r"[\t\p{Zs}]+")
                // Recognize decomposed French accents too, without touching
                // the original text or computing offsets on a normalized copy.
                .replace('à', r"(?:à|a\u{300})")
                .replace('è', r"(?:è|e\u{300})");
            format!("({phrase})")
        })
        .collect();
    Regex::new(&format!(r"(?i)\b(?:{})\b", alternatives.join("|")))
        .expect("static spoken layout commands")
}

static SPOKEN_FR: LazyLock<Regex> = LazyLock::new(|| compile_rules(FR_RULES));
static SPOKEN_EN: LazyLock<Regex> = LazyLock::new(|| compile_rules(EN_RULES));

fn line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn inline_space(c: char) -> bool {
    c.is_whitespace() && !line_break(c)
}

fn word_joiner(c: char) -> bool {
    matches!(c, '\'' | '’' | 'ʼ' | '-' | '‐' | '‑')
}

fn boundary_punct(c: char) -> bool {
    matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '…')
}

fn preceded_by_en_determiner(context: &str) -> bool {
    let word = context
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '’' | 'ʼ'))
        .next()
        .unwrap_or("");
    !word.is_empty()
        && EN_DETERMINERS
            .iter()
            .any(|det| word.eq_ignore_ascii_case(det))
}

// Remove ASR commas (and single stops ONLY on the right side of a command),
// never a period preceding a break command, a period in a protected
// abbreviation/URL, or punctuation clusters such as ellipses.
fn removable(mark: char, other: Option<char>, single_stop: bool) -> bool {
    (mark == ',' || (single_stop && mark == '.'))
        && !other.is_some_and(|c| matches!(c, '.' | ',' | '!' | '?' | '…'))
}

pub(super) fn apply<'a>(
    language: Language,
    admitted: &'a str,
    pieces: Vec<Piece<'a>>,
) -> Vec<Piece<'a>> {
    let (regex, rules): (&Regex, &[(&str, Layout, Guard)]) = match language {
        Language::French => (&SPOKEN_FR, FR_RULES),
        Language::English => (&SPOKEN_EN, EN_RULES),
        _ => return pieces,
    };
    let mut matches = regex.captures_iter(admitted).peekable();
    if matches.peek().is_none() {
        return pieces;
    }
    // Use ranges in the admitted text, not per-piece protection scans: a
    // personal substitution might have split a URL or another opaque span.
    let protected: Vec<_> = prose::special_units(admitted)
        .map(|(range, _)| range)
        .collect();
    let intersects = |range: Range<usize>| {
        protected
            .get(protected.partition_point(|p| p.end <= range.start))
            .is_some_and(|p| p.start < range.end)
    };
    let mut out = Vec::new();
    for piece in pieces {
        let Piece::Prose(text) = piece else {
            out.push(piece);
            continue;
        };
        // Every Prose slice is borrowed directly from admitted by substitute.
        let start = text.as_ptr().addr() - admitted.as_ptr().addr();
        let end = start + text.len();
        let mut copied = start;
        while let Some(captures) = matches.next_if(|cap| cap.get(0).unwrap().start() < end) {
            let spoken = captures.get(0).unwrap().range();
            if spoken.start < copied || spoken.end > end || intersects(spoken.clone()) {
                continue;
            }
            let index = captures
                .iter()
                .skip(1)
                .position(|cap| cap.is_some())
                .unwrap();
            let (_, mut layout, guard) = rules[index];
            let before = &admitted[..spoken.start];
            let after = &admitted[spoken.end..];
            if before.ends_with(word_joiner) || after.starts_with(word_joiner) {
                continue;
            }
            let context = before.trim_end_matches(inline_space);
            let following = after.trim_start_matches(inline_space);
            let following_start = admitted.len() - following.len();

            if guard != Guard::Delimiter {
                if following.starts_with(char::is_numeric) {
                    continue;
                }
                let left_punct = context
                    .char_indices()
                    .next_back()
                    .is_some_and(|(idx, ch)| boundary_punct(ch) && !intersects(idx..context.len()));
                let left_boundary = context.is_empty()
                    || (copied != start && context.len() <= copied)
                    || context.ends_with(line_break)
                    || left_punct;

                let right_punct = following.chars().next().is_some_and(|ch| {
                    boundary_punct(ch)
                        && !intersects(following_start..following_start + ch.len_utf8())
                });
                let followed_by_command = matches
                    .peek()
                    .is_some_and(|next| next.get(0).unwrap().start() == following_start);
                let right_boundary = following.is_empty()
                    || following.starts_with(line_break)
                    || right_punct
                    || followed_by_command;

                let allowed = match guard {
                    Guard::BothSides => left_boundary && right_boundary,
                    Guard::LeftOrRightComma => left_boundary || following.starts_with(','),
                    Guard::EnBreak => {
                        !preceded_by_en_determiner(context)
                            && (left_boundary || following.starts_with(','))
                    }
                    Guard::NotBeforeNumber => true,
                    Guard::Delimiter => true,
                };
                if !allowed {
                    continue;
                }
            }

            let mut left = admitted[copied..spoken.start].trim_end_matches(inline_space);
            if let Some(mark) = left.chars().next_back() {
                let mark_start = copied + left.len() - mark.len_utf8();
                let preceding = admitted[..mark_start].chars().next_back();
                // Always preserve a preceding sentence-ending `.` (only strip
                // ASR pause commas on the left side).
                if removable(mark, preceding, false)
                    && !intersects(mark_start..mark_start + mark.len_utf8())
                {
                    left = admitted[copied..mark_start].trim_end_matches(inline_space);
                }
            }
            // Avoid emitting a duplicate period when "point à la ligne" or
            // "period new line" follows text that already ends with terminal punctuation.
            if layout == Layout::PeriodLine
                && left
                    .chars()
                    .next_back()
                    .is_some_and(|c| matches!(c, '.' | '!' | '?' | '…'))
            {
                layout = Layout::Line;
            }
            let mut right = admitted[spoken.end..end].trim_start_matches(inline_space);
            let mut chars = right.chars();
            if let Some(mark) = chars.next() {
                let mark_start = end - right.len();
                if removable(mark, chars.next(), true)
                    && !intersects(mark_start..mark_start + mark.len_utf8())
                {
                    right = right[mark.len_utf8()..].trim_start_matches(inline_space);
                }
            }
            if !left.is_empty() {
                out.push(Piece::Prose(left));
            }
            out.push(Piece::Layout(layout));
            copied = end - right.len();
        }
        if copied < end {
            out.push(Piece::Prose(&admitted[copied..end]));
        }
    }
    out
}
