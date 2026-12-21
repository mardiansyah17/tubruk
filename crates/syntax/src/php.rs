//! Extra PHP highlighting that can't be written as a query, to match VS Code's PHP
//! TextMate grammar: phpdoc in comments, regex in strings (`'/../'`, `"/../"`), SQL in strings
//! (`'SELECT ..'`, see `sql`), decimal points, and punctuation context (`meta.function-call`,
//! `string`) for nested theme selectors.

use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::Node;

use crate::{phpdoc, sql};

type Spans = Vec<(Range<usize>, &'static str)>;

/// Scopes `pieces` may return besides phpdoc's (for the theme style table).
pub(crate) const SCOPES: &[&str] = &[REGEX, BEGIN, END, ESCAPE, OPERATOR, CLASS, CLASS_PUNCT, REPEAT, REPEAT_PUNCT, DECIMAL];

const REGEX: &str = "string.regexp";
const BEGIN: &str = "string.regexp punctuation.definition.string.begin";
const END: &str = "string.regexp punctuation.definition.string.end";
const ESCAPE: &str = "string.regexp constant.character.escape";
const OPERATOR: &str = "string.regexp keyword.operator.regexp";
const CLASS: &str = "string.regexp.character-class";
const CLASS_PUNCT: &str = "string.regexp.character-class punctuation.definition.character-class";
const REPEAT: &str = "string.regexp.arbitrary-repetition";
const REPEAT_PUNCT: &str = "string.regexp.arbitrary-repetition punctuation.definition.arbitrary-repetition";
const DECIMAL: &str = "constant.numeric punctuation.separator.decimal.period";

/// Scoped pieces inside `node` captured as `scope` (offsets relative to the start of the
/// node), along with the relative ranges where these pieces replace the other captures (regex; interpolations
/// in double-quoted strings keep their own captures).
pub(crate) fn pieces(node: Node, scope: &str, text: impl FnOnce() -> String) -> Option<(Spans, Vec<Range<usize>>)> {
    match (node.kind(), scope) {
        ("comment", "comment") => Some((phpdoc::spans(&text()), Vec::new())),
        ("string", "string") => {
            let text = text();
            if let Some(spans) = sql::spans(&text, &[]) {
                return Some((spans, Vec::new()));
            }
            regex(&text, &[]).map(|s| (s, std::iter::once(0..text.len()).collect()))
        }
        ("encapsed_string", "string") => {
            let text = text();
            let mut cursor = node.walk();
            let children: Vec<_> = node
                .children(&mut cursor)
                .filter(|c| !matches!(c.kind(), "\"" | "string_content"))
                .map(|c| (c.kind() == "escape_sequence", c.start_byte() - node.start_byte()..c.end_byte() - node.start_byte()))
                .collect();
            // SQL: string escapes are skipped too (their color comes from the PHP capture), like VS Code.
            let all: Vec<_> = children.iter().map(|(_, r)| r.clone()).collect();
            if let Some(spans) = sql::spans(&text, &all) {
                return Some((spans, Vec::new()));
            }
            let holes: Vec<_> = children.into_iter().filter(|(escape, _)| !escape).map(|(_, r)| r).collect();
            let spans = regex(&text, &holes)?;
            // The part between interpolations.
            let mut gaps = Vec::new();
            let mut at = 0;
            for h in holes.iter().chain([&(text.len()..text.len())]) {
                if at < h.start {
                    gaps.push(at..h.start);
                }
                at = h.end;
            }
            Some((spans, gaps))
        }
        ("float", _) => text().find('.').map(|i| (vec![(i..i + 1, DECIMAL)], Vec::new())),
        _ => None,
    }
}

/// Single-quoted regex escape starting at `i` (`\` at `b[i]`), like `single_quote_regex_escape`.
fn single_escape(b: &[u8], i: usize) -> usize {
    match (b.get(i + 1), b.get(i + 2), b.get(i + 3)) {
        (Some(b'\\'), Some(b'\\'), Some(b'\\' | b'\'')) => 4,
        (Some(b'\\'), Some(b'\\'), _) => 3,
        (Some(b'\\'), Some(c), _) if *c != b'\'' => 3,
        _ => 2,
    }
}

/// Double-quoted string escape starting at `i` (`\"`, `\101`, `\x41`, `\u{41}`, `\n`), like
/// `interpolation_double_quoted`; its length.
fn string_escape(b: &[u8], i: usize) -> Option<usize> {
    let run = |from: usize, max: usize, ok: fn(&u8) -> bool| b.get(from..).map_or(0, |s| s.iter().take(max).take_while(|c| ok(c)).count());
    if b[i] != b'\\' {
        return None;
    }
    match *b.get(i + 1)? {
        b'"' | b'n' | b'r' | b't' | b'v' | b'e' | b'f' | b'$' | b'\\' => Some(2),
        b'0'..=b'7' => Some(1 + run(i + 1, 3, |c| (b'0'..=b'7').contains(c))),
        b'x' => Some(2 + run(i + 2, 2, u8::is_ascii_hexdigit)).filter(|&n| n > 2),
        b'u' if b.get(i + 2) == Some(&b'{') => {
            let n = run(i + 3, usize::MAX, u8::is_ascii_hexdigit);
            (n > 0 && b.get(i + 3 + n) == Some(&b'}')).then_some(4 + n)
        }
        _ => None,
    }
}

/// Double-quoted regex escape starting at `i`: `\.` / `\\$` (`(\\){1,2}[.$^\[\]{}]`), then string escapes.
fn double_escape(b: &[u8], i: usize) -> Option<usize> {
    let special = |k: usize| b.get(k).is_some_and(|c| b".$^[]{}".contains(c));
    if b[i] != b'\\' {
        None
    } else if b.get(i + 1) == Some(&b'\\') && special(i + 2) {
        Some(3)
    } else if special(i + 1) {
        Some(2)
    } else {
        string_escape(b, i)
    }
}

/// A regex-shaped string, like `regex-single-quoted` (`'/^\d{2}[a-z]$/i'`) and
/// `regex-double-quoted` (`"/^{$x}\.[$y]$/"`; here `\d` is not an escape). `holes`: interpolations
/// (relative offsets) skipped without pieces.
fn regex(text: &str, holes: &[Range<usize>]) -> Option<Spans> {
    let b = text.as_bytes();
    let quote = *b.first()?;
    let double = quote == b'"';
    let flags = |c: &u8| b"imsxeADSUXu".contains(c);
    if !matches!(quote, b'\'' | b'"') || b.get(1) != Some(&b'/') || text.contains('\n') {
        return None;
    }
    // Content without unescaped `/` and quotes, at least one character, then `/flag` + quote.
    let mut i = 2;
    while i < b.len() && b[i] != b'/' && b[i] != quote {
        i += match b[i] {
            b'\\' if double => 2,
            b'\\' => single_escape(b, i),
            _ => 1,
        };
    }
    let slash = i;
    if slash == 2 || slash + 1 >= b.len() || b[slash] != b'/' || b[b.len() - 1] != quote || !b[slash + 1..b.len() - 1].iter().all(flags) {
        return None;
    }
    let hole = |i: usize| holes.iter().find(|h| h.start == i).map(|h| h.end);
    let escape = |i: usize| match double {
        true => double_escape(b, i),
        false => (b[i] == b'\\').then(|| single_escape(b, i)),
    };
    let mut out = vec![(0..2, BEGIN), (slash..b.len(), END)];
    let mut i = 2;
    while i < slash {
        let c = b[i];
        if let Some(e) = hole(i) {
            i = e;
        } else if let Some(n) = escape(i) {
            let e = (i + n).min(slash);
            out.push((i..e, ESCAPE));
            i = e;
        } else if let Some(e) = repetition(b, i, slash) {
            out.extend([(i..i + 1, REPEAT_PUNCT), (i + 1..e - 1, REPEAT), (e - 1..e, REPEAT_PUNCT)]);
            i = e;
        } else if c == b'[' {
            // Opening `[`, `[]`, or `[^]`, then content up to the first `]`: no regex escapes; in
            // double quotes, string escapes and interpolation still apply.
            let open = [&b"[^]"[..], b"[]"].iter().find(|p| b[i..slash].starts_with(p)).map_or(1, |p| p.len());
            out.push((i..i + open, CLASS_PUNCT));
            let mut j = i + open;
            while j < slash && b[j] != b']' {
                if let Some(e) = hole(j) {
                    j = e;
                } else if let Some(n) = string_escape(b, j).filter(|_| double) {
                    out.push((j..(j + n).min(slash), ESCAPE));
                    j += n;
                } else {
                    out.push((j..j + 1, CLASS));
                    j += 1;
                }
            }
            if j < slash {
                out.push((j..j + 1, CLASS_PUNCT));
            }
            i = (j + 1).min(slash);
        } else {
            out.push((i..i + 1, if b"$^+*".contains(&c) { OPERATOR } else { REGEX }));
            i += 1;
        }
    }
    Some(out)
}

/// `{2}` / `{1,3}` starting at `i`: its exclusive end.
fn repetition(b: &[u8], i: usize, end: usize) -> Option<usize> {
    let digits = |from: usize| (from..end).take_while(|&j| b[j].is_ascii_digit()).count();
    if b[i] != b'{' {
        return None;
    }
    let mut j = i + 1;
    let n = digits(j);
    if n == 0 {
        return None;
    }
    j += n;
    if j < end && b[j] == b',' {
        let m = digits(j + 1);
        if m == 0 {
            return None;
        }
        j += 1 + m;
    }
    (j < end && b[j] == b'}').then_some(j + 1)
}

/// Extra parents for punctuation, according to its context (see `context`).
const PREFIXES: [&str; 5] = ["string", "string.regexp", "meta.function-call", "meta.function-call string", "meta.function-call string.regexp"];

/// Punctuation variants per context: (base, one per `PREFIXES`).
static CONTEXT: LazyLock<Vec<(&'static str, [&'static str; 5])>> = LazyLock::new(|| {
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    crate::base_scopes().filter(|s| is_punctuation(s)).map(|s| (s, PREFIXES.map(|p| leak(format!("{p} {s}"))))).collect()
});

fn is_punctuation(scope: &str) -> bool {
    scope.rsplit(' ').next().is_some_and(|leaf| leaf.starts_with("punctuation"))
}

/// Context variant scopes (for the theme style table).
pub(crate) fn context_scopes() -> impl Iterator<Item = &'static str> {
    CONTEXT.iter().flat_map(|(_, v)| v.iter().copied())
}

/// Punctuation at `byte` gets parents like VS Code's scope stack: `meta.function-call` inside
/// a function call `f(..)`, and `string` (`string.regexp` if its string range is
/// in `regexes`) inside interpolations, so selectors like `meta.function-call punctuation`
/// and `string.regexp punctuation.definition.string.begin` in themes apply.
pub(crate) fn context(root: Node, byte: usize, scope: &'static str, regexes: &[Range<usize>]) -> &'static str {
    let Some((_, variants)) = CONTEXT.iter().find(|(s, _)| *s == scope) else { return scope };
    let (mut call, mut string, mut regex) = (false, false, false);
    let mut node = root.descendant_for_byte_range(byte, byte + 1);
    let mut inner = None;
    while let Some(n) = node {
        match n.kind() {
            "function_call_expression" | "unset_statement" => call = true,
            // `new A(..)`: VS Code gives `meta.function-call` only to its arguments.
            "object_creation_expression" if inner.is_some_and(|i: Node| i.kind() == "arguments") => call = true,
            // Quotes and string content already have their own scopes; only interpolations get a parent.
            "encapsed_string" if inner.is_some_and(|i: Node| matches!(i.kind(), "\"" | "string_content" | "escape_sequence")) => {}
            "encapsed_string" if regexes.contains(&n.byte_range()) => regex = true,
            "encapsed_string" | "heredoc" => string = true,
            _ => {}
        }
        inner = Some(n);
        node = n.parent();
    }
    let i = match (call, regex, string) {
        (false, false, false) => return scope,
        (false, false, true) => 0,
        (false, true, _) => 1,
        (true, false, false) => 2,
        (true, false, true) => 3,
        (true, true, _) => 4,
    };
    variants[i]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope_at(spans: &Spans, text: &str, needle: &str) -> Option<&'static str> {
        let at = text.find(needle).unwrap();
        spans.iter().find(|(r, _)| r.contains(&at)).map(|(_, s)| *s)
    }

    #[test]
    fn regex_strings_like_vscode() {
        let t = r"'/^\d{1,2}[^a\]x+$/i'";
        let s = regex(t, &[]).unwrap();
        assert_eq!(scope_at(&s, t, "'/"), Some(BEGIN));
        assert_eq!(scope_at(&s, t, "/i'"), Some(END));
        assert_eq!(scope_at(&s, t, "i'"), Some(END), "flag belongs to the closer");
        assert_eq!(scope_at(&s, t, "^"), Some(OPERATOR));
        assert_eq!(scope_at(&s, t, r"\d"), Some(ESCAPE));
        assert_eq!(scope_at(&s, t, "{1"), Some(REPEAT_PUNCT));
        assert_eq!(scope_at(&s, t, "1,2"), Some(REPEAT));
        assert_eq!(scope_at(&s, t, "[^"), Some(CLASS_PUNCT));
        assert_eq!(scope_at(&s, t, r"a\"), Some(CLASS), "`^` after `[` is class content");
        assert_eq!(scope_at(&s, t, "]x"), Some(CLASS_PUNCT), "no escapes in a class: `\\]` closes");
        assert_eq!(scope_at(&s, t, "x+"), Some(REGEX));
        assert_eq!(scope_at(&s, t, "+$"), Some(OPERATOR));
        let covered: usize = s.iter().map(|(r, _)| r.len()).sum();
        assert_eq!(covered, t.len(), "all bytes covered without overlap");
        for not in ["'/a/b/'", "'//'", "'/a/q'", "'a/b/'", "'/a'"] {
            assert!(regex(not, &[]).is_none(), "{not}");
        }
        assert!(regex(r"'/a\/b/'", &[]).is_some(), "escaped `/`");
    }

    #[test]
    fn double_quoted_regex_like_vscode() {
        let t = r#""/^{$x}\d\.\\$[a\n{$y}]$/m""#;
        let x = t.find("{$x}").unwrap();
        let y = t.find("{$y}").unwrap();
        // Children of the `encapsed_string` node for `{$x}`: `{`, `$x`, `}`.
        let s = regex(t, &[x..x + 1, x + 1..x + 3, x + 3..x + 4, y..y + 4]).unwrap();
        assert_eq!(scope_at(&s, t, "\"/"), Some(BEGIN));
        assert_eq!(scope_at(&s, t, "/m\""), Some(END));
        assert_eq!(scope_at(&s, t, "{$x}"), None, "interpolation uses its own capture");
        assert_eq!(scope_at(&s, t, "$x"), None);
        assert_eq!(scope_at(&s, t, r"\d"), Some(REGEX), "`\\d` is not an escape in double quotes");
        assert_eq!(scope_at(&s, t, r"\."), Some(ESCAPE));
        assert_eq!(scope_at(&s, t, r"\\$"), Some(ESCAPE), "two backslashes + `$` are one escape");
        assert_eq!(scope_at(&s, t, r"\n"), Some(ESCAPE), "string escape in a class");
        assert_eq!(scope_at(&s, t, "{$y}"), None, "interpolation in a class");
        assert_eq!(scope_at(&s, t, "]$"), Some(CLASS_PUNCT));
        assert_eq!(scope_at(&s, t, "$/"), Some(OPERATOR));
        assert!(regex(r#""/a{$b["/"]}/""#, &[]).is_none(), "`/` in an interpolation: not a regex, same as VS Code");
        assert!(regex(r#""/a\"b/""#, &[]).is_some(), "escaped quote");
    }

}
