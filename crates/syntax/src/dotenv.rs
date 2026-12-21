//! `.env` files: VS Code's built-in `dotenv` grammar rules (per line, regex) are mimicked directly, because
//! its tree-sitter grammar (properties) reads `export KEY=v` and plain values differently.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

type Spans = Vec<(Range<usize>, &'static str)>;

const COMMENT: &str = "comment.line.dotenv";
const ASSIGN: &str = "keyword.operator.assignment.dotenv";
const NUMBER: &str = "constant.numeric.dotenv";
const EXPORT: &str = "keyword.key.export.dotenv";
const KEY: &str = "variable.key.dotenv";
const VALUE: &str = "property.value.dotenv";
const VALUE_COMMENT: &str = "property.value.dotenv comment.line.dotenv";
const DOUBLE: &str = "property.value.dotenv string.quoted.double.dotenv";
const SINGLE: &str = "property.value.dotenv string.quoted.single.dotenv";
const ESCAPE: &str = "property.value.dotenv string.quoted.double.dotenv constant.character.escape.dotenv";
const BEGIN: &str = "property.value.dotenv keyword.interpolation.begin.dotenv";
const NAME: &str = "property.value.dotenv variable.interpolation.dotenv";
const END: &str = "property.value.dotenv keyword.interpolation.end.dotenv";

/// Scopes `spans` can return (for the theme's style table).
pub(crate) const SCOPES: &[&str] = &[COMMENT, ASSIGN, NUMBER, EXPORT, KEY, VALUE, VALUE_COMMENT, DOUBLE, SINGLE, ESCAPE, BEGIN, NAME, END];

static FULL_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s?(#.*)$").unwrap());
static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([ \t]*(?:export[ \t]+)?[\w.-]+[ \t]*)(=)[ \t]*([+-]?[0-9](?:[0-9_]*[0-9])?(?:\.[0-9](?:[0-9_]*[0-9])?)?)[ \t]*(#.*)?$").unwrap()
});
static ENTRY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s?(.*?)\s?(=)(.*)$").unwrap());
static KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(export\s)?(.*)$").unwrap());
/// Value contents: comments, double/single-quoted strings, `${..}`; at each position the earliest wins.
static VALUE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?P<c>#.*$)|(?P<d>"(?P<di>.*)")|(?P<s>'.*')|(?P<i>\$\{.*\})"#).unwrap());
static INNER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?P<i>\$\{.*\})|(?P<e>\\[nrtfb"'\\]|\\u[0-9A-F]{4})"#).unwrap());

/// One line (without `\n`): scoped pieces, offsets relative to the start of the line.
pub(crate) fn line_spans(line: &str) -> Spans {
    let mut out = Vec::new();
    if let Some(c) = FULL_COMMENT.captures(line) {
        out.push((c.get(1).unwrap().range(), COMMENT));
        return out;
    }
    let key = |out: &mut Spans, r: Range<usize>| {
        let c = KEY_RE.captures(&line[r.clone()]).unwrap();
        if let Some(e) = c.get(1) {
            out.push((r.start + e.start()..r.start + e.end(), EXPORT));
        }
        let k = c.get(2).unwrap();
        if !k.is_empty() {
            out.push((r.start + k.start()..r.start + k.end(), KEY));
        }
    };
    if let Some(c) = NUMERIC.captures(line) {
        key(&mut out, c.get(1).unwrap().range());
        out.push((c.get(2).unwrap().range(), ASSIGN));
        out.push((c.get(3).unwrap().range(), NUMBER));
        if let Some(m) = c.get(4) {
            out.push((m.range(), COMMENT));
        }
        return out;
    }
    let Some(c) = ENTRY.captures(line) else { return out };
    key(&mut out, c.get(1).unwrap().range());
    out.push((c.get(2).unwrap().range(), ASSIGN));
    let value = c.get(3).unwrap();
    if !value.is_empty() {
        out.push((value.range(), VALUE));
    }
    let at = value.start();
    for m in VALUE_RE.captures_iter(value.as_str()) {
        let shift = |r: Range<usize>| at + r.start..at + r.end;
        if let Some(x) = m.name("c") {
            out.push((shift(x.range()), VALUE_COMMENT));
        } else if let Some(x) = m.name("d") {
            out.push((shift(x.range()), DOUBLE));
            let inner = m.name("di").unwrap();
            for n in INNER_RE.captures_iter(inner.as_str()) {
                let s = at + inner.start();
                match (n.name("i"), n.name("e")) {
                    (Some(i), _) => interpolation(&mut out, s + i.start()..s + i.end()),
                    (_, Some(e)) => out.push((s + e.start()..s + e.end(), ESCAPE)),
                    _ => {}
                }
            }
        } else if let Some(x) = m.name("s") {
            out.push((shift(x.range()), SINGLE));
        } else if let Some(x) = m.name("i") {
            interpolation(&mut out, shift(x.range()));
        }
    }
    out
}

/// `${NAME}`: opener, name, closer.
fn interpolation(out: &mut Spans, r: Range<usize>) {
    out.push((r.start..r.start + 2, BEGIN));
    out.push((r.start + 2..r.end - 1, NAME));
    out.push((r.end - 1..r.end, END));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope_at(line: &str, needle: &str) -> Option<&'static str> {
        let at = line.find(needle).unwrap();
        line_spans(line).into_iter().rev().find(|(r, _)| r.contains(&at)).map(|(_, s)| s)
    }

    #[test]
    fn dotenv_like_vscode() {
        assert_eq!(scope_at("# c", "c"), Some(COMMENT));
        let l = "export DB_HOST=localhost";
        assert_eq!(scope_at(l, "export"), Some(EXPORT));
        assert_eq!(scope_at(l, "DB_HOST"), Some(KEY));
        assert_eq!(scope_at(l, "="), Some(ASSIGN));
        assert_eq!(scope_at(l, "localhost"), Some(VALUE), "plain value is not a string");
        assert_eq!(scope_at("PORT=8080", "8080"), Some(NUMBER));
        let l = r#"URL="${BASE}/api\n" # c"#;
        assert_eq!(scope_at(l, "\"$"), Some(DOUBLE));
        assert_eq!(scope_at(l, "${"), Some(BEGIN));
        assert_eq!(scope_at(l, "BASE"), Some(NAME));
        assert_eq!(scope_at(l, "\\n"), Some(ESCAPE));
        assert_eq!(scope_at(l, "# c"), Some(VALUE_COMMENT));
        assert_eq!(scope_at("A='x y'", "x y"), Some(SINGLE));
        assert!(line_spans("no equals sign").is_empty());
    }
}
