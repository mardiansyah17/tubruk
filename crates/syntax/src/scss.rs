//! SCSS highlight additions that can't be written as queries because one tree-sitter node
//! has to be split, to match VS Code's SCSS TextMate grammar: modules in `map.get(..)` /
//! `@include m.x(..)`, and `-` in `@include` arguments (`b(checkbox-button)`).

use std::ops::Range;

/// Scopes `pieces` can return (for the theme's style table).
pub(crate) const SCOPES: &[&str] = &[MODULE, ACCESS, MATH, LESS_AT, LESS_CALL_AT];

const MODULE: &str = "variable.scss";
const ACCESS: &str = "punctuation.access.module.scss";
const MATH: &str = "meta.at-rule.include.scss support.constant.mathematical-symbols.scss";
const LESS_AT: &str = "variable.other.readwrite.less punctuation.definition.variable.less";
const LESS_CALL_AT: &str = "meta.function-call.less variable.other.readwrite.less punctuation.definition.variable.less";
const LESS_VARIABLE: &str = "variable.other.readwrite.less support.other.variable.less";

/// Less: `@` before a variable name has its own scope (`punctuation.definition.variable`),
/// in function arguments with a `meta.function-call` context.
pub(crate) fn less_pieces(scope: &str, text: impl FnOnce() -> String) -> Vec<(Range<usize>, &'static str)> {
    if !scope.ends_with(LESS_VARIABLE) || !text().starts_with('@') {
        return Vec::new();
    }
    vec![(0..1, if scope.starts_with("meta.function-call") { LESS_CALL_AT } else { LESS_AT })]
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// Scoped pieces inside a node `kind` captured as `scope`, offsets relative to the
/// start of the node; they override its capture.
pub(crate) fn pieces(kind: &str, scope: &str, text: impl FnOnce() -> String) -> Vec<(Range<usize>, &'static str)> {
    match (kind, scope) {
        // `([\w-]+)\s*(\.)` in VS Code: only the first segment becomes a module.
        ("function_name", "support.function.misc.scss") | ("identifier", "entity.name.function.scss") => {
            let text = text();
            text.find('.').filter(|&dot| dot > 0).map_or_else(Vec::new, |dot| vec![(0..dot, MODULE), (dot..dot + 1, ACCESS)])
        }
        // `\b(\+|-|\*|/)\b`: an operator between two word characters.
        ("plain_value", "meta.at-rule.include.scss") => {
            let text = text();
            let b = text.as_bytes();
            (1..b.len().saturating_sub(1))
                .filter(|&i| b"+-*/".contains(&b[i]) && is_word(b[i - 1]) && is_word(b[i + 1]))
                .map(|i| (i..i + 1, MATH))
                .collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_vscode() {
        let call = || "map.get".to_string();
        assert_eq!(pieces("function_name", "support.function.misc.scss", call), vec![(0..3, MODULE), (3..4, ACCESS)]);
        assert!(pieces("function_name", "support.function.misc.scss", || "rgba".into()).is_empty());
        let args = pieces("plain_value", "meta.at-rule.include.scss", || "a-b--c-".into());
        assert_eq!(args, vec![(1..2, MATH)], "only between two word characters");
    }
}
