//! Matching and validation share exactly the same keys. Offsets always refer
//! to the original admitted UTF-8, not to a normalized copy of the dictation.

use super::{
    Expression, LexiconEntry, Piece, RenderProfile, TextRules, lf,
    prose::{Kind, special_units},
};
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use serde::Serialize;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    ops::Range,
    sync::{Arc, LazyLock, Mutex},
};
use unicase::UniCase;
use unicode_segmentation::UnicodeSegmentation;

pub const MAX_LEXICON_ENTRIES: usize = 500;
pub const MAX_EXPRESSIONS: usize = 200;
pub const MAX_MATCH_CHARS: usize = 200;
pub const MAX_LEXICON_WRITTEN_CHARS: usize = 500;
pub const MAX_EXPRESSION_TEXT_CHARS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleKind {
    Lexicon,
    Expression,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleRef {
    pub kind: RuleKind,
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleConflictReason {
    EmptyMatch,
    EmptyReplacement,
    NoMatchableWords,
    MultilineMatch,
    DuplicateHeard,
    DuplicateTrigger,
    TriggerShadowsHeard,
    /// `rule` is the shorter trigger; `related` contains it at word boundaries.
    TriggerOverlap,
    /// Total entries exceed `MAX_LEXICON_ENTRIES` or `MAX_EXPRESSIONS`.
    TooManyRules,
    /// One of the rule fields exceeds its maximum character length.
    FieldTooLong,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleConflict {
    pub reason: RuleConflictReason,
    pub rule: RuleRef,
    pub related: Option<RuleRef>,
}

fn line_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

// Word-internal apostrophes remain part of a whole word; straight, curly
// and modifier-letter forms are interchangeable. Other punctuation separates
// expression words, including punctuation UAX #29 might otherwise join (a.b).
static EXPRESSION_PUNCTUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{P}&&[^'’ʼ]]+").expect("static punctuation regex"));

struct Token {
    span: Range<usize>,
    key: String,
    word: bool,
}

fn tokenize(text: &str, kind: RuleKind) -> Vec<Token> {
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    let mut tokens: Vec<Token> = Vec::new();
    let mut scan = |base, slice: &str| {
        for (i, part) in slice.split_word_bound_indices() {
            let start = base + i;
            let end = start + part.len();
            let word = part.chars().any(|c| c.is_alphanumeric() && c != 'ʼ');
            let key = if part.chars().all(char::is_whitespace) && !part.contains(line_break) {
                if kind == RuleKind::Expression {
                    continue;
                }
                if let Some(last) = tokens
                    .last_mut()
                    .filter(|t| t.key == " " && t.span.end == start)
                {
                    last.span.end = end;
                    continue;
                }
                " ".into()
            } else if !word && kind == RuleKind::Expression && part.chars().all(is_apostrophe) {
                // Treat standalone quotation marks like other punctuation.
                continue;
            } else if part.is_ascii() {
                part.to_ascii_lowercase()
            } else {
                let part = part.replace(['’', 'ʼ'], "'");
                let folded = UniCase::new(nfc.normalize(&part)).to_folded_case();
                nfc.normalize(&folded).into_owned()
            };
            tokens.push(Token {
                span: start..end,
                key,
                word,
            });
        }
    };
    if kind == RuleKind::Expression {
        let mut start = 0;
        for m in EXPRESSION_PUNCTUATION.find_iter(text) {
            scan(start, &text[start..m.start()]);
            start = m.end();
        }
        scan(start, &text[start..]);
    } else {
        scan(0, text);
    }
    tokens
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '’' | 'ʼ')
}

fn match_key(text: &str, kind: RuleKind) -> Result<Vec<String>, RuleConflictReason> {
    if text.trim().is_empty() {
        return Err(RuleConflictReason::EmptyMatch);
    }
    if text.contains(line_break) {
        return Err(RuleConflictReason::MultilineMatch);
    }
    let tokens = tokenize(text.trim(), kind);
    if !tokens.iter().any(|t| t.word) {
        return Err(RuleConflictReason::NoMatchableWords);
    }
    Ok(tokens.into_iter().map(|t| t.key).collect())
}

/// URLs, e-mail addresses, paths, code, amounts… of the admitted text, in order.
struct Opaque(Vec<Range<usize>>);

impl Opaque {
    fn of(admitted: &str) -> Self {
        Self(
            special_units(admitted)
                .filter(|(_, kind)| *kind == Kind::Opaque)
                .map(|(range, _)| range)
                .collect(),
        )
    }

    /// A rule may replace a whole opaque span ("sambler.com") or contain it
    /// ("modèle 2"), but never rewrite a part of one ("dev" in a URL).
    fn is_cut_by(&self, range: &Range<usize>) -> bool {
        self.0[self.0.partition_point(|span| span.end <= range.start)..]
            .iter()
            .take_while(|span| span.start < range.end)
            .any(|span| span.start < range.start || span.end > range.end)
    }
}

#[derive(Default)]
struct CompiledMatcher {
    by_first: BTreeMap<String, Vec<CompiledPattern>>,
}

struct CompiledPattern {
    rest: Vec<String>,
    literal: String,
}

impl CompiledMatcher {
    fn is_empty(&self) -> bool {
        self.by_first.is_empty()
    }

    fn add(&mut self, name: &str, literal: &str, kind: RuleKind) {
        if literal.trim().is_empty() {
            return;
        }
        if let Ok(key) = match_key(name, kind) {
            let mut key = key.into_iter();
            if let Some(first) = key.next() {
                let literal = if kind == RuleKind::Expression {
                    lf(literal).into_owned()
                } else {
                    literal.to_owned()
                };
                self.by_first
                    .entry(first)
                    .or_default()
                    .push(CompiledPattern {
                        rest: key.collect(),
                        literal,
                    });
            }
        }
    }

    /// `text` starts at `base` in the admitted text that `opaque` refers to.
    fn apply<'a>(
        &self,
        text: &'a str,
        base: usize,
        opaque: &Opaque,
        kind: RuleKind,
        out: &mut Vec<Piece<'a>>,
    ) {
        if text.is_empty() {
            return;
        }
        if self.by_first.is_empty() {
            out.push(Piece::Prose(text));
            return;
        }
        let tokens = tokenize(text, kind);
        let mut copied = 0;
        let mut i = 0;
        while let Some(token) = tokens.get(i) {
            let mut best: Option<(usize, &str)> = None;
            if let Some(patterns) = self.by_first.get(&token.key) {
                for pattern in patterns {
                    let n = pattern.rest.len();
                    // Keep configuration order for equal-length conflicts.
                    if best.is_none_or(|(len, _)| n > len)
                        && tokens.get(i + 1..i + 1 + n).is_some_and(|next| {
                            next.iter().zip(&pattern.rest).all(|(t, k)| t.key == *k)
                        })
                        && !opaque
                            .is_cut_by(&(base + token.span.start..base + tokens[i + n].span.end))
                    {
                        best = Some((n, pattern.literal.as_str()));
                    }
                }
            }
            if let Some((n, literal)) = best {
                if kind == RuleKind::Expression && i == 0 && n + 1 == tokens.len() {
                    // A standalone trigger is a command to insert precisely
                    // the payload, not also its ASR-generated terminal stop.
                    // Explicit line breaks and non-punctuation symbols remain
                    // tokens, so this cannot swallow them.
                    out.push(Piece::Literal(Cow::Owned(literal.to_owned())));
                    return;
                }
                if copied < token.span.start {
                    out.push(Piece::Prose(&text[copied..token.span.start]));
                }
                copied = tokens[i + n].span.end;
                i += n + 1;
                out.push(Piece::Literal(Cow::Owned(literal.to_owned())));
            } else {
                i += 1;
            }
        }
        if copied < text.len() {
            out.push(Piece::Prose(&text[copied..]));
        }
    }
}

struct CompiledRules {
    lexicon: CompiledMatcher,
    expressions: CompiledMatcher,
}

struct CacheEntry {
    natural: bool,
    lexicon: Vec<LexiconEntry>,
    expressions: Vec<Expression>,
    compiled: Arc<CompiledRules>,
}

// Keep two slots (e.g. Natural + Faithful) so repeated renders, Settings
// previews and multi-segment file transcriptions do not recompile all rules.
static COMPILED_CACHE: LazyLock<Mutex<Vec<CacheEntry>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn compile_or_cached(rules: &TextRules) -> Arc<CompiledRules> {
    let natural = rules.profile == RenderProfile::Natural;
    if let Ok(cache) = COMPILED_CACHE.lock()
        && let Some(hit) = cache.iter().find(|entry| {
            entry.natural == natural
                && entry.lexicon == rules.lexicon
                && entry.expressions == rules.expressions
        })
    {
        return hit.compiled.clone();
    }
    let mut lexicon = CompiledMatcher::default();
    for entry in &rules.lexicon {
        if entry.enabled && (natural || entry.apply_in_faithful) {
            lexicon.add(&entry.heard, &entry.written, RuleKind::Lexicon);
        }
    }
    let mut expressions = CompiledMatcher::default();
    if natural {
        for expression in rules.expressions.iter().filter(|e| e.enabled) {
            expressions.add(&expression.trigger, &expression.text, RuleKind::Expression);
        }
    }
    let compiled = Arc::new(CompiledRules {
        lexicon,
        expressions,
    });
    if let Ok(mut cache) = COMPILED_CACHE.lock() {
        if cache.len() >= 2 {
            cache.remove(0);
        }
        cache.push(CacheEntry {
            natural,
            lexicon: rules.lexicon.clone(),
            expressions: rules.expressions.clone(),
            compiled: compiled.clone(),
        });
    }
    compiled
}

pub(super) fn substitute<'a>(admitted: &'a str, rules: &'a TextRules) -> Vec<Piece<'a>> {
    if rules.lexicon.is_empty() && rules.expressions.is_empty() {
        return if admitted.is_empty() {
            Vec::new()
        } else {
            vec![Piece::Prose(admitted)]
        };
    }
    let compiled = compile_or_cached(rules);
    let opaque = Opaque::of(admitted);
    let mut output = Vec::new();
    if compiled.expressions.is_empty() {
        compiled
            .lexicon
            .apply(admitted, 0, &opaque, RuleKind::Lexicon, &mut output);
        return output;
    }
    let mut expanded = Vec::new();
    compiled
        .expressions
        .apply(admitted, 0, &opaque, RuleKind::Expression, &mut expanded);
    for piece in expanded {
        match piece {
            Piece::Prose(text) => {
                // Every Prose slice is borrowed directly from admitted.
                let base = text.as_ptr().addr() - admitted.as_ptr().addr();
                compiled
                    .lexicon
                    .apply(text, base, &opaque, RuleKind::Lexicon, &mut output);
            }
            literal => output.push(literal),
        }
    }
    output
}

struct Checked<'a> {
    rule: RuleRef,
    source: &'a str,
    key: Vec<String>,
    usable: bool,
}

fn exceeds_chars(text: &str, max: usize) -> bool {
    text.chars().nth(max).is_some()
}

/// `None` for a disabled rule: only its field lengths matter, since it is
/// stored and may be enabled later.
fn check<'a>(
    kind: RuleKind,
    id: &str,
    enabled: bool,
    source: &'a str,
    literal: &str,
    max_literal_chars: usize,
    conflicts: &mut Vec<RuleConflict>,
) -> Option<Checked<'a>> {
    let rule = RuleRef {
        kind,
        id: id.into(),
    };
    if exceeds_chars(id, MAX_MATCH_CHARS)
        || exceeds_chars(source, MAX_MATCH_CHARS)
        || exceeds_chars(literal, max_literal_chars)
    {
        conflicts.push(RuleConflict {
            reason: RuleConflictReason::FieldTooLong,
            rule: rule.clone(),
            related: None,
        });
    }
    if !enabled {
        return None;
    }
    let key = match_key(source, kind);
    let usable = !literal.trim().is_empty();
    for reason in key
        .as_ref()
        .err()
        .copied()
        .into_iter()
        .chain((!usable).then_some(RuleConflictReason::EmptyReplacement))
    {
        conflicts.push(RuleConflict {
            reason,
            rule: rule.clone(),
            related: None,
        });
    }
    key.ok().map(|key| Checked {
        rule,
        source,
        key,
        usable,
    })
}

fn pair(
    conflicts: &mut Vec<RuleConflict>,
    reason: RuleConflictReason,
    rule: &Checked<'_>,
    related: &Checked<'_>,
) {
    conflicts.push(RuleConflict {
        reason,
        rule: rule.rule.clone(),
        related: Some(related.rule.clone()),
    });
}

/// Diagnose enabled personal rules using the same keys as rendering, enforcing
/// size limits on rule counts and field lengths. Disabled entries are ignored
/// for semantic conflicts, but still count towards both limits. For invalid
/// sets, rendering skips unusable rules and resolves competing matches
/// left-to-right, longest first, then settings order.
pub fn validate_rules(lexicon: &[LexiconEntry], expressions: &[Expression]) -> Vec<RuleConflict> {
    use RuleConflictReason as Reason;

    let mut conflicts = Vec::new();
    if lexicon.len() > MAX_LEXICON_ENTRIES {
        conflicts.push(RuleConflict {
            reason: Reason::TooManyRules,
            rule: RuleRef {
                kind: RuleKind::Lexicon,
                id: lexicon[MAX_LEXICON_ENTRIES].id.clone(),
            },
            related: None,
        });
    }
    if expressions.len() > MAX_EXPRESSIONS {
        conflicts.push(RuleConflict {
            reason: Reason::TooManyRules,
            rule: RuleRef {
                kind: RuleKind::Expression,
                id: expressions[MAX_EXPRESSIONS].id.clone(),
            },
            related: None,
        });
    }
    let lexicon = &lexicon[..lexicon.len().min(MAX_LEXICON_ENTRIES)];
    let expressions = &expressions[..expressions.len().min(MAX_EXPRESSIONS)];

    let heard: Vec<_> = lexicon
        .iter()
        .filter_map(|e| {
            check(
                RuleKind::Lexicon,
                &e.id,
                e.enabled,
                &e.heard,
                &e.written,
                MAX_LEXICON_WRITTEN_CHARS,
                &mut conflicts,
            )
        })
        .collect();
    let triggers: Vec<_> = expressions
        .iter()
        .filter_map(|e| {
            check(
                RuleKind::Expression,
                &e.id,
                e.enabled,
                &e.trigger,
                &e.text,
                MAX_EXPRESSION_TEXT_CHARS,
                &mut conflicts,
            )
        })
        .collect();
    for (i, a) in heard.iter().enumerate() {
        for b in &heard[i + 1..] {
            if a.key == b.key {
                pair(&mut conflicts, Reason::DuplicateHeard, a, b);
            }
        }
        if !triggers.is_empty()
            && let Ok(key) = match_key(a.source, RuleKind::Expression)
        {
            for trigger in triggers
                .iter()
                .filter(|t| t.usable && key.windows(t.key.len()).any(|w| w == t.key))
            {
                pair(&mut conflicts, Reason::TriggerShadowsHeard, trigger, a);
            }
        }
    }
    for (i, a) in triggers.iter().enumerate() {
        for b in &triggers[i + 1..] {
            if a.key == b.key {
                pair(&mut conflicts, Reason::DuplicateTrigger, a, b);
            } else {
                let (short, long) = if a.key.len() < b.key.len() {
                    (a, b)
                } else {
                    (b, a)
                };
                if long.key.windows(short.key.len()).any(|w| w == short.key) {
                    pair(&mut conflicts, Reason::TriggerOverlap, short, long);
                }
            }
        }
    }
    conflicts
}
