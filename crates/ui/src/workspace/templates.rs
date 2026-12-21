//! Live templates and postfix completion, included in the completion menu (with or without a language
//! server). User templates use the VS Code snippet format in `<config>/snippets/`:
//! `<languageId>.json` for one language, `*.code-snippets` for all languages (or those
//! named in `scope`). A prefix starting with `.` is a postfix: `expr.name` is replaced by the body with
//! `${EXPR}` = `expr`.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{Context, Entity};
use serde_json::Value;

use super::Workspace;
use crate::EditorView;
use crate::editor_view::{CompletionItem, Resolve};

/// LSP `CompletionItemKind` for snippets.
const SNIPPET_KIND: u64 = 15;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Template {
    /// languageId where the template applies; `None` = all languages.
    scope: Option<Vec<String>>,
    prefix: String,
    body: String,
    description: String,
}

const JS: &[&str] = &["javascript", "javascriptreact", "typescript", "typescriptreact"];
const PY: &[&str] = &["python"];

/// Built-in postfixes, for languages whose server has no postfix completion of its own
/// (rust-analyzer, gopls, and jdtls already have one).
const POSTFIX: &[(&[&str], &str, &str)] = &[
    (JS, ".log", "console.log(${EXPR})"),
    (JS, ".if", "if (${EXPR}) {\n\t$0\n}"),
    (JS, ".not", "!${EXPR}"),
    (JS, ".return", "return ${EXPR};"),
    (JS, ".const", "const ${1:name} = ${EXPR};"),
    (JS, ".let", "let ${1:name} = ${EXPR};"),
    (JS, ".await", "await ${EXPR}"),
    (JS, ".for", "for (const ${1:item} of ${EXPR}) {\n\t$0\n}"),
    (PY, ".print", "print(${EXPR})"),
    (PY, ".if", "if ${EXPR}:\n\t$0"),
    (PY, ".not", "not ${EXPR}"),
    (PY, ".return", "return ${EXPR}"),
    (PY, ".len", "len(${EXPR})"),
    (PY, ".for", "for ${1:item} in ${EXPR}:\n\t$0"),
    (PY, ".var", "${1:name} = ${EXPR}"),
];

/// Initial content of a new `snippets/<languageId>.json` created via Configure Snippets.
pub(super) const NEW_SNIPPETS_FILE: &str = r#"{
    // Each snippet has a prefix, a body (a string or an array of lines) and an optional description.
    // $1, $2, ... are tab stops, ${1:label} is a placeholder, $0 is the final cursor position.
    // Variables: $TM_FILENAME, $TM_FILENAME_BASE, $TM_DIRECTORY, $TM_FILEPATH, $RELATIVE_FILEPATH,
    // $TM_LINE_NUMBER, $TM_CURRENT_LINE, $WORKSPACE_NAME, $WORKSPACE_FOLDER.
    // A prefix starting with "." is a postfix template: typing `expr.name` replaces `expr.name`
    // with the body, where ${EXPR} is `expr`.
    //
    // "Print to console": {
    //     "prefix": "log",
    //     "body": ["console.log('$1');", "$0"],
    //     "description": "Log output to console"
    // },
    // "Wrap in Some": {
    //     "prefix": ".some",
    //     "body": "Some(${EXPR})"
    // }
}
"#;

fn builtin() -> Vec<Template> {
    POSTFIX
        .iter()
        .map(|(langs, prefix, body)| Template {
            scope: Some(langs.iter().map(|l| l.to_string()).collect()),
            prefix: prefix.to_string(),
            body: body.to_string(),
            description: String::new(),
        })
        .collect()
}

/// Templates from one snippet file; `lang` = languageId from the file name `<lang>.json`, `None`
/// for `*.code-snippets` (languages from `scope`, or all).
fn parse(text: &str, lang: Option<&str>) -> Result<Vec<Template>, String> {
    let root: Value = settings::parse_jsonc(text).map_err(|e| format!("{e:#}"))?;
    let Value::Object(map) = root else { return Err("expected an object of snippets".into()) };
    let strings = |v: &Value| -> Vec<String> {
        match v {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a.iter().filter_map(|s| s.as_str().map(String::from)).collect(),
            _ => Vec::new(),
        }
    };
    let mut out = Vec::new();
    for (name, snippet) in &map {
        let body = strings(&snippet["body"]);
        if body.is_empty() {
            continue;
        }
        let scope = match lang {
            Some(lang) => Some(vec![lang.to_string()]),
            None => snippet["scope"].as_str().map(|s| s.split(',').map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()),
        };
        let description = snippet["description"].as_str().unwrap_or(name).to_string();
        for prefix in strings(&snippet["prefix"]) {
            out.push(Template { scope: scope.clone(), prefix, body: body.join("\n"), description: description.clone() });
        }
    }
    Ok(out)
}

/// All templates in folder `dir`, plus error messages for files that failed to read.
fn load_dir(dir: &Path) -> (Vec<Template>, Vec<String>) {
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    let Ok(entries) = std::fs::read_dir(dir) else { return (out, errors) };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let lang = match path.extension().and_then(|e| e.to_str()) {
            Some("json") => Some(stem),
            Some("code-snippets") => None,
            _ => continue,
        };
        match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| parse(&text, lang)) {
            Ok(templates) => out.extend(templates),
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    (out, errors)
}

/// Start of the expression ending at the end of `before` (text before the postfix dot): a chain of names,
/// `.`/`::`, calls and indexing (brackets skipped in pairs), and strings. `None` if
/// there is none.
// ponytail: text heuristic, `a + b.if` only takes `b` (JetBrains offers a choice);
// use tree-sitter nodes if a larger expression needs to be chosen.
fn postfix_expr(before: &[char]) -> Option<usize> {
    let mut i = before.len();
    while i > 0 {
        let c = before[i - 1];
        match c {
            ')' | ']' | '}' => {
                let open = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                let mut depth = 0;
                loop {
                    i = i.checked_sub(1)?;
                    if before[i] == c {
                        depth += 1;
                    } else if before[i] == open {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
            }
            '"' | '\'' | '`' => i = before[..i - 1].iter().rposition(|&d| d == c)?,
            ':' if i >= 2 && before[i - 2] == ':' => i -= 2,
            c if c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '?' | '!') => i -= 1,
            _ => break,
        }
    }
    // An expression does not start with a dot (e.g. `..range`).
    while before.get(i) == Some(&'.') {
        i += 1;
    }
    (i < before.len()).then_some(i)
}

/// Cursor position for template suggestions.
pub(super) struct Site {
    /// Line text from the start up to the cursor.
    line: Vec<char>,
    /// Start column of the word at the cursor.
    word: usize,
    /// Char offset of the line start in the document.
    line_start: usize,
    /// Plain templates are offered too (not from a trigger character).
    live: bool,
    /// Line indentation and one editor indentation unit.
    indent: String,
    unit: String,
}

/// Suggestions for the templates `templates` that apply to language `lang` at `site`: postfix if
/// the word is preceded by a dot and an expression, otherwise plain templates (if `site.live`).
fn template_items(templates: &[Template], lang: &str, site: &Site, vars: &dyn Fn(&str) -> Option<String>) -> Vec<CompletionItem> {
    let after_dot = site.word > 0 && site.line.get(site.word - 1) == Some(&'.');
    let expr_start = after_dot.then(|| postfix_expr(&site.line[..site.word - 1])).flatten();
    let applies = |t: &&Template| t.scope.as_ref().is_none_or(|s| s.iter().any(|l| l == lang));
    templates
        .iter()
        .filter(applies)
        .filter_map(|t| {
            let (start, expr) = match t.prefix.strip_prefix('.') {
                Some(_) => {
                    let s = expr_start?;
                    (s, Some(site.line[s..site.word - 1].iter().collect::<String>()))
                }
                None if site.live && !after_dot => (site.word, None),
                None => return None,
            };
            let name = t.prefix.trim_start_matches('.').to_string();
            // Continuation lines follow the cursor line's indentation; tabs in the body become the editor indentation unit.
            let body = t.body.replace('\t', &site.unit).replace('\n', &format!("\n{}", site.indent));
            let body = lsp::resolve_snippet_variables(&body, |n| if n == "EXPR" { expr.clone() } else { vars(n) });
            let (text, tabstops) = lsp::expand_snippet(&body);
            let detail = match expr {
                Some(_) => text.lines().next().unwrap_or_default().trim().to_string(),
                None => t.description.clone(),
            };
            Some(CompletionItem {
                label: name.clone(),
                detail,
                kind: SNIPPET_KIND,
                signature: String::new(),
                filter: name.clone(),
                // After server suggestions when the score is equal.
                sort: format!("~{name}"),
                start: site.line_start + start,
                docs: format!("```\n{text}\n```"),
                text,
                tabstops,
                additional: Vec::new(),
                raw: Value::Null,
                resolve: Resolve::Done,
                commit: Vec::new(),
                replace_tail: None,
                preselect: false,
                deprecated: false,
            })
        })
        .collect()
}

impl Workspace {
    /// User templates (`<config>/snippets`) plus built-in postfixes; read once, reread
    /// after a snippet file is saved from the editor.
    fn templates(&mut self) -> Rc<Vec<Template>> {
        if let Some(t) = &self.templates {
            return t.clone();
        }
        let (mut all, errors) = platform::config_dir().map(|d| load_dir(&d.join("snippets"))).unwrap_or_default();
        all.extend(builtin());
        for e in &errors {
            self.panel.log(&format!("Snippets: {e}"));
        }
        if let Some(e) = errors.first() {
            super::push_toast(&mut self.toasts, &mut self.next_toast, format!("Snippets: {e}").into());
        }
        let all = Rc::new(all);
        self.templates = Some(all.clone());
        all
    }

    /// The just-saved file is in the snippet folder: templates are reread when needed.
    pub(super) fn templates_saved(&mut self, path: &Path) {
        if platform::config_dir().is_some_and(|d| path.starts_with(d.join("snippets"))) {
            self.templates = None;
        }
    }

    /// Template suggestions at the cursor of `view`; `live` = plain templates too, not just postfix.
    // ponytail: date variables (`$CURRENT_YEAR`, ...), `$CLIPBOARD`, and `$UUID` are not filled yet
    // (left as is); add them in `vars` when needed.
    pub(super) fn template_completions(&mut self, view: &Entity<EditorView>, live: bool, cx: &mut Context<Self>) -> Vec<CompletionItem> {
        let templates = self.templates();
        let root = self.project.as_ref().map(|p| p.root.clone());
        let v = view.read(cx);
        let buffer = v.editor.buffer();
        let head = v.editor.primary().head;
        let line_no = buffer.char_to_line(head);
        let line_start = buffer.line_start(line_no);
        let full_line = buffer.line(line_no);
        let site = Site {
            line: buffer.slice(line_start, head).chars().collect(),
            word: v.word_range(head).start.clamp(line_start, head) - line_start,
            line_start,
            live,
            indent: full_line.chars().take_while(|c| *c == ' ' || *c == '\t').collect(),
            unit: v.indent_unit(),
        };
        let path = v.editor.path();
        let lang = path.as_deref().map_or_else(|| "plaintext".to_string(), lsp::language_id);
        let vars = |name: &str| -> Option<String> {
            let file = path.as_deref();
            let shown = |p: &Path| p.display().to_string();
            match name {
                "TM_FILENAME" => file?.file_name().map(|n| n.to_string_lossy().into()),
                "TM_FILENAME_BASE" => file?.file_stem().map(|n| n.to_string_lossy().into()),
                "TM_DIRECTORY" => file?.parent().map(shown),
                "TM_FILEPATH" => file.map(shown),
                "RELATIVE_FILEPATH" => file.map(|f| shown(root.as_deref().and_then(|r| f.strip_prefix(r).ok()).unwrap_or(f))),
                "TM_LINE_NUMBER" => Some((line_no + 1).to_string()),
                "TM_LINE_INDEX" => Some(line_no.to_string()),
                "TM_CURRENT_LINE" => Some(full_line.clone()),
                "TM_SELECTED_TEXT" => Some(String::new()),
                "WORKSPACE_NAME" => root.as_deref()?.file_name().map(|n| n.to_string_lossy().into()),
                "WORKSPACE_FOLDER" => root.as_deref().map(shown),
                _ => None,
            }
        };
        let mut items = template_items(&templates, &lang, &site, &vars);
        // Emmet: one suggestion containing the abbreviation expansion at the cursor, below other suggestions.
        if let Some(crate::emmet::Snippet { start, abbr, text, tabstops }) = crate::emmet::snippet_at(v, head, false) {
            let word = buffer.slice(v.word_range(head).start.clamp(start, head), head);
            items.push(CompletionItem {
                label: abbr,
                detail: crate::emmet::DETAIL.into(),
                kind: SNIPPET_KIND,
                signature: String::new(),
                filter: word,
                sort: "~~emmet".into(),
                start,
                docs: format!("```\n{text}\n```"),
                text,
                tabstops,
                additional: Vec::new(),
                raw: Value::Null,
                resolve: Resolve::Done,
                commit: Vec::new(),
                replace_tail: None,
                preselect: false,
                deprecated: false,
            });
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(line: &str, live: bool) -> Site {
        let chars: Vec<char> = line.chars().collect();
        let word = chars.iter().rposition(|c| !(c.is_alphanumeric() || *c == '_')).map_or(0, |p| p + 1);
        let indent = chars.iter().take_while(|c| **c == ' ').collect();
        Site { line: chars, word, line_start: 100, live, indent, unit: "  ".into() }
    }

    #[test]
    fn finds_postfix_expressions() {
        let expr = |s: &str| {
            let chars: Vec<char> = s.chars().collect();
            postfix_expr(&chars).map(|i| chars[i..].iter().collect::<String>())
        };
        assert_eq!(expr("let x = foo.bar(1, (2))[0]").as_deref(), Some("foo.bar(1, (2))[0]"));
        assert_eq!(expr("return a + std::env::args()").as_deref(), Some("std::env::args()"));
        assert_eq!(expr("print(\"a b\"").as_deref(), Some("\"a b\""));
        assert_eq!(expr("x = "), None);
        assert_eq!(expr("f(a").as_deref(), Some("a"), "stops at an unmatched opening bracket");
        assert_eq!(expr("bad)"), None);
    }

    #[test]
    fn parses_vscode_snippet_files() {
        let text = r#"{
            // JSONC comment
            "Log": { "prefix": ["log", "cl"], "body": ["console.log($1);", "$0"], "description": "Log it" },
            "Wrap": { "prefix": ".ok", "body": "Ok(${EXPR})", "scope": "rust, python" },
            "Empty": { "prefix": "x" }
        }"#;
        let lang = parse(text, Some("javascript")).unwrap();
        assert_eq!(lang.len(), 3, "one template per prefix, ones without a body skipped");
        assert_eq!(lang[0].body, "console.log($1);\n$0");
        assert!(lang.iter().all(|t| t.scope == Some(vec!["javascript".to_string()])));
        let global = parse(text, None).unwrap();
        assert_eq!(global[2].scope, Some(vec!["rust".to_string(), "python".to_string()]));
        assert_eq!(global[0].scope, None);
        assert!(parse("[1]", None).is_err());
    }

    #[test]
    fn builds_postfix_and_live_items() {
        let mut templates = builtin();
        templates.push(Template { scope: None, prefix: "hdr".into(), body: "// $TM_FILENAME\n\t$0".into(), description: "Header".into() });
        let vars = |n: &str| (n == "TM_FILENAME").then(|| "a.ts".to_string());

        let items = template_items(&templates, "typescript", &site("  const n = items.filter(f).le", true), &vars);
        let log = items.iter().find(|i| i.label == "log").expect("postfix .log");
        assert_eq!(log.text, "console.log(items.filter(f))");
        assert_eq!(log.start, 100 + "  const n = ".len());
        assert!(items.iter().all(|i| i.label != "hdr"), "after a dot is not a place for plain templates");

        let items = template_items(&templates, "typescript", &site("  if (ok).if", true), &vars);
        let wrapped = items.iter().find(|i| i.label == "if").unwrap();
        assert_eq!(wrapped.text, "if ((ok)) {\n    \n  }", "continuation lines follow indentation, tab becomes the unit");
        assert_eq!(wrapped.tabstops, vec![vec![16..16]]);

        let items = template_items(&templates, "typescript", &site("  hd", true), &vars);
        assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["hdr"]);
        assert_eq!(items[0].text, "// a.ts\n    ");
        assert!(template_items(&templates, "typescript", &site("  hd", false), &vars).is_empty(), "trigger character: no plain templates");
        assert!(template_items(&templates, "rust", &site("x.lo", true), &vars).is_empty(), "built-in JS postfixes do not apply in Rust");
    }
}
