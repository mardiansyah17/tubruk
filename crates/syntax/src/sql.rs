//! VS Code's built-in SQL grammar rules (`textmate/sql.tmLanguage.json`, copied as is) run
//! the TextMate way: at each position, the rule with the earliest match wins (tie: order in the
//! grammar). Used for SQL in PHP strings (`'SELECT ..'`, like `sql-string-single-quoted`/
//! `-double-quoted` of VS Code's PHP grammar) and for the whole contents of `.sql` files.
// ponytail: rules that need Oniguruma features (lookbehind, lookahead, backreference) are skipped, the contents
// of `begin`/`end` blocks (SQL strings, comments, `[name]`) aren't scanned further, and `<<<SQL` heredocs
// aren't recognized. Need more → a TextMate engine with Oniguruma (`onig`).

use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use regex::{Captures, Regex, RegexBuilder};
use serde_json::Value;

type Spans = Vec<(Range<usize>, &'static str)>;

/// Parent of all SQL scopes in PHP strings. In `.sql` files there's no parent (the `source.sql` root is added by
/// `highlights`).
const PHP_PREFIX: &str = "string source.sql ";

struct Rule {
    source: String,
    /// Scope of the whole match.
    scope: Option<&'static str>,
    /// Scope per capture group (under `scope`); for blocks: groups of the `begin` match.
    captures: Vec<(usize, &'static str)>,
    /// Block: scope per group of the `end` match.
    end_captures: Vec<(usize, &'static str)>,
    /// Block: from the start of the match to the `end` match gets `scope`.
    end: Option<String>,
}

/// One set of rules and their regexes.
struct Rules {
    rules: Vec<Rule>,
    multi_line: bool,
    /// Regex of each rule (`None`: needs Oniguruma features), compiled when SQL is first scanned,
    /// not when the theme computes `scopes` (tens of milliseconds).
    compiled: OnceLock<Vec<Option<Compiled>>>,
}

fn rules(prefix: &'static str, php: bool) -> Rules {
    let grammar: Value = serde_json::from_str(include_str!("../textmate/sql.tmLanguage.json")).expect("grammar SQL valid");
    let mut rules = Vec::new();
    let mut seen = Vec::new();
    // Comments to end of line first: the original rule uses a lookahead (`(?=--)`).
    let first = match php {
        // PHP rules before `source.sql`: also string escapes.
        true => serde_json::json!([
            {"match": r"#[^\n]*", "name": "comment.line.number-sign.sql"},
            {"match": r"--[^\n]*", "name": "comment.line.double-dash.sql"},
            {"match": r#"\\[\\'`"]"#, "name": "constant.character.escape.php"},
        ]),
        false => serde_json::json!([
            {"match": r"(#)[^\n]*", "name": "comment.line.number-sign.sql", "captures": {"1": {"name": "punctuation.definition.comment.sql"}}},
            {"match": r"(--)[^\n]*", "name": "comment.line.double-dash.sql", "captures": {"1": {"name": "punctuation.definition.comment.sql"}}},
        ]),
    };
    collect(&grammar, &first, prefix, &mut seen, &mut rules);
    collect(&grammar, &grammar["patterns"], prefix, &mut seen, &mut rules);
    if php {
        // VS Code's PHP grammar colors SQL strings inside PHP strings itself, without the quote's
        // `punctuation.definition.string`.
        for r in rules.iter_mut().filter(|r| r.end.is_some()) {
            r.captures.clear();
            r.end_captures.clear();
        }
    }
    // The file is scanned whole: `^`/`$` per line like TextMate. PHP strings stay as before.
    Rules { rules, multi_line: !php, compiled: OnceLock::new() }
}

impl Rules {
    fn compiled(&self) -> &[Option<Compiled>] {
        self.compiled.get_or_init(|| {
            let regex = |source: &str| RegexBuilder::new(source).multi_line(self.multi_line).build().ok();
            let one = |r: &Rule| {
                let end = match &r.end {
                    Some(end) => Some(regex(end)?),
                    None => None,
                };
                Some((regex(&r.source)?, end))
            };
            self.rules.iter().map(one).collect()
        })
    }
}

static PHP_RULES: LazyLock<Rules> = LazyLock::new(|| rules(PHP_PREFIX, true));
static FILE_RULES: LazyLock<Rules> = LazyLock::new(|| rules("", false));

/// Start regex and (for blocks) end regex of one rule.
type Compiled = (Regex, Option<Regex>);

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Rules from a `patterns` list; `include`s into the repository are followed once per name.
fn collect(grammar: &Value, patterns: &Value, prefix: &str, seen: &mut Vec<String>, out: &mut Vec<Rule>) {
    for p in patterns.as_array().into_iter().flatten() {
        if let Some(name) = p["include"].as_str().and_then(|i| i.strip_prefix('#')) {
            if seen.iter().any(|s| s == name) {
                continue;
            }
            seen.push(name.to_string());
            let item = &grammar["repository"][name];
            match item["patterns"].is_array() && item["begin"].is_null() {
                true => collect(grammar, &item["patterns"], prefix, seen, out),
                false => collect(grammar, &Value::Array(vec![item.clone()]), prefix, seen, out),
            }
            continue;
        }
        let Some(source) = p["match"].as_str().or(p["begin"].as_str()) else { continue };
        // ponytail: this grammar's only backreference (the name in `CREATE TABLE`, opening quote
        // = closing quote) is loosened to an optional quote.
        let source = source.replace(r#"(['"`]?)(\w+)\4"#, r#"(['"`]?)(\w+)['"`]?"#);
        let end = p["end"].as_str().map(str::to_string);
        let name = p["name"].as_str();
        let scope = name.map(|n| leak(format!("{prefix}{n}")));
        let captures_of = |key: &str| -> Vec<(usize, &'static str)> {
            let map = p[key].as_object().or(p["captures"].as_object());
            let parent = name.map_or(String::new(), |n| format!("{n} "));
            let named = map.into_iter().flatten().filter_map(|(group, c)| Some((group.parse().ok()?, c["name"].as_str()?)));
            named.map(|(group, leaf)| (group, leak(format!("{prefix}{parent}{leaf}")))).collect()
        };
        let (captures, end_captures) = match end {
            Some(_) => (captures_of("beginCaptures"), captures_of("endCaptures")),
            None => (captures_of("captures"), Vec::new()),
        };
        out.push(Rule { source, scope, captures, end_captures, end });
    }
}

/// Scopes `spans` can return (for the theme's style table).
pub(crate) fn scopes() -> impl Iterator<Item = &'static str> {
    let rules = [&*PHP_RULES, &*FILE_RULES].into_iter().flat_map(|set| &set.rules);
    rules.flat_map(|r| r.scope.into_iter().chain(r.captures.iter().chain(&r.end_captures).map(|(_, s)| *s)))
}

/// Contents of a `.sql` file (or a piece of it starting at the beginning of a statement): scoped pieces, offsets
/// relative to `text`.
pub(crate) fn file_spans(text: &str) -> Spans {
    scan(&FILE_RULES, text, 0)
}

/// PHP string `text` (with its quotes) whose contents are SQL: scoped pieces, offsets relative to
/// `text`. `holes`: interpolations and double-quoted string escapes, which keep their own captures.
pub(crate) fn spans(text: &str, holes: &[Range<usize>]) -> Option<Spans> {
    // Single line only: VS Code matches per line, a `"` at end of line doesn't start SQL.
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^\S\n]*(SELECT|INSERT|UPDATE|DELETE|CREATE|REPLACE|ALTER|AND|WITH)\b").unwrap());
    let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let end = text.len() - if text.len() > 1 && text.ends_with(quote) { 1 } else { 0 };
    if !START.is_match(&text[1..end]) {
        return None;
    }
    // Interpolations become spaces so they aren't scanned; offsets stay the same.
    let mut content = text.as_bytes()[..end].to_vec();
    for h in holes {
        content[h.start.min(end)..h.end.min(end)].fill(b' ');
    }
    let content = String::from_utf8(content).ok()?;
    let mut out = Vec::new();
    for (r, scope) in scan(&PHP_RULES, &content, 1) {
        // Cut the part that falls on an interpolation.
        let mut at = r.start;
        for h in holes.iter().filter(|h| h.start < r.end && r.start < h.end) {
            if at < h.start {
                out.push((at..h.start, scope));
            }
            at = at.max(h.end);
        }
        if at < r.end {
            out.push((at..r.end, scope));
        }
    }
    Some(out)
}

/// Scans `text` from byte `from` with the SQL rules.
fn scan(set: &Rules, text: &str, from: usize) -> Spans {
    let (rules, compiled) = (&set.rules, set.compiled());
    // Next match per rule, recomputed only once it's been passed.
    let mut next: Vec<Option<Option<Captures>>> = rules.iter().map(|_| None).collect();
    let mut out = Vec::new();
    let mut pos = from;
    while pos < text.len() {
        let mut best: Option<(usize, usize)> = None;
        for (i, (re, _)) in compiled.iter().enumerate().filter_map(|(i, c)| Some((i, c.as_ref()?))) {
            let stale = match &next[i] {
                None => true,
                Some(found) => found.as_ref().is_some_and(|c| c.get(0).unwrap().start() < pos),
            };
            if stale {
                next[i] = Some(re.captures_at(text, pos));
            }
            if let Some(Some(c)) = &next[i] {
                let start = c.get(0).unwrap().start();
                if best.is_none_or(|(s, _)| start < s) {
                    best = Some((start, i));
                }
            }
        }
        let Some((start, i)) = best else { break };
        let (rule, c) = (&rules[i], next[i].as_ref().unwrap().as_ref().unwrap());
        let mut end = c.get(0).unwrap().end();
        let mut closing = None;
        if let Some(Some((_, Some(close)))) = compiled.get(i) {
            closing = close.captures_at(text, end);
            end = closing.as_ref().map_or(text.len(), |m| m.get(0).unwrap().end());
        }
        if let Some(scope) = rule.scope.filter(|_| end > start) {
            out.push((start..end, scope));
        }
        let groups = rule.captures.iter().map(|(g, s)| (Some(c), g, s));
        let end_groups = rule.end_captures.iter().map(|(g, s)| (closing.as_ref(), g, s));
        for (found, group, scope) in groups.chain(end_groups) {
            if let Some(m) = found.and_then(|f| f.get(*group)).filter(|m| !m.is_empty()) {
                out.push((m.range(), *scope));
            }
        }
        // Empty match: advance one character so it doesn't loop.
        pos = if end > pos { end } else { pos + text[pos..].chars().next().map_or(1, char::len_utf8) };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope_at(spans: &Spans, text: &str, needle: &str) -> Option<&'static str> {
        let at = text.find(needle).unwrap();
        spans.iter().rev().find(|(r, _)| r.contains(&at)).map(|(_, s)| *s)
    }

    #[test]
    fn sql_strings_like_vscode() {
        assert!(PHP_RULES.compiled().iter().flatten().count() > 40, "SQL grammar rules compiled");
        let t = "'SELECT COUNT(*) AS total FROM a.b WITH (UPDLOCK) WHERE x <> ? AND y IN (1) -- c'";
        let s = spans(t, &[]).unwrap();
        assert_eq!(scope_at(&s, t, "SELECT"), Some("string source.sql keyword.other.DML.sql"));
        assert_eq!(scope_at(&s, t, "COUNT"), Some("string source.sql support.function.aggregate.sql"));
        assert_eq!(scope_at(&s, t, "*"), Some("string source.sql keyword.operator.star.sql"));
        assert_eq!(scope_at(&s, t, "AS "), Some("string source.sql keyword.other.alias.sql"));
        assert_eq!(scope_at(&s, t, "total"), None);
        assert_eq!(scope_at(&s, t, "a.b"), Some("string source.sql constant.other.database-name.sql"));
        assert_eq!(scope_at(&s, t, "b WITH"), Some("string source.sql constant.other.table-name.sql"));
        assert_eq!(scope_at(&s, t, "UPDLOCK"), Some("string source.sql keyword.other.sql"));
        assert_eq!(scope_at(&s, t, "<>"), Some("string source.sql keyword.operator.comparison.sql"));
        assert_eq!(scope_at(&s, t, "IN"), Some("string source.sql keyword.other.data-integrity.sql"));
        assert_eq!(scope_at(&s, t, "1)"), Some("string source.sql constant.numeric.sql"));
        assert_eq!(scope_at(&s, t, "-- c"), Some("string source.sql comment.line.double-dash.sql"));
        assert!(spans("'select 1'", &[]).is_none(), "VS Code trigger is uppercase only");
        assert!(spans("'SELECTED'", &[]).is_none());
        assert!(spans("\"\n  SELECT 1\"", &[]).is_none(), "quote at end of line");

        let t = r#""SELECT 1 FROM {$t} WHERE {$w} = 'a'""#;
        let (a, b) = (t.find("{$t}").unwrap(), t.find("{$w}").unwrap());
        let s = spans(t, &[a..a + 4, b..b + 4]).unwrap();
        assert_eq!(scope_at(&s, t, "FROM"), Some("string source.sql keyword.other.DML.sql"));
        assert_eq!(scope_at(&s, t, "{$t}"), None, "interpolation keeps its own capture");
        assert_eq!(scope_at(&s, t, "WHERE"), Some("string source.sql keyword.other.DML.sql"));
    }

    #[test]
    fn sql_files_like_vscode() {
        let t = "-- c\nCREATE TABLE users (\n  id INT -- x\n);\nSELECT 'a' FROM t;\n";
        let s = file_spans(t);
        assert_eq!(scope_at(&s, t, "-- c"), Some("comment.line.double-dash.sql punctuation.definition.comment.sql"));
        assert_eq!(scope_at(&s, t, " c"), Some("comment.line.double-dash.sql"));
        assert_eq!(scope_at(&s, t, "CREATE"), Some("meta.create.sql keyword.other.create.sql"), "`^` per line");
        assert_eq!(scope_at(&s, t, "users"), Some("meta.create.sql entity.name.function.sql"));
        assert_eq!(scope_at(&s, t, "'a"), Some("string.quoted.single.sql punctuation.definition.string.begin.sql"));
        assert_eq!(scope_at(&s, t, "a'"), Some("string.quoted.single.sql"));
        assert_eq!(scope_at(&s, t, "' FROM"), Some("string.quoted.single.sql punctuation.definition.string.end.sql"));
    }
}
