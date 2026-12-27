//! Project-owned formatters (Prettier, Pint) for Format Document and `editor.formatOnSave`.
//! Chosen before the language server, like their VS Code extensions: the user's `editor.defaultFormatter`
//! (also per language `"[php]"`), then a formatter installed in the project. Projects with
//! `biome.json` don't use Prettier: the Biome server formats them. The result replaces the
//! whole document as a single edit (one undo step); errors are written to Output.
// ponytail: Pint runs on a copy of the file in a temp folder because Pint only formats files on
// disk.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use gpui::{Context, Entity, Task};
use serde_json::{Map, Value};

use super::Workspace;
use crate::editor_view::EditorView;

pub(super) const PRETTIER_ID: &str = "esbenp.prettier-vscode";
pub(super) const PINT_ID: &str = "open-southeners.laravel-pint";

/// `languageId`s formatted by Prettier if it is installed in the project.
const PRETTIER_LANGUAGES: &[&str] = &[
    "javascript", "javascriptreact", "typescript", "typescriptreact", "css", "scss", "less", "html", "json", "jsonc", "json5", "yaml",
    "markdown", "vue", "svelte", "graphql",
];

#[derive(Debug, PartialEq)]
pub(super) enum Formatter {
    /// Prettier CLI script (`bin` in the package.json of the project's `prettier` package).
    Prettier(PathBuf),
    /// `vendor/bin/pint` and its project root (where `pint.json` is).
    Pint { pint: PathBuf, root: PathBuf },
}

impl Formatter {
    fn name(&self) -> &'static str {
        match self {
            Formatter::Prettier(_) => "Prettier",
            Formatter::Pint { .. } => "Pint",
        }
    }
}

/// `editor.defaultFormatter` for `language`: the `"[language]"` block first, then the global one.
pub(super) fn default_formatter(other: &Map<String, Value>) -> Option<&str> {
    other.get("editor.defaultFormatter").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// External formatter for `path` (language `language`); `None` = use the language server.
pub(super) fn choose(path: &Path, language: &str, user: Option<&str>) -> Option<Formatter> {
    // Pint does not format Blade templates.
    let php = language == "php" && !path.to_string_lossy().to_ascii_lowercase().ends_with(".blade.php");
    match user {
        Some(PRETTIER_ID) => find_prettier(path),
        Some(PINT_ID) => find_pint(path),
        // Another formatter (usually a language server extension): let the server format.
        Some(_) => None,
        None if php => find_pint(path),
        // Biome projects are formatted by the Biome server (via the language server), not Prettier.
        None if uses_biome(path) => None,
        None => PRETTIER_LANGUAGES.contains(&language).then(|| find_prettier(path)).flatten(),
    }
}

/// There is a `biome.json(c)` in the file's folder or above it.
fn uses_biome(path: &Path) -> bool {
    path.ancestors().skip(1).any(|dir| dir.join("biome.json").is_file() || dir.join("biome.jsonc").is_file())
}

/// Nearest `node_modules/prettier` from the file's folder upwards.
fn find_prettier(path: &Path) -> Option<Formatter> {
    path.ancestors().skip(1).find_map(|dir| {
        let package = dir.join("node_modules").join("prettier");
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(package.join("package.json")).ok()?).ok()?;
        let bin = match &manifest["bin"] {
            Value::String(s) => s.as_str(),
            bins => bins["prettier"].as_str()?,
        };
        Some(Formatter::Prettier(package.join(bin)))
    })
}

/// Nearest `vendor/bin/pint` from the file's folder upwards.
fn find_pint(path: &Path) -> Option<Formatter> {
    path.ancestors().skip(1).find_map(|dir| {
        let pint = dir.join("vendor").join("bin").join("pint");
        pint.is_file().then(|| Formatter::Pint { pint, root: dir.to_path_buf() })
    })
}

/// Run `formatter` for document `path` containing `text`; the result is the new text, or an error message.
fn run(formatter: &Formatter, path: &Path, text: &str, node: Option<PathBuf>) -> Result<String, String> {
    match formatter {
        Formatter::Prettier(script) => {
            let node = node.map_or_else(|| "node".to_string(), |n| n.to_string_lossy().into_owned());
            let mut command = platform::background_command(&node);
            command.arg(script).arg("--stdin-filepath").arg(path);
            if let Some(dir) = path.parent() {
                command.current_dir(dir);
            }
            pipe(command, text)
        }
        Formatter::Pint { pint, root } => {
            let name = path.file_name().ok_or("file has no name")?;
            let dir = std::env::temp_dir().join(format!("tubruk-pint-{}", std::process::id()));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let copy = dir.join(name);
            std::fs::write(&copy, text).map_err(|e| e.to_string())?;
            let mut command = platform::background_command("php");
            command.arg(pint).arg(&copy).arg("--no-interaction").current_dir(root);
            let config = root.join("pint.json");
            if config.is_file() {
                command.arg("--config").arg(config);
            }
            let result = pipe(command, "").and_then(|_| std::fs::read_to_string(&copy).map_err(|e| e.to_string()));
            let _ = std::fs::remove_file(&copy);
            result
        }
    }
}

/// Run `command` with `input` on stdin; stdout on success, stderr (or stdout) on
/// failure.
fn pipe(mut command: std::process::Command, input: &str) -> Result<String, String> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("cannot start {:?}: {e}", command.get_program()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return String::from_utf8(out.stdout).map_err(|e| e.to_string());
    }
    let err = String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr }).trim().to_string();
    Err(if err.is_empty() { format!("exited with {}", out.status) } else { err })
}

/// A single edit (char range in `old`, replacement) that turns `old` into `new`: the common start and end
/// are left untouched, so a cursor outside the changed part stays in place.
fn minimal_edit(old: &str, new: &str) -> Option<(std::ops::Range<usize>, String)> {
    if old == new {
        return None;
    }
    let (a, b): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = a.iter().rev().zip(b.iter().rev()).take(max_suffix).take_while(|(x, y)| x == y).count();
    Some((prefix..a.len() - suffix, b[prefix..b.len() - suffix].iter().collect()))
}

impl Workspace {
    /// Format `view` with the project's formatter; `None` if there is none (use the language server).
    /// The task finishes after the result is applied (or fails).
    pub(super) fn external_format(&mut self, view: &Entity<EditorView>, cx: &mut Context<Self>) -> Option<Task<()>> {
        if !self.trusted {
            return None;
        }
        let v = view.read(cx);
        let editor = &v.editor;
        let path = editor.path()?;
        let user = default_formatter(&v.settings().other).map(str::to_string);
        let formatter = choose(&path, &lsp::language_id(&path), user.as_deref())?;
        let text = editor.buffer().rope().to_string();
        let version = editor.version();
        let node = platform::config_dir().and_then(|d| lsp::install::node(&d.join("servers")));
        let view = view.clone();
        Some(cx.spawn(async move |this, cx| {
            let (result, formatter) = cx
                .background_executor()
                .spawn(async move {
                    let result = run(&formatter, &path, &text, node);
                    (result, formatter)
                })
                .await;
            this.update(cx, |this, cx| match result {
                // The text changed again while waiting: the result is stale.
                Ok(_) if view.read(cx).editor.version() != version => {}
                Ok(formatted) => view.update(cx, |v, cx| {
                    let old = v.editor.buffer().rope().to_string();
                    v.apply_lsp_edits(minimal_edit(&old, &formatted.replace("\r\n", "\n")).into_iter().collect(), cx);
                }),
                Err(e) => this.panel.log(&format!("{} failed: {e}", formatter.name())),
            })
            .ok();
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_choice_then_project_formatter() {
        let base = std::env::temp_dir().join(format!("formatter-test-{}", std::process::id()));
        let web = base.join("web");
        let prettier = web.join("node_modules").join("prettier");
        std::fs::create_dir_all(&prettier).unwrap();
        std::fs::write(prettier.join("package.json"), r#"{"bin": "./bin/prettier.cjs"}"#).unwrap();
        let api = base.join("api");
        std::fs::create_dir_all(api.join("vendor").join("bin")).unwrap();
        std::fs::write(api.join("vendor").join("bin").join("pint"), "").unwrap();

        let ts = web.join("src").join("deep").join("a.ts");
        assert_eq!(choose(&ts, "typescript", None), Some(Formatter::Prettier(prettier.join("./bin/prettier.cjs"))), "from a subfolder");
        assert_eq!(choose(&ts, "rust", None), None, "a language Prettier does not format");
        assert_eq!(choose(&ts, "typescript", Some("vscode.typescript-language-features")), None, "the user choice wins");
        assert_eq!(choose(&api.join("app").join("A.php"), "php", None), Some(Formatter::Pint { pint: api.join("vendor").join("bin").join("pint"), root: api.clone() }));
        assert_eq!(choose(&api.join("v.blade.php"), "php", None), None, "Pint is not for Blade");
        assert_eq!(choose(&api.join("A.php"), "php", Some(PRETTIER_ID)), None, "Prettier is not installed in the PHP project");
        assert_eq!(choose(&base.join("x.ts"), "typescript", None), None, "no project formatter");
        std::fs::write(web.join("biome.json"), "{}").unwrap();
        assert_eq!(choose(&ts, "typescript", None), None, "Biome project: formatted via the Biome server");
        assert_eq!(choose(&ts, "typescript", Some(PRETTIER_ID)), Some(Formatter::Prettier(prettier.join("./bin/prettier.cjs"))), "unless the user chooses Prettier");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn edit_touches_only_the_changed_part() {
        assert_eq!(minimal_edit("a;\nb\n", "a;\nb\n"), None);
        assert_eq!(minimal_edit("let x=1\nfoo()\n", "let x = 1\nfoo()\n"), Some((5..6, " = ".into())));
        assert_eq!(minimal_edit("aa", "aaa"), Some((2..2, "a".into())), "start and end are not counted twice");
        assert_eq!(minimal_edit("é;", "é"), Some((1..2, String::new())), "char offsets, not bytes");
    }

    #[test]
    fn default_formatter_per_language() {
        let s: settings::Settings = serde_json::from_value(json!({"editor.defaultFormatter": PRETTIER_ID, "[php]": {"editor.defaultFormatter": PINT_ID}})).unwrap();
        assert_eq!(default_formatter(&s.for_language("php").other), Some(PINT_ID));
        assert_eq!(default_formatter(&s.for_language("css").other), Some(PRETTIER_ID));
        assert_eq!(default_formatter(&Map::new()), None);
    }
}
