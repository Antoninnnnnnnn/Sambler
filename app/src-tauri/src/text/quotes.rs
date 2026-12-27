//! French guillemets for straight double quotes (`"…"`) and curly English
//! quotes (`“…”`) that Rambler writes itself. Conservative and per-paragraph:
//! skips protected spans (backticks, fenced code, URLs, quoted paths) and inch
//! measurements (`27"`), avoids CLI/code strings (`-m "..."`, `= "..."`, `";`),
//! and leaves any paragraph with unpaired straight quotes untouched without
//! aborting conversion in other paragraphs. Spaces inside « » are added
//! afterwards by the prose formatter (narrow no-break spaces).

use super::prose::{self, Kind};
use std::ops::Range;

struct Replacement {
    open_start: usize,
    open_len: usize,
    close_start: usize,
    close_len: usize,
}

/// Returns the converted text, or `None` to keep the input unchanged.
pub(super) fn french_guillemets(text: &str) -> Option<String> {
    if !text.contains('"') && !text.contains('“') {
        return None;
    }
    let protected: Vec<Range<usize>> = prose::special_units(text)
        .filter(|&(_, kind)| kind == Kind::Opaque)
        .map(|(range, _)| range)
        .collect();
    let in_protected = |pos: usize| {
        protected
            .get(protected.partition_point(|p| p.end <= pos))
            .is_some_and(|p| p.start <= pos && pos < p.end)
    };

    let mut replacements = Vec::new();
    for para in paragraph_ranges(text) {
        collect_straight_in_paragraph(text, para.clone(), &in_protected, &mut replacements);
        collect_curly_in_paragraph(text, para, &in_protected, &mut replacements);
    }
    if replacements.is_empty() {
        return None;
    }
    replacements.sort_unstable_by_key(|r| r.open_start);

    // Filter out any nested/overlapping replacement ranges conservatively.
    let mut out = String::with_capacity(text.len() + replacements.len() * 4);
    let mut last = 0;
    let mut changed = false;
    for rep in replacements {
        if rep.open_start < last {
            continue;
        }
        let inner = &text[rep.open_start + rep.open_len..rep.close_start];
        out.push_str(&text[last..rep.open_start]);
        out.push('«');
        // Drop ASCII spaces hugging the quotes; the formatter adds the
        // French narrow no-break spaces.
        out.push_str(inner.trim_matches(' '));
        out.push('»');
        last = rep.close_start + rep.close_len;
        changed = true;
    }
    if !changed {
        return None;
    }
    out.push_str(&text[last..]);
    Some(out)
}

fn paragraph_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut cursor = 0;
    while let Some(pos) = text[cursor..].find("\n\n") {
        let sep = cursor + pos;
        if start < sep {
            ranges.push(start..sep);
        }
        let mut next = sep + 2;
        while text.as_bytes().get(next) == Some(&b'\n') {
            next += 1;
        }
        start = next;
        cursor = next;
    }
    if start < text.len() {
        ranges.push(start..text.len());
    }
    ranges
}

fn is_escaped(text: &str, pos: usize) -> bool {
    let backslashes = text[..pos]
        .bytes()
        .rev()
        .take_while(|&b| b == b'\\')
        .count();
    backslashes % 2 == 1
}

/// True when `"` immediately follows a digit with no currently open quote
/// (e.g. `un écran de 27"`), so it is an inch measurement rather than a quote.
fn is_inch_mark(text: &str, pos: usize) -> bool {
    let prev = text[..pos].chars().next_back();
    let next = text[pos + 1..].chars().next();
    prev.is_some_and(|c| c.is_ascii_digit()) && !next.is_some_and(|c| c.is_alphanumeric())
}

fn collect_straight_in_paragraph(
    text: &str,
    para: Range<usize>,
    in_protected: &impl Fn(usize) -> bool,
    out: &mut Vec<Replacement>,
) {
    let slice = &text[para.clone()];
    let mut quotes = Vec::new();
    let mut is_open = false;
    for (rel, _) in slice.match_indices('"') {
        let pos = para.start + rel;
        if in_protected(pos) || is_escaped(text, pos) {
            continue;
        }
        if !is_open && is_inch_mark(text, pos) {
            continue;
        }
        is_open = !is_open;
        quotes.push(pos);
    }
    if quotes.is_empty() || !quotes.len().is_multiple_of(2) {
        return;
    }
    for &[open, close] in quotes.as_chunks::<2>().0 {
        let inner = &text[open + 1..close];
        if prose_quote(text, open, close, 1, inner) {
            out.push(Replacement {
                open_start: open,
                open_len: 1,
                close_start: close,
                close_len: 1,
            });
        }
    }
}

fn collect_curly_in_paragraph(
    text: &str,
    para: Range<usize>,
    in_protected: &impl Fn(usize) -> bool,
    out: &mut Vec<Replacement>,
) {
    let slice = &text[para.clone()];
    let mut open_pos: Option<usize> = None;
    for (rel, ch) in slice.char_indices() {
        let pos = para.start + rel;
        if in_protected(pos) {
            continue;
        }
        match ch {
            '“' => {
                // Only accept non-nested pairs; an unclosed “ resets cleanly.
                open_pos = Some(pos);
            }
            '”' => {
                if let Some(open) = open_pos.take() {
                    let open_len = '“'.len_utf8();
                    let close_len = '”'.len_utf8();
                    let inner = &text[open + open_len..pos];
                    if prose_quote(text, open, pos, close_len, inner) {
                        out.push(Replacement {
                            open_start: open,
                            open_len,
                            close_start: pos,
                            close_len,
                        });
                    }
                }
            }
            '\n' | '\r' => {
                open_pos = None;
            }
            _ => {}
        }
    }
}

fn ends_with_cli_flag(before_raw: &str) -> bool {
    let trimmed = before_raw.trim_end_matches([' ', '\t']);
    // Require whitespace between the CLI flag and the opening quote.
    if trimmed.len() == before_raw.len() {
        return false;
    }
    let Some(token) = trimmed.rsplit(|c: char| c.is_whitespace()).next() else {
        return false;
    };
    if let Some(long) = token.strip_prefix("--") {
        long.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && long
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    } else if let Some(short) = token.strip_prefix('-') {
        short.len() == 1 && short.as_bytes()[0].is_ascii_alphabetic()
    } else {
        false
    }
}

/// A pair is ordinary quoted prose: not code (`key="v"`, `x = "v"`, `f("x")`,
/// `{"a"}`, `"v";`), not a CLI option (`-m "msg"`, `--title "x"`), not a quoted
/// path or URL, not a measurement (`5"`), and on one line.
fn prose_quote(text: &str, open: usize, close: usize, close_len: usize, inner: &str) -> bool {
    let before_raw = &text[..open];
    let before = before_raw.chars().next_back();
    let after = text[close + close_len..].chars().next();
    if before
        .is_some_and(|c| c.is_alphanumeric() || matches!(c, '=' | '(' | '[' | '{' | ':' | '\\'))
    {
        return false;
    }
    if after.is_some_and(|c| c.is_alphanumeric() || matches!(c, '=' | ')' | ']' | '}' | ':' | ';'))
    {
        return false;
    }
    let before_trimmed = before_raw.trim_end_matches([' ', '\t']);
    if before_trimmed.ends_with('=') || ends_with_cli_flag(before_raw) {
        return false;
    }
    let trimmed = inner.trim();
    if trimmed.is_empty() || inner.contains(['\r', '\n']) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let path_or_url = lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.starts_with('/')
        || lower.starts_with("\\\\")
        || lower.starts_with("~/")
        || lower.starts_with("./")
        || lower.starts_with("../")
        || (lower.len() > 2
            && lower.as_bytes()[1] == b':'
            && matches!(lower.as_bytes()[2], b'\\' | b'/'));
    let code = trimmed.contains(['{', '}', ';', '=', '<', '>']) && !trimmed.contains(' ');
    !path_or_url && !code
}

#[cfg(test)]
mod tests {
    use super::french_guillemets as g;

    #[test]
    fn pairs_left_to_right() {
        assert_eq!(
            g("Il a dit \"Parfait\".").as_deref(),
            Some("Il a dit «Parfait».")
        );
        assert_eq!(g("\"Un\" et \"deux\"").as_deref(), Some("«Un» et «deux»"));
        assert_eq!(
            g("Il a dit \" oui \" hier").as_deref(),
            Some("Il a dit «oui» hier")
        );
    }

    #[test]
    fn leaves_unpaired_code_paths_and_urls() {
        assert_eq!(g("un seul \" guillemet"), None);
        assert_eq!(g("trois \"a\" \"b"), None);
        assert_eq!(g("le fichier \"C:\\Users\\x.txt\""), None);
        assert_eq!(g("le lien \"https://exemple.fr\""), None);
        assert_eq!(g("mets name=\"valeur\""), None);
        assert_eq!(g("appelle f(\"x\")"), None);
        assert_eq!(g("un écran de 27\" et 32\""), None);
        assert_eq!(g("voir `say \"hi\"`"), None);
        assert_eq!(g("déjà « bien »"), None);
    }

    #[test]
    fn skips_protected_spans_inches_and_cli_and_pairs_per_paragraph() {
        // Backticks do not abort conversion elsewhere in the text.
        assert_eq!(
            g("Voir `say \"hi\"` et il a dit \"Parfait\".").as_deref(),
            Some("Voir `say \"hi\"` et il a dit «Parfait».")
        );
        // Inch measurements do not break parity for real prose quotes.
        assert_eq!(
            g("Un écran de 27\" noté \"Parfait\".").as_deref(),
            Some("Un écran de 27\" noté «Parfait».")
        );
        assert_eq!(g("Il a dit \"27\".").as_deref(), Some("Il a dit «27»."));
        // Unpaired quote in paragraph 1 does not break paragraph 2.
        assert_eq!(
            g("Un \" seul\n\nIl a dit \"oui\".").as_deref(),
            Some("Un \" seul\n\nIl a dit «oui».")
        );
        // CLI flags, spaced assignments and code statements are left alone.
        assert_eq!(g("git commit -m \"fix bug\""), None);
        assert_eq!(g("sambler --title \"test\""), None);
        assert_eq!(g("let x = \"bonjour\""), None);
        assert_eq!(g("return \"ok\";"), None);
        // Bullet list dash followed by a quote is still prose.
        assert_eq!(g("- \"Citation\"").as_deref(), Some("- «Citation»"));
        // Curly English quotes convert cleanly in French mode.
        assert_eq!(
            g("Il a dit “parfait”.").as_deref(),
            Some("Il a dit «parfait».")
        );
        assert_eq!(
            g("Voir `“code”` et “oui”.").as_deref(),
            Some("Voir `“code”` et «oui».")
        );
    }
}
