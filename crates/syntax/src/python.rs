//! Python additions that cannot be written as queries, so scopes match VS Code's MagicPython:
//! string prefixes (`f`, `r`, `rb`) split from their quotes, docstring/f-string/raw string quotes
//! distinct from plain strings, format placeholders (`%s`, `{0!r}`) in plain strings, codetags
//! (`TODO`) in comments, and number prefixes/suffixes (`0x`, `2j`).

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use ropey::Rope;
use tree_sitter::Node;

use crate::{STRING_BEGIN, STRING_END};

const PREFIX: &str = "storage.type.string.python";
const NUMBER_PREFIX: &str = "storage.type.number.python";
const IMAGINARY: &str = "storage.type.imaginary.number.python";
const PERCENT: &str = "meta.format.percent.python constant.character.format.placeholder.other.python";
const BRACE: &str = "meta.format.brace.python constant.character.format.placeholder.other.python";
const BRACE_SPEC: &str = "meta.format.brace.python constant.character.format.placeholder.other.python storage.type.format.python";
const CODETAG: &str = "comment.line.number-sign.python keyword.codetag.notation.python";

// MagicPython's `string-formatting` and `string-brace-formatting` patterns.
// ponytail: MagicPython's second form (`{:` with nested `{}` in the spec) is not replicated.
static PERCENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"%(\([\w\s]*\))?[-+#0 ]*(\d+|\*)?(\.(\d+|\*))?([hlL])?[diouxXeEfFgGcrsab%]").unwrap());
static BRACE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\{\{|\}\}|\{\w*(\.[[:alpha:]_]\w*|\[[^\]'"]+\])*(![rsa])?(:\w?[<>=^]?[-+ ]?\#?\d*,?(\.\d+)?[bcdeEfFgGnosxX%]?)?\}"#).unwrap()
});
static CODETAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(NOTE|XXX|HACK|FIXME|BUG|TODO)\b").unwrap());
/// Quotes (open, close) per string kind; second index: single quote, triple quote. Level order matches
/// MagicPython (in f-strings, `punctuation` is outermost).
const QUOTES: [[(&str, &str); 2]; 3] = [
    [
        ("string.quoted.docstring.single.python punctuation.definition.string.begin.python", "string.quoted.docstring.single.python punctuation.definition.string.end.python"),
        ("string.quoted.docstring.multi.python punctuation.definition.string.begin.python", "string.quoted.docstring.multi.python punctuation.definition.string.end.python"),
    ],
    [
        ("punctuation.definition.string.begin.python string.interpolated.python string.quoted.single.python", "punctuation.definition.string.end.python string.interpolated.python string.quoted.single.python"),
        ("punctuation.definition.string.begin.python string.interpolated.python string.quoted.multi.python", "punctuation.definition.string.end.python string.interpolated.python string.quoted.multi.python"),
    ],
    [
        ("string.regexp.quoted.single.python punctuation.definition.string.begin.python", "string.regexp.quoted.single.python punctuation.definition.string.end.python"),
        ("string.regexp.quoted.multi.python punctuation.definition.string.begin.python", "string.regexp.quoted.multi.python punctuation.definition.string.end.python"),
    ],
];

/// All scopes `pieces` can emit.
pub(crate) fn scopes() -> impl Iterator<Item = &'static str> {
    QUOTES.iter().flatten().flat_map(|(b, e)| [*b, *e]).chain([PREFIX, NUMBER_PREFIX, IMAGINARY, PERCENT, BRACE, BRACE_SPEC, CODETAG])
}

/// Raw strings with a lowercase `r` (`r`, `rb`, `br`, `ur`) are read by MagicPython as regex; `R` is not.
fn is_regexp_prefix(prefix: &str) -> bool {
    prefix.contains('r') && !prefix.contains(['f', 'F'])
}

/// Scope pieces inside `node` (a `string` capture or a number), as document byte positions.
pub(crate) fn pieces(node: Node, scope: &str, rope: &Rope, push: &mut impl FnMut(Range<usize>, &'static str)) {
    match node.kind() {
        "string" if scope == "string" => {
            let (Some(start), Some(end)) = (node.child(0), node.child(node.child_count().saturating_sub(1))) else { return };
            if start.kind() != "string_start" || end.kind() != "string_end" {
                return;
            }
            let text = rope.byte_slice(start.byte_range()).to_string();
            let quote = text.find(['"', '\'']).unwrap_or(0);
            let prefix = &text[..quote];
            let multi = usize::from(text.len() - quote >= 3);
            let docstring = node.parent().is_some_and(|p| p.kind() == "expression_statement");
            let (f, regexp) = (prefix.contains(['f', 'F']), is_regexp_prefix(prefix));
            // Plain string (also `R".."`): `%` placeholders; besides bytes, also `{}`.
            if !docstring && !f && !regexp {
                let bytes = prefix.contains(['b', 'B']);
                for content in (0..node.child_count()).filter_map(|i| node.child(i)).filter(|c| c.kind() == "string_content") {
                    let at = content.start_byte();
                    let text = rope.byte_slice(content.byte_range()).to_string();
                    for m in PERCENT_RE.find_iter(&text) {
                        push(at + m.start()..at + m.end(), PERCENT);
                    }
                    for c in BRACE_RE.captures_iter(&text).filter(|_| !bytes) {
                        let all = c.get(0).expect("match");
                        push(at + all.start()..at + all.end(), BRACE);
                        for spec in [c.get(2), c.get(3)].into_iter().flatten() {
                            push(at + spec.start()..at + spec.end(), BRACE_SPEC);
                        }
                    }
                }
            }
            let (begin, close) = if docstring {
                QUOTES[0][multi]
            } else if f {
                QUOTES[1][multi]
            } else if regexp {
                QUOTES[2][multi]
            } else {
                (STRING_BEGIN, STRING_END)
            };
            let at = start.start_byte();
            if quote > 0 {
                push(at..at + quote, PREFIX);
            }
            push(at + quote..start.end_byte(), begin);
            push(end.byte_range(), close);
        }
        "comment" => {
            let at = node.start_byte();
            let text = rope.byte_slice(node.byte_range()).to_string();
            for m in CODETAG_RE.find_iter(&text) {
                push(at + m.start()..at + m.end(), CODETAG);
            }
        }
        "integer" | "float" => {
            let r = node.byte_range();
            let text = rope.byte_slice(r.clone()).to_string().to_ascii_lowercase();
            if text.len() > 2 && ["0x", "0o", "0b"].iter().any(|p| text.starts_with(p)) {
                push(r.start..r.start + 2, NUMBER_PREFIX);
            }
            if text.ends_with('j') {
                push(r.end - 1..r.end, IMAGINARY);
            }
        }
        _ => {}
    }
}
