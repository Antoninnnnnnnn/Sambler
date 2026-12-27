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

    /// Closing delimiters end a quotation or an aside, not the sentence around
    /// it: the stop or comma that follows them belongs to that sentence.
    fn keeps_following_mark(self) -> bool {
        matches!(
            self,
            Self::CloseQuote | Self::CloseQuoteEn | Self::CloseParen
        )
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
    "their", "another", "some", "any", "no", "first", "second", "third", "last", "brand", "whole",
    "entire", "all", "these", "those",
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

fn terminal_punct(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…')
}

// Remove ASR commas (and single stops ONLY on the right side of a break or an
// opening delimiter), never a period preceding a break command, a period in a
// protected abbreviation/URL, or punctuation clusters such as ellipses.
fn removable(mark: char, other: Option<char>, single_stop: bool) -> bool {
    (mark == ',' || (single_stop && mark == '.'))
        && !other.is_some_and(|c| matches!(c, '.' | ',' | '!' | '?' | '…'))
}

/// One spoken phrase whose span, neighbours and [`Guard`] can be validated.
struct Candidate {
    span: Range<usize>,
    layout: Layout,
    guard: Guard,
}

/// Everything needed to decide whether a phrase is a command, independent of
/// how much text was already copied. Shared by the phrase being interpreted
/// and by the look-ahead that treats the next command as a right boundary.
struct Scanner<'a> {
    admitted: &'a str,
    rules: &'static [(&'static str, Layout, Guard)],
    /// URL, code, amount… spans, in order.
    protected: Vec<Range<usize>>,
}

impl Scanner<'_> {
    fn intersects(&self, range: Range<usize>) -> bool {
        self.protected
            .get(self.protected.partition_point(|p| p.end <= range.start))
            .is_some_and(|p| p.start < range.end)
    }

    fn candidate(&self, captures: &regex::Captures<'_>) -> Option<Candidate> {
        let span = captures.get(0)?.range();
        let index = captures.iter().skip(1).position(|cap| cap.is_some())?;
        let &(_, layout, guard) = self.rules.get(index)?;
        Some(Candidate {
            span,
            layout,
            guard,
        })
    }

    /// Whether `candidate` really is a command inside a prose slice ending at
    /// `end`. `after_boundary` means that only spaces separate it from an
    /// explicit boundary the admitted text does not show (a command, or a
    /// personal replacement ending like a sentence); `before_command` that only
    /// spaces separate it from the next command.
    fn accepts(
        &self,
        candidate: &Candidate,
        end: usize,
        after_boundary: bool,
        before_command: bool,
    ) -> bool {
        let Candidate { span, guard, .. } = candidate;
        if span.end > end || self.intersects(span.clone()) {
            return false;
        }
        let before = &self.admitted[..span.start];
        let after = &self.admitted[span.end..];
        if before.ends_with(word_joiner) || after.starts_with(word_joiner) {
            return false;
        }
        if *guard == Guard::Delimiter {
            return true;
        }
        let context = before.trim_end_matches(inline_space);
        let following = after.trim_start_matches(inline_space);
        let following_start = self.admitted.len() - following.len();
        if following.starts_with(char::is_numeric) {
            return false;
        }
        let left_punct = context
            .char_indices()
            .next_back()
            .is_some_and(|(idx, ch)| boundary_punct(ch) && !self.intersects(idx..context.len()));
        let left_boundary =
            after_boundary || context.is_empty() || context.ends_with(line_break) || left_punct;

        let left_or_comma = || left_boundary || following.starts_with(',');
        match guard {
            Guard::BothSides => {
                left_boundary
                    && (following.is_empty()
                        || following.starts_with(line_break)
                        || following.chars().next().is_some_and(|ch| {
                            boundary_punct(ch)
                                && !self
                                    .intersects(following_start..following_start + ch.len_utf8())
                        })
                        || before_command)
            }
            Guard::LeftOrRightComma => left_or_comma(),
            Guard::EnBreak => !preceded_by_en_determiner(context) && left_or_comma(),
            Guard::NotBeforeNumber | Guard::Delimiter => true,
        }
    }

    /// For each candidate of a prose slice, whether the next one starts right
    /// after it and is itself a command: "nouvelle ligne à la ligne 3" has none.
    /// Computed from the right, since a chain is only as good as its last link.
    fn followed_by_command(&self, candidates: &[Candidate], end: usize) -> Vec<bool> {
        let mut followed = vec![false; candidates.len()];
        for i in (1..candidates.len()).rev() {
            let gap = self
                .admitted
                .get(candidates[i - 1].span.end..candidates[i].span.start);
            followed[i - 1] = gap.is_some_and(|gap| gap.chars().all(inline_space))
                && self.accepts(&candidates[i], end, true, followed[i]);
        }
        followed
    }
}

/// Whether the last emitted piece bounds a command that directly follows it.
/// An ordinary replaced word does not: "allé" -> "parti" keeps "à la ligne".
fn ends_with_boundary(out: &[Piece<'_>]) -> bool {
    match out.last() {
        Some(Piece::Layout(_)) => true,
        Some(Piece::Literal(text)) => text
            .trim_end_matches(inline_space)
            .ends_with(|c| boundary_punct(c) || line_break(c)),
        Some(Piece::Prose(_)) | None => false,
    }
}

/// Last character already emitted, used when no prose separates a command from
/// the personal replacement (or command) before it.
fn last_emitted(out: &[Piece<'_>]) -> Option<char> {
    match out.last()? {
        Piece::Prose(text) => text.chars().next_back(),
        Piece::Literal(text) => text.trim_end_matches(inline_space).chars().next_back(),
        Piece::Layout(layout) => layout.text().chars().next_back(),
    }
}

pub(super) fn apply<'a>(
    language: Language,
    admitted: &'a str,
    pieces: Vec<Piece<'a>>,
) -> Vec<Piece<'a>> {
    let (regex, rules): (&Regex, &'static [(&str, Layout, Guard)]) = match language {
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
    let scanner = Scanner {
        admitted,
        rules,
        protected: prose::special_units(admitted)
            .map(|(range, _)| range)
            .collect(),
    };
    let mut out: Vec<Piece<'a>> = Vec::new();
    for piece in pieces {
        let Piece::Prose(text) = piece else {
            out.push(piece);
            continue;
        };
        // Every Prose slice is borrowed directly from admitted by substitute.
        let start = text.as_ptr().addr() - admitted.as_ptr().addr();
        let end = start + text.len();
        let mut copied = start;
        let mut candidates = Vec::new();
        while let Some(captures) = matches.next_if(|cap| cap.get(0).unwrap().start() < end) {
            // Phrases starting before the slice belong to a personal rule.
            candidates.extend(
                scanner
                    .candidate(&captures)
                    .filter(|candidate| candidate.span.start >= start),
            );
        }
        let followed = scanner.followed_by_command(&candidates, end);
        for (candidate, before_command) in candidates.iter().zip(followed) {
            let spoken = candidate.span.clone();
            let after_boundary = admitted[copied..spoken.start].chars().all(inline_space)
                && ends_with_boundary(&out);
            if !scanner.accepts(candidate, end, after_boundary, before_command) {
                continue;
            }
            let mut layout = candidate.layout;

            let mut left = admitted[copied..spoken.start].trim_end_matches(inline_space);
            if let Some(mark) = left.chars().next_back() {
                let mark_start = copied + left.len() - mark.len_utf8();
                let preceding = admitted[..mark_start].chars().next_back();
                // Always preserve a preceding sentence-ending `.` (only strip
                // ASR pause commas on the left side).
                if removable(mark, preceding, false)
                    && !scanner.intersects(mark_start..mark_start + mark.len_utf8())
                {
                    left = admitted[copied..mark_start].trim_end_matches(inline_space);
                }
            }
            // Avoid emitting a duplicate period when "point à la ligne" or
            // "period new line" follows text that already ends with terminal punctuation.
            // The text before may be a personal replacement ("Merci.").
            if layout == Layout::PeriodLine
                && left
                    .chars()
                    .next_back()
                    .or_else(|| last_emitted(&out))
                    .is_some_and(terminal_punct)
            {
                layout = Layout::Line;
            }
            let mut right = admitted[spoken.end..end].trim_start_matches(inline_space);
            let mut chars = right.chars();
            if let Some(mark) = chars.next() {
                let mark_start = end - right.len();
                if !layout.keeps_following_mark()
                    && removable(mark, chars.next(), true)
                    && !scanner.intersects(mark_start..mark_start + mark.len_utf8())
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
