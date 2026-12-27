//! Conservative formatting of ordinary prose, not a parser or a rewriter.

use super::{Language, Piece, TextOptions, TextRules, voice::Layout};
use regex::Regex;
use std::{ops::Range, sync::LazyLock};
use unicode_segmentation::UnicodeSegmentation;

// First recognize literal-looking spans. A dotted run with no separator
// could be a filename or a domain, so do not guess that it is two sentences.
// The numeric alternative accepts ASCII/NBSP/NNBSP grouping, French and
// English clocks, ISO-8601 timestamps, and ambiguous SDK joins such as `3. 14`
// or `3... 14`.
static SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?:
            (?s:```.*?```) | `[^`\r\n]+`
          | \x22(?:(?i:[A-Z]:)[\\/]|\\\\|\.{1,2}[\\/]|~/|/)[^\x22\r\n]*\x22
          | \b\d{4}-\d{2}-\d{2}[Tt]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:[Zz]|[+-]\d{2}:?\d{2})?\b
          | \b[\p{L}\p{M}\p{N}_.+%'-]+@[\p{L}\p{M}\p{N}-]+(?:\.[\p{L}\p{M}\p{N}-]+)+
          | \b[A-Za-z_]\w*(?:::\w+)+
          | \b[A-Za-z_]\w*\([^()\r\n]*\)
          | \b[A-Za-z_]\w*(?:[-+*/]=|[=<>]=?|\+\+|--)\w*
          | \b[A-Za-z_]\w*[+*]\w+\b
          | (?:--[A-Za-z]|\#[\p{L}_]|@[\p{L}_])[\w-]*
        )
        | (?P<url_or_path>
            (?i:\b[A-Z][A-Z0-9+.-]*://|\bwww\.|\bmailto:)[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]+
          | (?i:\blocalhost):[0-9]+(?:[/?][^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]*)?
          | (?:(?i:\b[A-Z]:)[\\/]|\\\\|\.{1,2}[\\/]|~/)[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]*
          | /[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]+
          | \b[\p{L}\p{M}\p{N}_.-]+\\[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]+
          | \b[\p{L}\p{M}\p{N}_.-]+/[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;/]+/[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]+
          | \b[\p{L}\p{M}\p{N}_.-]*[._\d][\p{L}\p{M}\p{N}_.-]*/[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]+
          | \b[\p{L}\p{M}\p{N}_.-]+/(?:\.[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]+|[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;/]*(?:_[A-Za-z0-9]|\.[A-Za-z0-9]{1,10})[^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]*)
        )
        | (?P<dotted>
            (?:\b[\p{L}_][\w-]*(?:\.[\w-]+)+
              |\b\p{Nd}[\w-]*(?:\.[\w-]+)*\.[\p{L}_][\w-]*(?:\.[\w-]+)*
              |\.[A-Za-z_-][\w-]*(?:\.[\w-]+)*)
            (?::[0-9]+)? (?:\?[\p{L}\p{N}_%][^\s<>«»“”\x22。、，！？；：「」『』（）【】،؛؟۔।॥;]*|\.?)
        )
        | (?:
            \b[A-Za-z_][A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+)*(?::[A-Za-z0-9_-]+(?:[./+-][A-Za-z0-9_-]+)*)+
        )
        | (?:
            \b(?:[A-Za-z\d]+_(?:\w+)?|_[A-Za-z\d_]\w*|[a-z][a-z0-9]*[A-Z][A-Za-z0-9]*)\b
        )
        | (?:
            (?:[+−-][\x20\u00A0\u202F]*)?
            (?:(?:\p{Sc}|(?i:\b(?:EUR|USD|GBP|CAD|CHF))) [\x20\u00A0\u202F]*)?
            \b\p{Nd}+
            (?:[\x20\u00A0\u202F]+\p{Nd}+
              |[\x20\u00A0\u202F]*(?:[.,:…/−-][\x20\x{A0}\x{202F}]*)+[\x20\u00A0\u202F]*\p{Nd}+)*
            (?:[\x20\u00A0\u202F]*
               (?:[hH]\b(?:[\x20\u00A0\u202F]*\p{Nd}+)?
                 # The stop belongs to "p.m." but ends the sentence after "pm".
                 |(?i:[ap]\. [\x20\u00A0\u202F]* m\b\.? | [ap] [\x20\u00A0\u202F]* m\b)
                 |\p{Sc}|%|(?i:(?:EUR|USD|GBP|CAD|CHF)\b)))?
            (?:[\p{L}\p{M}_][\p{L}\p{M}\p{N}_]*)?
        )
        | (?P<abbreviation>
            \b(?i:(?:mr|mrs|ms|dr|prof|st|mt|mme|mlle|m|sr|jr|vs|etc|cf|env|réf|no|e\.g|i\.e|p\.[\x20\u00A0\u202F]*ex)\.)
          | \b[A-Z]\.
        )"#,
    )
    .expect("static prose regex")
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Plain,
    Space,
    Opaque,
    Abbreviation,
    Literal,
    Layout(Layout),
}

#[derive(Clone, Copy)]
struct Unit<'a> {
    text: &'a str,
    kind: Kind,
}

impl Unit<'_> {
    fn mark(self) -> Option<char> {
        matches!(self.kind, Kind::Plain | Kind::Layout(_)).then_some(())?;
        match self.text {
            "." | "," | ";" | ":" | "!" | "?" | "«" | "»" | "…" | "،" | "؛" | "؟" | "۔" | "।"
            | "॥" | ";" | "！" | "？" => self.first(),
            _ => None,
        }
    }

    fn first(self) -> Option<char> {
        self.text.chars().next()
    }

    fn last(self) -> Option<char> {
        self.text.chars().next_back()
    }
}

fn inline_space(text: &str) -> bool {
    text.chars()
        .all(|c| matches!(c, ' ' | '\u{a0}' | '\u{202f}'))
}

fn push_plain<'a>(units: &mut Vec<Unit<'a>>, text: &'a str, light: bool) {
    let mut graphemes = text.grapheme_indices(true).peekable();
    while let Some((start, grapheme)) = graphemes.next() {
        if inline_space(grapheme) {
            let mut end = start + grapheme.len();
            while let Some(&(i, g)) = graphemes.peek().filter(|(_, g)| inline_space(g)) {
                end = i + g.len();
                graphemes.next();
            }
            units.push(Unit {
                kind: Kind::Space,
                text: &text[start..end],
            });
        } else if !(light
            && matches!(grapheme, "," | "،")
            && units
                .last()
                .is_some_and(|u| u.mark() == grapheme.chars().next()))
        {
            units.push(Unit {
                kind: Kind::Plain,
                text: grapheme,
            });
        }
    }
}

fn trim_url_or_path_punctuation(slice: &str) -> usize {
    let mut end = slice.len();
    while end > 0 {
        let current = &slice[..end];
        let Some(last) = current.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '。' | '、' | '，' | '！' | '？' | '；' | '：'
            | '「' | '」' | '『' | '』' | '（' | '）' | '【' | '】' | '،' | '؛' | '؟' | '۔'
            | '।' | '॥' | ';' => true,
            ')' => {
                let opens = current.bytes().filter(|&b| b == b'(').count();
                let closes = current.bytes().filter(|&b| b == b')').count();
                closes > opens
            }
            _ => false,
        };
        if !strip {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

pub(super) fn special_units(text: &str) -> impl Iterator<Item = (Range<usize>, Kind)> + '_ {
    SPECIAL.captures_iter(text).filter_map(|spans| {
        let span = spans.get(0).expect("whole match");
        let dotted = spans.name("dotted").is_some();
        let url_or_path = spans.name("url_or_path").is_some();
        let abbrev = spans.name("abbreviation").is_some();
        if abbrev
            && span.as_str().eq_ignore_ascii_case("no.")
            && !text[span.end()..]
                .trim_start_matches([' ', '\u{a0}', '\u{202f}'])
                .chars()
                .next()
                .is_some_and(char::is_numeric)
        {
            return None;
        }
        let kind = if abbrev || dotted && dotted_abbreviation(span.as_str()) {
            Kind::Abbreviation
        } else {
            Kind::Opaque
        };
        let end = if url_or_path {
            span.start() + trim_url_or_path_punctuation(span.as_str())
        } else if kind == Kind::Opaque && dotted && span.as_str().ends_with('.') {
            // Ordinary filenames and bare domains exclude the adjacent sentence
            // stop. Abbreviations include it.
            span.end() - 1
        } else {
            span.end()
        };
        (end > span.start()).then_some((span.start()..end, kind))
    })
}

fn units<'a>(pieces: &'a [Piece<'_>], light: bool) -> Vec<Unit<'a>> {
    let mut units = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Prose(text) => {
                let mut start = 0;
                for (range, kind) in special_units(text) {
                    push_plain(&mut units, &text[start..range.start], light);
                    start = range.end;
                    units.push(Unit {
                        kind,
                        text: &text[range],
                    });
                }
                push_plain(&mut units, &text[start..], light);
            }
            Piece::Literal(text) => units.push(Unit {
                kind: Kind::Literal,
                text,
            }),
            Piece::Layout(layout) => units.push(Unit {
                kind: Kind::Layout(*layout),
                text: layout.text(),
            }),
        }
    }
    units
}

fn dotted_abbreviation(text: &str) -> bool {
    let Some(stem) = text.strip_suffix('.') else {
        return false;
    };
    let lower = text.to_lowercase();
    matches!(
        lower.as_str(),
        "e.g."
            | "i.e."
            | "p.ex."
            | "a.m."
            | "p.m."
            | "z.b."
            | "d.h."
            | "u.a."
            | "p.ej."
            | "т.е."
            | "т.д."
    ) || stem
        .split('.')
        .all(|part| part.len() == 1 && part.as_bytes()[0].is_ascii_uppercase())
}

fn boundary(left: Option<char>, right: Option<char>) -> bool {
    [left, right].into_iter().flatten().any(char::is_whitespace)
}

fn spacing<'a>(
    left: Option<Unit<'_>>,
    space: &'a str,
    right: Option<Unit<'_>>,
    language: Language,
    options: &TextOptions,
) -> &'a str {
    let (Some(left), Some(right)) = (left, right) else {
        return space;
    };
    if right.kind == Kind::Layout(Layout::PeriodLine) {
        return "";
    }
    if boundary(left.last(), right.first()) {
        return space;
    }
    let lmark = left.mark();
    let rmark = right.mark();
    // The voice pass removed the command's adjacent ASR padding. Restore
    // only the spaces appropriate for each side of a generated delimiter.
    if left.kind == Kind::Layout(Layout::OpenQuote)
        || right.kind == Kind::Layout(Layout::CloseQuote)
    {
        return if options.typographic_spaces {
            "\u{202f}"
        } else {
            ""
        };
    }
    if matches!(
        left.kind,
        Kind::Layout(Layout::OpenParen | Layout::OpenQuoteEn)
    ) || matches!(
        right.kind,
        Kind::Layout(Layout::CloseParen | Layout::CloseQuoteEn)
    ) {
        return "";
    }
    if matches!(
        right.kind,
        Kind::Layout(Layout::OpenQuote | Layout::OpenQuoteEn | Layout::OpenParen)
    ) && !left
        .last()
        .is_some_and(|c| matches!(c, '(' | '[' | '{' | '«' | '"' | '\'' | '’' | 'ʼ'))
        || matches!(
            left.kind,
            Kind::Layout(Layout::CloseQuote | Layout::CloseQuoteEn | Layout::CloseParen)
        ) && !right
            .first()
            .is_some_and(|c| is_punctuation(c) || matches!(c, ')' | ']' | '}' | '»' | '"' | '…'))
    {
        return " ";
    }
    // Leave expressive clusters and spaced ellipses alone. In particular,
    // inserting a French space inside `?!` would change the cluster.
    if lmark.is_some_and(|c| matches!(c, '.' | ',' | '!' | '?' | '…' | '؟' | '！' | '？'))
        && rmark.is_some_and(|c| matches!(c, '.' | ',' | '!' | '?' | '…' | '؟' | '！' | '？'))
    {
        return space;
    }
    if options.typographic_spaces {
        if language == Language::French {
            // France (Imprimerie nationale convention): a full NBSP before
            // the colon, a narrow NBSP before ;!? and inside guillemets.
            match rmark {
                Some(':') => return "\u{a0}",
                Some(';' | '!' | '?' | '»') => return "\u{202f}",
                _ if lmark == Some('«') => return "\u{202f}",
                _ => {}
            }
        }
        if rmark.is_some_and(is_punctuation) {
            return "";
        }
    }
    if options.light_punctuation {
        if rmark == Some('.') && !space.is_empty() {
            return "";
        }
        if language.uses_word_spaces()
            && space.is_empty()
            && lmark.is_some_and(is_punctuation)
            && right
                .first()
                .is_some_and(|c| c.is_alphabetic() || matches!(c, '¿' | '¡'))
        {
            return " ";
        }
    }
    if options.typographic_spaces && space.bytes().all(|b| b == b' ') && !space.is_empty() {
        return " ";
    }
    space
}

fn is_non_latin_sentence_end(text: &str) -> bool {
    matches!(text, "。" | "！" | "？" | "।" | "॥" | "؟" | "۔" | ";")
}

fn is_punctuation(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '!' | '?' | '،' | '؛' | '؟' | '۔' | '।' | '॥' | ';'
    )
}

fn literal_rearms_sentence_case(text: &str, language: Language) -> bool {
    if text.ends_with('\n') {
        return true;
    }
    let trimmed = text.trim_end_matches([' ', '\t', '\u{a0}', '\u{202f}']);
    if trimmed.ends_with("..") {
        return false;
    }
    trimmed.ends_with(['.', '!', '?', '。', '！', '？', '।', '॥', '؟', '۔', ';'])
        || (language == Language::Greek && trimmed.ends_with(';'))
}

fn ellipsis(units: &[Unit<'_>], index: usize) -> bool {
    let left = units[..index].last().and_then(|u| {
        if u.kind == Kind::Space {
            units.get(index.checked_sub(2)?)
        } else {
            Some(u)
        }
    });
    let right = units.get(index + 1).and_then(|u| {
        if u.kind == Kind::Space {
            units.get(index + 2)
        } else {
            Some(u)
        }
    });
    [left, right]
        .into_iter()
        .flatten()
        .any(|u| matches!(u.mark(), Some('.' | '…')))
}

fn write_unit(
    out: &mut String,
    unit: Unit<'_>,
    pending: &mut bool,
    sentence_case: bool,
    language: Language,
) {
    if *pending && sentence_case && matches!(unit.kind, Kind::Plain | Kind::Abbreviation) {
        if let Some((i, c)) = unit.text.char_indices().find(|(_, c)| c.is_alphabetic()) {
            *pending = false;
            out.push_str(&unit.text[..i]);
            let rest = &unit.text[i + c.len_utf8()..];
            if language == Language::Turkish && c == 'i' && !rest.starts_with('\u{0307}') {
                out.push('İ');
            } else {
                out.extend(c.to_uppercase());
            }
            out.push_str(rest);
            return;
        }
    } else if matches!(unit.kind, Kind::Literal | Kind::Opaque) {
        // The unit already supplies sentence content; do not capitalize the
        // next word merely because the leading token was protected.
        if unit.text.chars().any(char::is_alphanumeric) {
            *pending = false;
        }
    }
    out.push_str(unit.text);
}

pub(super) fn format(pieces: &[Piece<'_>], rules: &TextRules, capacity: usize) -> String {
    let units = units(pieces, rules.options.light_punctuation);
    let mut output = String::with_capacity(capacity);
    let mut previous = None;
    let mut pending = true;
    let mut consecutive_newlines = 0usize;
    for (i, &unit) in units.iter().enumerate() {
        if unit.kind == Kind::Space {
            output.push_str(spacing(
                previous,
                unit.text,
                units.get(i + 1).copied(),
                rules.language,
                &rules.options,
            ));
        } else {
            if previous.is_none_or(|u: Unit<'_>| u.kind != Kind::Space) {
                output.push_str(spacing(
                    previous,
                    "",
                    Some(unit),
                    rules.language,
                    &rules.options,
                ));
            }
            write_unit(
                &mut output,
                unit,
                &mut pending,
                rules.options.sentence_case,
                rules.language,
            );
            if unit.kind == Kind::Plain && unit.text == "\n" {
                consecutive_newlines += 1;
                if consecutive_newlines >= 2 {
                    pending = true;
                }
            } else {
                consecutive_newlines = 0;
            }
            if matches!(unit.kind, Kind::Layout(layout) if layout.is_break())
                || (unit.kind == Kind::Literal
                    && literal_rearms_sentence_case(unit.text, rules.language))
                || matches!(unit.mark(), Some('!' | '?'))
                || (rules.language == Language::Greek
                    && matches!(unit.mark(), Some(';' | '\u{037e}')))
                || (unit.mark() == Some('.') && !ellipsis(&units, i))
                || (unit.kind == Kind::Plain && is_non_latin_sentence_end(unit.text))
            {
                pending = true;
            }
        }
        previous = Some(unit);
    }
    output
}
