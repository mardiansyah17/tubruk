//! phpdoc tags in PHP `/** */` comments. Mimics the `php_doc` and `php_doc_types` rules of VS Code's
//! PHP TextMate grammar, so the colors match: `@return` → `keyword.other.phpdoc`, types
//! after `@param`/`@return`/`@var`/... → built-in type, class, namespace.
// ponytail: no phpdoc grammar (injection); `(A|B)[]`, `@access`, `@xlink`, and lines without `*`
// are not distinguished. Need more → tree-sitter-phpdoc grammar as an injection.

use std::ops::Range;

/// Scopes that `spans` can return (for the theme style table).
pub(crate) const SCOPES: &[&str] = &[TAG, TYPE, CLASS, NAMESPACE, SEPARATOR, NULLABLE, DELIMITER, ARRAY];

const TAG: &str = "keyword.other.phpdoc";
const TYPE: &str = "keyword.other.type";
const CLASS: &str = "support.class";
const NAMESPACE: &str = "support.other.namespace";
const SEPARATOR: &str = "support.other.namespace punctuation.separator.inheritance";
const NULLABLE: &str = "keyword.operator.nullable-type";
const DELIMITER: &str = "comment punctuation.separator.delimiter";
const ARRAY: &str = "keyword.other.array.phpdoc";

/// Tags followed by a type.
const TYPED: &[&str] = &["global", "param", "property", "property-read", "property-write", "return", "throws", "var"];
/// Other known tags (only the tag name is colored).
const TAGS: &[&str] = &[
    "api", "abstract", "author", "category", "copyright", "example", "global", "inheritDoc", "inheritdoc", "internal", "license", "link",
    "method", "property", "property-read", "property-write", "package", "param", "return", "see", "since", "source", "static",
    "subpackage", "throws", "todo", "var", "version", "uses", "deprecated", "final", "ignore",
];
const BUILTIN: &[&str] = &[
    "string", "integer", "int", "boolean", "bool", "float", "double", "object", "mixed", "array", "resource", "void", "null", "callback",
    "false", "true", "self", "static",
];

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// Scoped pieces in `text` (the contents of one comment node), byte offsets relative to `text`.
pub(crate) fn spans(text: &str) -> Vec<(Range<usize>, &'static str)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    if !text.starts_with("/**") || !b.get(3).is_some_and(u8::is_ascii_whitespace) {
        return out;
    }
    let end = text.len() - if text.ends_with("*/") { 2 } else { 0 };
    let mut i = 3;
    while i < end {
        if b[i] != b'@' {
            i += 1;
            continue;
        }
        let name_end = (i + 1..end).find(|&j| !(is_word(b[j]) || b[j] == b'-')).unwrap_or(end);
        let name = &text[i + 1..name_end];
        let ws_end = (name_end..end).find(|&j| !b[j].is_ascii_whitespace()).unwrap_or(end);
        let typed = TYPED.contains(&name)
            && ws_end > name_end
            && ws_end < end
            && (b[ws_end].is_ascii_alphabetic() || matches!(b[ws_end], b'?' | b'_' | b'\\' | b'(') || b[ws_end] >= 0x80);
        if typed {
            out.push((i..name_end, TAG));
            let type_end = (ws_end..end).find(|&j| b[j].is_ascii_whitespace()).unwrap_or(end);
            types(text, ws_end..type_end, &mut out);
            i = type_end;
            continue;
        }
        // Plain tag: name from the list, followed by a word boundary (`@param-x` no, `@property-read` yes).
        let known = TAGS.iter().filter(|t| text[i + 1..].starts_with(**t)).map(|t| i + 1 + t.len()).max();
        match known {
            Some(e) if !b.get(e).is_some_and(|&c| is_word(c)) => {
                out.push((i..e, TAG));
                i = e;
            }
            _ => i += 1,
        }
    }
    out
}

/// Type after a tag (`?Foo|\App\Bar[]|array<string, int>`).
fn types(text: &str, range: Range<usize>, out: &mut Vec<(Range<usize>, &'static str)>) {
    let b = text.as_bytes();
    let mut i = range.start;
    while i < range.end {
        let c = b[i];
        if is_word(c) || c == b'\\' {
            let e = (i..range.end).find(|&j| !(is_word(b[j]) || b[j] == b'\\')).unwrap_or(range.end);
            name(text, i..e, out);
            if text[e..range.end].starts_with("[]") {
                out.push((e..e + 2, ARRAY));
                i = e + 2;
            } else {
                i = e;
            }
            continue;
        }
        match c {
            // `?` is only nullable when directly followed by a type name (`array{a?:int}` is not).
            b'?' if b.get(i + 1).is_some_and(|&n| is_word(n) || n == b'\\') => out.push((i..i + 1, NULLABLE)),
            b'|' | b'&' => out.push((i..i + 1, DELIMITER)),
            _ => {}
        }
        i += 1;
    }
}

/// One type name: built-in (`string`), or a class with a namespace (`\App\Models\User`).
fn name(text: &str, r: Range<usize>, out: &mut Vec<(Range<usize>, &'static str)>) {
    let word = &text[r.clone()];
    if BUILTIN.contains(&word) {
        out.push((r, TYPE));
        return;
    }
    // A class name in the TextMate grammar must start with a letter/`_`/`\`.
    if word.as_bytes()[0].is_ascii_digit() {
        return;
    }
    let last = word.rfind('\\').map_or(r.start, |k| r.start + k + 1);
    let mut seg = r.start;
    for (k, c) in word.char_indices() {
        if c == '\\' {
            let at = r.start + k;
            if at > seg {
                out.push((seg..at, NAMESPACE));
            }
            out.push((at..at + 1, SEPARATOR));
            seg = at + 1;
        }
    }
    if last < r.end {
        out.push((last..r.end, CLASS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope<'a>(spans: &'a [(Range<usize>, &'static str)], text: &str, needle: &str) -> Option<&'a str> {
        let at = text.find(needle).unwrap();
        spans.iter().find(|(r, _)| r.contains(&at)).map(|(_, s)| *s)
    }

    #[test]
    fn tags_and_types_like_vscode() {
        let doc = "/**\n * Summary @author Budi\n * @param ?string|\\App\\Models\\User[] $u\n * @param array{a?:int} $f\n * @return array<string, Foo> data\n * @throws $x\n * @see email@since2 {@inheritDoc}\n */";
        let s = spans(doc);
        assert_eq!(scope(&s, doc, "@author"), Some(TAG));
        assert_eq!(scope(&s, doc, "Budi"), None);
        assert_eq!(scope(&s, doc, "@param"), Some(TAG));
        assert_eq!(scope(&s, doc, "?string"), Some(NULLABLE));
        assert_eq!(scope(&s, doc, "string|"), Some(TYPE));
        assert_eq!(scope(&s, doc, "|\\App"), Some(DELIMITER));
        assert_eq!(scope(&s, doc, "\\App"), Some(SEPARATOR));
        assert_eq!(scope(&s, doc, "App\\"), Some(NAMESPACE));
        assert_eq!(scope(&s, doc, "User"), Some(CLASS));
        assert_eq!(scope(&s, doc, "[] $u"), Some(ARRAY));
        assert_eq!(scope(&s, doc, "$u"), None, "variable after the type keeps the comment color");
        assert_eq!(scope(&s, doc, "?:int"), None, "`?` without a type name after it is not nullable");
        assert_eq!(scope(&s, doc, "int}"), Some(TYPE));
        assert_eq!(scope(&s, doc, "array<"), Some(TYPE));
        assert_eq!(scope(&s, doc, "<string"), None);
        assert_eq!(scope(&s, doc, "string, Foo"), Some(TYPE));
        assert_eq!(scope(&s, doc, "Foo>"), None, "a space ends the type");
        assert_eq!(scope(&s, doc, "@throws"), Some(TAG), "no type: plain tag");
        assert_eq!(scope(&s, doc, "@since2"), None, "not a word boundary");
        assert_eq!(scope(&s, doc, "@inheritDoc"), Some(TAG));
        assert!(spans("/* @return int */").is_empty(), "documentation comments only");
    }
}
