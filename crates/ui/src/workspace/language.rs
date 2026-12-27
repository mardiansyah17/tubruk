//! Workspace-owned language servers: starts servers per `lsp.servers` in settings,
//! syncs open documents (didOpen/didChange/didSave/didClose), then forwards
//! diagnostics, hover, definition, references, completion, signature help, code action, rename,
//! and formatting to the editor.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use editor::Buffer;
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{App, Context, Entity, EntityId, Task, WeakEntity, Window};
use serde_json::{Value, json};

use super::{Item, Workspace, problems, server_config};
use crate::EditorView;
use crate::editor_view::{CompletionItem, Diagnostic, EditorEvent, Inlay, Resolve, Severity, Signature, collect_words, word_completion};

/// Notification from a server's reader thread: (server id, method, params).
type Note = (u64, String, Value);

/// A server that dies after running is restarted, unless it has already died `MAX_CRASHES` times
/// within `CRASH_WINDOW` (VS Code's numbers).
const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(180);

/// Breadcrumb symbols of files this small (±5 thousand lines, query ±15 ms) are computed directly when
/// the editor is shown; larger ones on the background executor.
const SYNC_OUTLINE_CHARS: usize = 200_000;

pub(super) struct Lsp {
    /// Running servers by name (`lsp.servers`).
    pub(super) servers: HashMap<String, Server>,
    next_id: u64,
    /// Documents already seen: their servers (if any) and the version last sent.
    docs: HashMap<PathBuf, Doc>,
    /// Last raw `diagnostics` per file, merged from all servers.
    diagnostics: HashMap<PathBuf, Value>,
    /// Raw `diagnostics` per file per server; one server's publish replaces only its own.
    server_diagnostics: HashMap<PathBuf, BTreeMap<String, Value>>,
    /// `diagnostics` as the Problems panel list (sorted by path then position).
    pub(super) problems: Vec<problems::Problem>,
    /// `diagnostics` changed since `problems` and `counts` were built (see [`Lsp::refresh_problems`]).
    problems_stale: bool,
    /// (errors, warnings) in `diagnostics`.
    counts: (usize, usize),
    /// Servers that failed to start or stopped; not retried until restarted.
    failed: HashSet<String>,
    /// Package folders (`lsp::install::Package::dir`) being downloaded.
    installing: HashSet<&'static str>,
    /// Servers whose program on PATH died before answering `initialize` (e.g. a rustup proxy
    /// without its component); the editor's downloaded version is used next.
    broken_on_path: HashSet<String>,
    /// Server death times by name, for the automatic restart limit.
    crashes: HashMap<String, Vec<Instant>>,
    /// Progress currently running (server installation, indexing), shown as a toast with
    /// a progress bar. Its full history is in the Output tab.
    pub(super) progress: Option<Progress>,
    /// Progress toast minimized by the user into a status bar item; stays that way (also for later
    /// progress) until that item is clicked.
    pub(super) progress_minimized: bool,
    /// Exit animation of the just-minimized progress toast.
    pub(super) progress_minimizing: Option<crate::anim::Closing<()>>,
    /// Progress toast that just finished, still drawn briefly while fading out.
    pub(super) progress_fade: crate::anim::Fade<Progress>,
    tx: UnboundedSender<Note>,
    _notes: Task<()>,
    /// Symbol occurrence highlight: the last requested (view, cursor, version), the view currently
    /// highlighted, and its request.
    highlight_key: Option<(EntityId, usize, u64)>,
    highlight_view: Option<WeakEntity<EditorView>>,
    highlight_task: Option<Task<()>>,
    /// Linked editing: the last (view, cursor, version) whose ranges were requested, the position
    /// forced by Start Linked Editing (Ctrl+Shift+F2) even when `editor.linkedEditing` is off, and its request.
    linked_key: Option<(EntityId, usize, u64)>,
    linked_force: Option<(EntityId, usize, u64)>,
    linked_task: Option<Task<()>>,
    /// Last color picker `textDocument/colorPresentation` request; replaced (cancelled)
    /// by the next color change.
    color_task: Option<Task<()>>,
    /// Lightbulb: key of the position whose code actions were last requested, the editor holding
    /// the lightbulb, and its request.
    lightbulb_key: Option<(EntityId, usize, u64, usize)>,
    lightbulb_view: Option<WeakEntity<EditorView>>,
    lightbulb_task: Option<Task<()>>,
    /// Last completion, hover, and signature help requests; replaced (cancelled) by the
    /// next request.
    completion: Option<Task<()>>,
    hover: Option<Task<()>>,
    signature: Option<Task<()>>,
    /// `completionItem/resolve` of the highlighted suggestion.
    resolve: Option<Task<()>>,
    /// Diagnostic pull per file, after a short pause since the last change.
    pulls: HashMap<PathBuf, Task<()>>,
    /// Breadcrumb symbols per visible editor.
    pub(super) outlines: HashMap<EntityId, Outline>,
    /// Semantic tokens and inlay hints per visible editor.
    pub(super) semantic: super::semantic::SemanticViews,
    pub(super) lenses: super::lens::LensViews,
    inlays: HashMap<EntityId, InlayState>,
    /// Color boxes per visible editor.
    colors: HashMap<EntityId, ColorState>,
    /// Folding ranges (`textDocument/foldingRange`) per view, same pattern as `colors`.
    folds: HashMap<EntityId, ColorState>,
    /// Documents opened for Claude tools without a tab: (path, content from disk, version). Sent to the
    /// server like a regular tab; the least recently used are dropped (didClose) via `HIDDEN_DOCS`.
    hidden: Vec<(PathBuf, Buffer, u64)>,
    next_hidden_version: u64,
}

/// Limit on hidden documents for Claude tools.
const HIDDEN_DOCS: usize = 8;

/// Symbols of one document with full ranges (char offsets), for the breadcrumb.
#[derive(Default)]
pub(super) struct Outline {
    /// `Editor::version` last processed (or currently being requested from the server).
    version: Option<u64>,
    pub(super) symbols: Vec<OutlineSymbol>,
    task: Option<Task<()>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct OutlineSymbol {
    pub(super) name: String,
    /// LSP `SymbolKind`.
    pub(super) kind: u64,
    pub(super) range: Range<usize>,
}

/// Symbols enclosing `offset`, from outermost to innermost.
pub(super) fn crumbs(symbols: &[OutlineSymbol], offset: usize) -> Vec<&OutlineSymbol> {
    let mut out: Vec<_> = symbols.iter().filter(|s| s.range.start <= offset && offset < s.range.end).collect();
    out.sort_by_key(|s| (s.range.start, Reverse(s.range.end)));
    out
}

/// `textDocument/documentSymbol` result → symbols with their full range (not the name range).
fn outline_symbols(buffer: &Buffer, result: &Value) -> Vec<OutlineSymbol> {
    fn walk(buffer: &Buffer, list: &Value, out: &mut Vec<OutlineSymbol>) {
        for s in list.as_array().map(Vec::as_slice).unwrap_or_default() {
            let r = s.get("range").or(s["location"].get("range")).and_then(|r| range(buffer, r));
            if let (Some(name), Some(r)) = (s["name"].as_str(), r) {
                out.push(OutlineSymbol { name: name.into(), kind: s["kind"].as_u64().unwrap_or(0), range: r });
            }
            if let Some(children) = s.get("children") {
                walk(buffer, children, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(buffer, result, &mut out);
    out
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Progress {
    pub(super) title: String,
    /// Last detail: e.g. `2801 of 13840 files`, or an npm output line.
    pub(super) message: String,
    /// 0-100; `None` = no percentage (bar moves back and forth).
    pub(super) percentage: Option<u32>,
}

impl Progress {
    fn new(title: impl Into<String>, message: impl Into<String>, percentage: Option<u32>) -> Self {
        Self { title: title.into(), message: message.into(), percentage: percentage.map(|p| p.min(100)) }
    }
}

/// Progress title for the toast: prefixed with the server name if the title doesn't mention it yet
/// (rust-analyzer's `Indexing` → `rust-analyzer: Indexing`).
fn progress_title(server: &str, title: &str) -> String {
    match title.to_lowercase().contains(&server.to_lowercase()) {
        true => title.to_string(),
        false => format!("{server}: {title}"),
    }
}

/// Servers started for `path` in project `root` from `configs`: their project conditions are met
/// (or already running), and not replaced by another active server (Deno replaces TypeScript).
fn active_servers(mut configs: Vec<settings::ServerCommand>, running: impl Fn(&str) -> bool, root: &Path, path: &Path) -> Vec<settings::ServerCommand> {
    configs.retain(|c| running(&c.name) || c.activation.matches(root, path));
    let replaced: Vec<&str> = configs.iter().filter_map(|c| c.replaces).collect();
    configs.retain(|c| !replaced.contains(&c.name.as_str()));
    configs
}

/// Workspace root for servers started because of `path`. With a project folder → always that
/// folder, even if `path` is a leftover tab of the previous project that happened to be reopened first (otherwise
/// this project's server also gets rooted in another folder and all its symbols are "undefined").
/// ponytail: one server per name for one root; files outside the project use the same server
/// (limited analysis). Need a server per project → key `lsp.servers` by (name, root).
fn server_root(project: Option<&Path>, path: &Path) -> PathBuf {
    match project {
        Some(root) => root.to_path_buf(),
        None => path.parent().map(Path::to_path_buf).unwrap_or_default(),
    }
}

/// Server capability for request `method`; `None` = not tied to a provider (sent to the main
/// server).
fn provider_for(method: &str) -> Option<&'static str> {
    Some(match method.strip_prefix("textDocument/").unwrap_or(method) {
        "hover" => "hoverProvider",
        "completion" => "completionProvider",
        "signatureHelp" => "signatureHelpProvider",
        "definition" => "definitionProvider",
        "declaration" => "declarationProvider",
        "typeDefinition" => "typeDefinitionProvider",
        "implementation" => "implementationProvider",
        "references" => "referencesProvider",
        "documentHighlight" => "documentHighlightProvider",
        "documentSymbol" => "documentSymbolProvider",
        "codeAction" => "codeActionProvider",
        "codeLens" => "codeLensProvider",
        "formatting" => "documentFormattingProvider",
        "rangeFormatting" => "documentRangeFormattingProvider",
        "onTypeFormatting" => "documentOnTypeFormattingProvider",
        "rename" | "prepareRename" => "renameProvider",
        "inlayHint" => "inlayHintProvider",
        "documentColor" => "colorProvider",
        "foldingRange" => "foldingRangeProvider",
        "linkedEditingRange" => "linkedEditingRangeProvider",
        "prepareCallHierarchy" | "callHierarchy/incomingCalls" | "callHierarchy/outgoingCalls" => "callHierarchyProvider",
        "prepareTypeHierarchy" | "typeHierarchy/supertypes" | "typeHierarchy/subtypes" => "typeHierarchyProvider",
        m if m.starts_with("semanticTokens/") => "semanticTokensProvider",
        _ => return None,
    })
}

/// Location requests retried on the next server if the first server answers empty.
const LOCATION_FALLBACK: &[&str] = &[
    "textDocument/definition",
    "textDocument/declaration",
    "textDocument/typeDefinition",
    "textDocument/implementation",
    "textDocument/references",
];

/// Extra servers preferred for formatting: the project formatter (Biome) and the Python formatter
/// (Ruff; pyright doesn't format), like the `editor.defaultFormatter` their extensions suggest.
const FORMATTERS: &[&str] = &["biome", "ruff"];

/// Key in server results (completion suggestions, code actions) recording the origin server, so
/// resolve and execution go back to that server. Removed before sending to a server.
const ORIGIN: &str = "$tubrukServer";

/// Mark `value` (object) as coming from server `name`.
fn tag_origin(value: &mut Value, name: &str) {
    if let Some(o) = value.as_object_mut() {
        o.insert(ORIGIN.into(), name.into());
    }
}

/// Origin server of `value` and a copy without that mark (to send to the server).
fn split_origin(value: &Value) -> (Option<String>, Value) {
    let mut clean = value.clone();
    let origin = clean.as_object_mut().and_then(|o| o.remove(ORIGIN)).and_then(|v| v.as_str().map(str::to_string));
    (origin, clean)
}

/// Merged diagnostics of all servers for one file.
fn merge_diagnostics(per_server: &BTreeMap<String, Value>) -> Value {
    Value::Array(per_server.values().filter_map(Value::as_array).flatten().cloned().collect())
}

/// Hover text of several servers: empty ones and exact duplicates are dropped, the rest separated by a rule.
fn merge_hovers(texts: Vec<String>) -> String {
    let mut out: Vec<String> = Vec::new();
    for text in texts {
        if !text.is_empty() && !out.contains(&text) {
            out.push(text);
        }
    }
    out.join("\n\n---\n\n")
}

pub(super) struct Server {
    id: u64,
    pub(super) client: lsp::Client,
    /// Project folder the server runs in (`server_root`).
    root: PathBuf,
    /// Program taken from PATH and the editor can download a replacement.
    replaceable: bool,
    /// File patterns the server wants to be notified about (`workspace/didChangeWatchedFiles`).
    watchers: Vec<FileWatcher>,
    started: Instant,
    /// `$/progress` tokens not yet `end`ed (e.g. indexing): title and start time.
    busy: HashMap<String, (String, Instant)>,
    /// The server has sent `publishDiagnostics`: its diagnostics are not pulled.
    pushes: bool,
    /// `textDocument/diagnostic` rejected by the server (e.g. the CSS server in push mode).
    pull_failed: bool,
}

impl Server {
    /// This server's diagnostics are requested (`textDocument/diagnostic`), not awaited. The ESLint server
    /// only supports pull. Other servers (rust-analyzer, CSS) also advertise pull even though the editor
    /// doesn't declare support for it, yet still send push; pulling stops as soon as the first push
    /// arrives or the pull is rejected.
    /// ponytail: the editor doesn't declare `textDocument.diagnostic` in `initialize`, so servers
    /// that follow client capabilities still use push.
    fn pulls(&self) -> bool {
        !self.pushes && !self.pull_failed && self.client.supports("diagnosticProvider")
    }

    /// Still warming up: just started (`WARMUP`) or sending progress (e.g. indexing).
    fn is_busy(&self) -> bool {
        self.started.elapsed() < WARMUP || !self.busy.is_empty()
    }
}

/// A newly started server is considered still warming up for this long, even without sending progress.
const WARMUP: Duration = Duration::from_secs(5);

/// `$/progress` progress is only shown (toast) and logged if still running after this long.
const PROGRESS_DELAY: Duration = Duration::from_millis(500);

/// Title of the progress in `busy` that has been running at least `PROGRESS_DELAY` at `now`.
fn shown_progress(busy: &HashMap<String, (String, Instant)>, now: Instant) -> Option<&str> {
    busy.values().find(|(_, since)| now.duration_since(*since) >= PROGRESS_DELAY).map(|(title, _)| title.as_str())
}

/// How long to wait for a busy server before an empty completion is re-requested.
const COMPLETION_RETRY: Duration = Duration::from_secs(30);

/// One pattern from `client/registerCapability` for `workspace/didChangeWatchedFiles`.
struct FileWatcher {
    /// Registration id, for `client/unregisterCapability`.
    id: String,
    glob: globset::GlobMatcher,
    /// `WatchKind`: 1 = created, 2 = changed, 4 = deleted.
    kind: u64,
}

struct Doc {
    /// Servers that have received `didOpen` for this document, main server first.
    servers: Vec<String>,
    /// The servers for this document must be looked up again: new document, server finished installing, or
    /// server stopped and restarted.
    reopen: bool,
    /// `Editor::version` last sent.
    version: u64,
    /// Text last sent (cheap rope clone), baseline for incremental didChange.
    sent: Buffer,
    /// LSP version number (incremented on each didChange).
    lsp_version: i64,
}

/// Color boxes of one view: (text version, number of color servers) last requested, and
/// its request.
#[derive(Default)]
struct ColorState {
    asked: Option<(u64, usize)>,
    task: Option<Task<()>>,
}

/// Inlay hints of one view: text version and line range already requested, and its request.
#[derive(Default)]
struct InlayState {
    asked: Option<(u64, Range<usize>)>,
    task: Option<Task<()>>,
}

impl Lsp {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let (tx, mut rx) = unbounded::<Note>();
        let notes = cx.spawn_in(window, async move |this, cx| {
            // Piled-up notifications (e.g. diagnostics for many files) are processed in one update,
            // so they trigger only one render.
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(note) = rx.try_recv() {
                    batch.push(note);
                }
                let update = this.update_in(cx, |this, window, cx| {
                    for (id, method, params) in batch {
                        this.lsp_notification(id, &method, params, window, cx);
                    }
                    this.lsp.refresh_problems();
                });
                if update.is_err() {
                    break;
                }
            }
        });
        Self {
            servers: HashMap::new(),
            next_id: 0,
            docs: HashMap::new(),
            diagnostics: HashMap::new(),
            server_diagnostics: HashMap::new(),
            problems: Vec::new(),
            problems_stale: false,
            counts: (0, 0),
            failed: HashSet::new(),
            installing: HashSet::new(),
            broken_on_path: HashSet::new(),
            crashes: HashMap::new(),
            highlight_key: None,
            highlight_view: None,
            lightbulb_key: None,
            lightbulb_view: None,
            lightbulb_task: None,
            highlight_task: None,
            linked_key: None,
            linked_force: None,
            linked_task: None,
            color_task: None,
            progress: None,
            progress_minimized: false,
            progress_minimizing: None,
            progress_fade: Default::default(),
            tx,
            _notes: notes,
            completion: None,
            hover: None,
            signature: None,
            resolve: None,
            pulls: HashMap::new(),
            outlines: HashMap::new(),
            semantic: HashMap::new(),
            lenses: HashMap::new(),
            inlays: HashMap::new(),
            colors: HashMap::new(),
            folds: HashMap::new(),
            hidden: Vec::new(),
            // Version space separate from `Editor::version` (which starts at 0).
            next_hidden_version: u64::MAX / 2,
        }
    }

    /// Number of errors and warnings across all files.
    pub(super) fn counts(&self) -> (usize, usize) {
        self.counts
    }

    /// Rebuild what is derived from `diagnostics` (Problems list, counts) if they changed. Once per batch
    /// of notifications, not per file: a build publishes diagnostics for many files at once.
    fn refresh_problems(&mut self) {
        if std::mem::take(&mut self.problems_stale) {
            self.problems = problems::problems(&self.diagnostics);
            self.counts = diagnostic_counts(&self.diagnostics);
        }
    }

    pub(super) fn is_running(&self) -> bool {
        !self.servers.is_empty()
    }
}

/// (errors, warnings) in raw diagnostics per file; no severity counts as an error.
fn diagnostic_counts(all: &HashMap<PathBuf, Value>) -> (usize, usize) {
    let mut counts = (0, 0);
    for d in all.values().filter_map(Value::as_array).flatten() {
        match d["severity"].as_u64() {
            Some(1) | None => counts.0 += 1,
            Some(2) => counts.1 += 1,
            _ => {}
        }
    }
    counts
}

// ---------- LSP position & content conversion ----------

pub(super) fn position(buffer: &Buffer, offset: usize) -> Value {
    let (line, character) = buffer.offset_to_utf16(offset);
    json!({"line": line, "character": character})
}

fn offset(buffer: &Buffer, p: &Value) -> Option<usize> {
    Some(buffer.offset_from_utf16(p["line"].as_u64()? as usize, p["character"].as_u64()? as usize))
}

pub(super) fn range(buffer: &Buffer, r: &Value) -> Option<Range<usize>> {
    let start = offset(buffer, &r["start"])?;
    Some(start..offset(buffer, &r["end"])?.max(start))
}

pub(super) fn navigation_range(buffer: &Buffer, r: &Value) -> Option<Range<usize>> {
    range(buffer, r).or_else(|| {
        let start = offset(buffer, &r["start"])?;
        Some(start..start)
    })
}

/// `TextEdit[]` → char offset edits. Server text may use CRLF; the rope only has `\n`.
pub(super) fn text_edits(buffer: &Buffer, edits: &Value) -> Vec<(Range<usize>, String)> {
    let edits = edits.as_array().map(Vec::as_slice).unwrap_or_default();
    edits
        .iter()
        .filter_map(|e| Some((range(buffer, &e["range"])?, e["newText"].as_str()?.replace("\r\n", "\n"))))
        .collect()
}

fn diagnostics(buffer: &Buffer, raw: &Value) -> Vec<Diagnostic> {
    let raw = raw.as_array().map(Vec::as_slice).unwrap_or_default();
    raw.iter()
        .filter_map(|d| {
            let severity = match d["severity"].as_u64() {
                Some(1) | None => Severity::Error,
                Some(2) => Severity::Warning,
                Some(3) => Severity::Info,
                Some(4) => Severity::Hint,
                _ => return None,
            };
            let mut message = d["message"].as_str()?.to_string();
            if let Some(source) = d["source"].as_str() {
                message = format!("{message} ({source})");
            }
            let tags = d["tags"].as_array().map(Vec::as_slice).unwrap_or_default();
            let tag = |t: u64| tags.iter().any(|v| v.as_u64() == Some(t));
            Some(Diagnostic { range: range(buffer, &d["range"])?, severity, message, unnecessary: tag(1), deprecated: tag(2) })
        })
        .collect()
}

/// Diagnostics for Claude in the shape used by the VS Code extension:
/// `[{uri, diagnostics: [{message, severity: "Error", range, source?, code?}]}]`, sorted by path;
/// files without diagnostics are skipped. `only` = a single file.
fn diagnostics_report(all: &HashMap<PathBuf, Value>, only: Option<&Path>) -> Value {
    let mut files: Vec<(&PathBuf, &Vec<Value>)> = all
        .iter()
        .filter(|(path, _)| only.is_none_or(|o| o == path.as_path()))
        .filter_map(|(path, raw)| Some((path, raw.as_array().filter(|d| !d.is_empty())?)))
        .collect();
    files.sort_by_key(|(path, _)| *path);
    files
        .into_iter()
        .map(|(path, raw)| {
            let diagnostics: Vec<Value> = raw
                .iter()
                .map(|d| {
                    let severity = match d["severity"].as_u64() {
                        Some(1) | None => "Error",
                        Some(2) => "Warning",
                        Some(3) => "Information",
                        _ => "Hint",
                    };
                    let mut out = json!({"message": d["message"], "severity": severity, "range": d["range"]});
                    for key in ["source", "code"] {
                        if !d[key].is_null() {
                            out[key] = d[key].clone();
                        }
                    }
                    out
                })
                .collect();
            json!({"uri": lsp::path_to_uri(path), "diagnostics": diagnostics})
        })
        .collect()
}

/// Hover content (`MarkupContent`, `MarkedString`, or a list of them) as text/markdown.
pub(super) fn hover_text(contents: &Value) -> String {
    match contents {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(hover_text).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n"),
        Value::Object(o) => match (o.get("language").and_then(Value::as_str), o.get("value").and_then(Value::as_str)) {
            (Some(lang), Some(value)) => format!("```{lang}\n{value}\n```"),
            (None, Some(value)) => value.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    }
    .trim()
    .to_string()
}

/// `textDocument/completion` result (list or `CompletionList`) → suggestions and whether
/// the list is incomplete. `word_start`: start of the word at the cursor, used when a suggestion
/// carries no `textEdit`.
fn completion_items(buffer: &Buffer, result: &Value, word_start: usize) -> (Vec<CompletionItem>, bool) {
    let (items, incomplete) = match result {
        Value::Array(items) => (items.as_slice(), false),
        Value::Object(list) => (
            list.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default(),
            list.get("isIncomplete").and_then(Value::as_bool).unwrap_or(false),
        ),
        _ => (&[][..], false),
    };
    let items = items
        .iter()
        .filter_map(|item| {
            let label = item["label"].as_str()?.to_string();
            let edit = &item["textEdit"];
            // `InsertReplaceEdit` has `insert`/`replace`; take `insert` like VS Code.
            let edit_range = edit.get("range").or_else(|| edit.get("insert"));
            let (start, raw) = match (edit_range, edit["newText"].as_str()) {
                (Some(r), Some(text)) => (offset(buffer, &r["start"])?, text.to_string()),
                _ => (word_start, item["insertText"].as_str().unwrap_or(&label).to_string()),
            };
            let raw = raw.replace("\r\n", "\n");
            // `InsertReplaceEdit`: replace mode also overwrites up to the end of `replace`; a plain `TextEdit`
            // is the same in both modes.
            let replace_tail = match (edit.get("insert"), edit.get("replace"), edit.get("range")) {
                (Some(i), Some(r), _) => Some(match (offset(buffer, &r["end"]), offset(buffer, &i["end"])) {
                    (Some(r), Some(i)) => r.saturating_sub(i),
                    _ => 0,
                }),
                (_, _, Some(_)) => Some(0),
                _ => None,
            };
            let (text, tabstops) = match item["insertTextFormat"].as_u64() {
                Some(2) => lsp::expand_snippet(&raw),
                _ => {
                    let n = raw.chars().count();
                    (raw, vec![vec![n..n]])
                }
            };
            let details = &item["labelDetails"];
            let detail = item["detail"].as_str().or(details["description"].as_str()).unwrap_or("");
            Some(CompletionItem {
                filter: item["filterText"].as_str().unwrap_or(&label).to_string(),
                sort: item["sortText"].as_str().unwrap_or(&label).to_string(),
                detail: detail.lines().next().unwrap_or("").to_string(),
                kind: item["kind"].as_u64().unwrap_or(1),
                signature: details["detail"].as_str().unwrap_or("").to_string(),
                label,
                start,
                text,
                tabstops,
                additional: text_edits(buffer, &item["additionalTextEdits"]),
                docs: hover_text(&item["documentation"]),
                raw: item.clone(),
                resolve: Resolve::Unresolved,
                commit: item["commitCharacters"]
                    .as_array()
                    .map(|chars| chars.iter().filter_map(|c| c.as_str()?.chars().next()).collect())
                    .unwrap_or_default(),
                replace_tail,
                preselect: item["preselect"] == true,
                deprecated: item["deprecated"] == true
                    || item["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t.as_u64() == Some(1))),
            })
        })
        .collect();
    (items, incomplete)
}

/// Locations from a `textDocument/definition` or `references` result (`Location`, `Location[]`,
/// or `LocationLink[]`): path and range (raw, in LSP positions).
pub(super) fn locations(result: &Value) -> Vec<(PathBuf, Value)> {
    let list = match result {
        Value::Array(list) => list.as_slice(),
        Value::Null => &[],
        other => std::slice::from_ref(other),
    };
    list.iter()
        .filter_map(|loc| {
            let uri = loc["uri"].as_str().or(loc["targetUri"].as_str())?;
            let range = loc.get("targetSelectionRange").or(loc.get("range"))?;
            Some((lsp::uri_to_path(uri)?, range.clone()))
        })
        .collect()
}

/// Target of a "Go to ..." command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GoTo {
    Definition,
    Declaration,
    TypeDefinition,
    Implementation,
}

impl GoTo {
    /// LSP method, its server capability, and a name for messages.
    pub(super) fn request(self) -> (&'static str, &'static str, &'static str) {
        match self {
            GoTo::Definition => ("textDocument/definition", "definitionProvider", "Definition"),
            GoTo::Declaration => ("textDocument/declaration", "declarationProvider", "Declaration"),
            GoTo::TypeDefinition => ("textDocument/typeDefinition", "typeDefinitionProvider", "Type Definition"),
            GoTo::Implementation => ("textDocument/implementation", "implementationProvider", "Implementation"),
        }
    }

    /// Picker title when there is more than one result.
    fn plural(self) -> &'static str {
        match self {
            GoTo::Definition => "Definitions",
            GoTo::Declaration => "Declarations",
            GoTo::TypeDefinition => "Type Definitions",
            GoTo::Implementation => "Implementations",
        }
    }
}

/// One symbol for the `@`/`#` picker: name, LSP `SymbolKind`, its container (class, module), file,
/// and raw LSP range (the name range if present).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SymbolEntry {
    pub(super) name: String,
    pub(super) kind: u64,
    pub(super) container: String,
    pub(super) path: PathBuf,
    pub(super) range: Value,
}

/// `textDocument/documentSymbol` result (nested `DocumentSymbol[]` of `path`) or
/// `workspace/symbol` (`SymbolInformation[]`/`WorkspaceSymbol[]` with `location`) → flat
/// list, parent before its children.
pub(super) fn symbol_entries(result: &Value, path: Option<&Path>) -> Vec<SymbolEntry> {
    fn walk(list: &Value, container: &str, path: Option<&Path>, out: &mut Vec<SymbolEntry>) {
        for s in list.as_array().map(Vec::as_slice).unwrap_or_default() {
            let Some(name) = s["name"].as_str() else { continue };
            let (file, range) = match s.get("location") {
                Some(loc) => {
                    // `WorkspaceSymbol` may lack a range (resolved later): start of file.
                    let start = json!({"line": 0, "character": 0});
                    let range = loc.get("range").cloned().unwrap_or_else(|| json!({"start": start, "end": start}));
                    (loc["uri"].as_str().and_then(lsp::uri_to_path), range)
                }
                None => (path.map(Path::to_path_buf), s.get("selectionRange").or(s.get("range")).cloned().unwrap_or_default()),
            };
            let Some(file) = file else { continue };
            let container = s["containerName"].as_str().unwrap_or(container).to_string();
            out.push(SymbolEntry { name: name.into(), kind: s["kind"].as_u64().unwrap_or(0), container, path: file, range });
            if let Some(children) = s.get("children") {
                walk(children, name, path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(result, "", path, &mut out);
    out
}

/// `@definition.<kind>` kind from `tags.scm` → LSP `SymbolKind`.
pub(super) fn tag_kind(kind: &str) -> u64 {
    match kind {
        "module" => 2,
        "class" | "type" => 5,
        "impl" => 19,
        "method" => 6,
        "interface" => 11,
        "function" | "macro" => 12,
        "constant" => 14,
        _ => 13,
    }
}

/// Tree-sitter symbols of document `editor` (of `path`) as `SymbolEntry`.
pub(super) fn outline_entries(editor: &editor::Editor, path: &Path) -> Vec<SymbolEntry> {
    let symbols = editor.symbols();
    let buffer = editor.buffer();
    symbols
        .iter()
        .map(|s| SymbolEntry {
            name: s.name.clone(),
            kind: tag_kind(s.kind),
            container: s.parent.map(|i| symbols[i].name.clone()).unwrap_or_default(),
            path: path.to_path_buf(),
            range: json!({"start": position(&buffer, s.name_range.start), "end": position(&buffer, s.name_range.end)}),
        })
        .collect()
}

/// Byte offset in `s` for `units` UTF-16 code units from the start.
pub(super) fn utf16_to_byte(s: &str, units: usize) -> Option<usize> {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= units {
            return Some(i);
        }
        n += c.len_utf16();
    }
    (n >= units).then_some(s.len())
}

/// `textDocument/signatureHelp` result → active signature, its active parameter, and documentation
/// (parameter first, then function). `None` if the server gives no signature.
fn signature(result: &Value) -> Option<Signature> {
    let sigs = result["signatures"].as_array()?;
    let sig = sigs.get(result["activeSignature"].as_u64().unwrap_or(0) as usize).or(sigs.first())?;
    let label = sig["label"].as_str()?.to_string();
    let index = sig["activeParameter"].as_u64().or(result["activeParameter"].as_u64()).unwrap_or(0);
    let param = &sig["parameters"][index as usize];
    let active = match &param["label"] {
        // The parameter name is searched after `(` so it doesn't match the function name.
        Value::String(p) => {
            let from = label.find('(').map_or(0, |i| i + 1);
            label[from..].find(p.as_str()).map(|i| from + i..from + i + p.len())
        }
        Value::Array(r) => (|| {
            let (a, b) = (r.first()?.as_u64()? as usize, r.get(1)?.as_u64()? as usize);
            Some(utf16_to_byte(&label, a)?..utf16_to_byte(&label, b)?)
        })(),
        _ => None,
    };
    let doc = [&param["documentation"], &sig["documentation"]]
        .into_iter()
        .map(hover_text)
        .filter(|d| !d.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    // ponytail: markdown is shown as plain text; code block fence lines are dropped.
    let doc = doc.lines().filter(|l| !l.trim_start().starts_with("```")).collect::<Vec<_>>().join("\n");
    Some(Signature { label, active, doc: doc.trim().to_string() })
}

/// `textDocument/inlayHint` result → inlays at `buffer` offsets. The label is a string or
/// `InlayHintLabelPart` pieces; `paddingLeft/Right` become spaces.
fn inlays(buffer: &Buffer, result: &Value) -> Vec<Inlay> {
    let hints = result.as_array().map(Vec::as_slice).unwrap_or_default();
    hints
        .iter()
        .filter_map(|h| {
            let pad = |key: &str| if h[key] == true { " " } else { "" };
            let parts: Vec<&Value> = match &h["label"] {
                Value::String(_) => vec![h],
                Value::Array(parts) => parts.iter().collect(),
                _ => return None,
            };
            let mut text = pad("paddingLeft").to_string();
            let mut links = Vec::new();
            let mut tooltips = vec![hover_text(&h["tooltip"])];
            for part in &parts {
                let value = part.get("value").or(part.get("label")).and_then(Value::as_str).unwrap_or("");
                // Display lines must not contain newlines or tabs (replace 1 byte → 1 byte).
                let value = value.replace(|c: char| c.is_control(), " ");
                let start = text.len();
                text.push_str(&value);
                if let Some(path) = part["location"]["uri"].as_str().and_then(lsp::uri_to_path) {
                    links.push((start..text.len(), path, part["location"]["range"].clone()));
                }
                if !std::ptr::eq(*part, h) {
                    tooltips.push(hover_text(&part["tooltip"]));
                }
            }
            text.push_str(pad("paddingRight"));
            tooltips.retain(|t| !t.is_empty());
            Some(Inlay {
                offset: offset(buffer, &h["position"])?,
                text,
                attach_left: h["kind"].as_u64() != Some(2),
                tooltip: tooltips.join("\n\n"),
                links,
                color: None,
            })
        })
        .collect()
}

/// `textDocument/documentColor` results of several servers → a color box at the start of each color range;
/// a color reported by two servers (CSS and Tailwind) at the same place appears once.
fn document_colors(buffer: &Buffer, results: &[Value]) -> Vec<Inlay> {
    let mut out: Vec<Inlay> = Vec::new();
    for info in results.iter().filter_map(Value::as_array).flatten() {
        let c = &info["color"];
        let channel = |key: &str| c[key].as_f64().unwrap_or(0.) as f32;
        let Some(r) = range(buffer, &info["range"]) else { continue };
        if out.iter().any(|i| i.offset == r.start) {
            continue;
        }
        let color = gpui::Rgba { r: channel("red"), g: channel("green"), b: channel("blue"), a: channel("alpha") };
        out.push(Inlay {
            offset: r.start,
            text: crate::editor_view::COLOR_BOX.to_string(),
            attach_left: false,
            tooltip: String::new(),
            links: Vec::new(),
            color: Some(color.into()),
        });
    }
    out
}

/// CSS color text format, to pick the same presentation: `#`, `rgb`, `hsl`, `hwb`, ...
/// (`rgba`/`hsla` are treated the same as `rgb`/`hsl`).
fn color_format(text: &str) -> &str {
    if text.starts_with('#') {
        return "#";
    }
    let name = text.split('(').next().unwrap_or_default().trim();
    name.strip_suffix('a').filter(|n| matches!(*n, "rgb" | "hsl")).unwrap_or(name)
}

/// Named Tailwind color class (`hover:text-slate-600/50`) → arbitrary value with the new color
/// (`hover:text-[#45556c]`). The Tailwind server only gives `colorPresentation` for arbitrary
/// values, so named classes are converted first; later changes are handled by the server.
// ponytail: color name = last segment (or last two if it ends in a shade number); custom
// theme colors whose names contain `-` (`bg-brand-dark`) are cut wrongly. Use the color list from
// the project's Tailwind config if that becomes a problem.
fn tailwind_arbitrary(class: &str, color: gpui::Rgba) -> Option<String> {
    if class.is_empty() || class.contains(|c: char| c.is_whitespace() || matches!(c, '[' | '(' | '#' | '"' | '\'')) {
        return None;
    }
    let (variants, utility) = class.rsplit_once(':').map_or(("", class), |(v, u)| (&class[..v.len() + 1], u));
    let utility = utility.split('/').next()?;
    let mut parts: Vec<&str> = utility.split('-').collect();
    let shade = parts.last().is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let take = if shade { 2 } else { 1 };
    if parts.len() <= take || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    parts.truncate(parts.len() - take);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    let mut hex = format!("#{:02x}{:02x}{:02x}", byte(color.r), byte(color.g), byte(color.b));
    if byte(color.a) != 255 {
        hex.push_str(&format!("{:02x}", byte(color.a)));
    }
    Some(format!("{variants}{}-[{hex}]", parts.join("-")))
}

/// `textDocument/foldingRange` result → folding line ranges with their kind.
fn folding_ranges(result: &Value) -> Vec<editor::FoldRegion> {
    let list = result.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|r| {
            let kind = match r["kind"].as_str() {
                Some("comment") => editor::FoldKind::Comment,
                Some("imports") => editor::FoldKind::Imports,
                Some("region") => editor::FoldKind::Region,
                _ => editor::FoldKind::Other,
            };
            Some(editor::FoldRegion { start: r["startLine"].as_u64()? as usize, end: r["endLine"].as_u64()? as usize, kind })
        })
        .collect()
}

/// `textDocument/documentHighlight` result → (range, written). `kind` 3 = Write.
fn document_highlights(buffer: &Buffer, result: &Value) -> Vec<(Range<usize>, bool)> {
    let list = result.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter().filter_map(|h| Some((range(buffer, &h["range"])?, h["kind"].as_u64() == Some(3)))).collect()
}

/// `registerOptions` of a `workspace/didChangeWatchedFiles` registration → compiled patterns. A pattern
/// is a glob string (matched against the absolute path) or a `RelativePattern` (`baseUri` +
/// `pattern`); invalid ones are skipped. Like VS Code, `\` in a pattern is a path separator,
/// not an escape (rust-analyzer on Windows sends `D:\project\crate/**/*.rs`).
fn file_watchers(id: &str, options: &Value) -> Vec<FileWatcher> {
    let watchers = options["watchers"].as_array().map(Vec::as_slice).unwrap_or_default();
    watchers
        .iter()
        .filter_map(|w| {
            let pattern = match &w["globPattern"] {
                Value::String(p) => p.replace('\\', "/"),
                rel => {
                    let base = rel["baseUri"].as_str().or(rel["baseUri"]["uri"].as_str()).and_then(lsp::uri_to_path)?;
                    let base = base.to_string_lossy().replace('\\', "/");
                    let pattern = rel["pattern"].as_str()?.replace('\\', "/");
                    format!("{}/{pattern}", globset::escape(base.trim_end_matches('/')))
                }
            };
            // Case-insensitive: the drive letter from the server URI may differ in case from the watcher
            // path. On case-sensitive file systems the only consequence is extra events.
            let glob = globset::GlobBuilder::new(&pattern).literal_separator(true).case_insensitive(true).build().ok()?;
            Some(FileWatcher { id: id.to_string(), glob: glob.compile_matcher(), kind: w["kind"].as_u64().unwrap_or(7) })
        })
        .collect()
}

/// State of a file on disk for `FileEvent`; values = LSP `FileChangeType`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum FileState {
    Created = 1,
    Changed = 2,
    Deleted = 3,
}

/// Paths matching a pattern of any server, sorted and without repeats. Asked before the disk is: a
/// build changes thousands of files (`target/`, `node_modules/`) that no server watches.
fn watched_paths<'a>(watchers: &[&FileWatcher], paths: &'a [PathBuf]) -> Vec<&'a PathBuf> {
    let mut paths: Vec<&PathBuf> = paths.iter().filter(|p| watchers.iter().any(|w| w.glob.is_match(p))).collect();
    paths.sort();
    paths.dedup();
    paths
}

/// `FileEvent` for paths matching the server's patterns. `WatchKind` is a bitmask (1 created, 2
/// changed, 4 deleted).
fn watched_file_events(watchers: &[FileWatcher], paths: &[(PathBuf, FileState)]) -> Vec<Value> {
    paths
        .iter()
        .filter(|(path, state)| {
            let bit = 1 << (*state as u64 - 1);
            watchers.iter().any(|w| w.kind & bit != 0 && w.glob.is_match(path))
        })
        .map(|(path, state)| json!({"uri": lsp::path_to_uri(path), "type": *state as u64}))
        .collect()
}

/// Why the server stopped, for the toast: message read error or the last stderr lines (the
/// full one stays in Output). Empty if neither exists.
fn exit_reason(error: Option<&str>, stderr: Option<&str>) -> String {
    const LINES: usize = 6;
    let stderr: Vec<&str> = stderr.unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = stderr[stderr.len().saturating_sub(LINES)..].join("\n");
    match (error, tail.is_empty()) {
        (Some(e), _) => format!("\n{e}"),
        (None, false) => format!("\n{tail}"),
        (None, true) => String::new(),
    }
}

/// Record a server death at `now`; `true` if it may still be restarted.
fn note_crash(crashes: &mut Vec<Instant>, now: Instant) -> bool {
    crashes.retain(|t| now.duration_since(*t) < CRASH_WINDOW);
    crashes.push(now);
    crashes.len() < MAX_CRASHES
}

/// Vue server `tsserver/request` → (id, `workspace/executeCommand` params for the TypeScript server).
/// Its params are `[[id, command, args]]` (vscode-jsonrpc wraps array arguments); the form without
/// the wrapper is also accepted.
fn tsserver_requests(params: &Value) -> Vec<(Value, Value)> {
    let list = params.as_array().map(Vec::as_slice).unwrap_or_default();
    let entries: Vec<&Value> = match list.first() {
        Some(Value::Array(_)) => list.iter().collect(),
        Some(_) => vec![params],
        None => Vec::new(),
    };
    entries
        .into_iter()
        .filter_map(|entry| {
            let entry = entry.as_array()?;
            let (id, command) = (entry.first()?, entry.get(1)?);
            let args = entry.get(2).cloned().unwrap_or_default();
            Some((id.clone(), json!({"command": "typescript.tsserverRequest", "arguments": [command, args]})))
        })
        .collect()
}

/// `typescript.tsserverRequest` answer (full tsserver response, or `None` on failure) → params
/// of `tsserver/response`: `[[id, body]]`, `body` `null` if absent so the Vue server doesn't
/// wait forever.
fn tsserver_response(id: Value, result: Option<&Value>) -> Value {
    json!([[id, result.map(|r| r["body"].clone()).unwrap_or_default()]])
}

/// `editor.codeActionsOnSave` code action kinds for `language` (`"[language]"` block first):
/// object form (`{"source.fixAll.eslint": "explicit"}`; `true`, `"explicit"`, `"always"` =
/// run) or a list of kinds.
fn on_save_kinds(other: &serde_json::Map<String, Value>) -> Vec<String> {
    match other.get("editor.codeActionsOnSave") {
        Some(Value::Array(list)) => list.iter().filter_map(|k| k.as_str().map(str::to_string)).collect(),
        Some(Value::Object(map)) => map
            .iter()
            .filter(|(_, v)| matches!(v, Value::Bool(true)) || matches!(v.as_str(), Some("explicit" | "always")))
            .map(|(k, _)| k.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// Code action answers of several servers merged into one list (see `code_actions`), each action
/// tagged with its origin server. Error only if all servers fail.
async fn merge_code_actions(requests: Vec<(String, impl Future<Output = Result<Value>>)>) -> Result<Vec<Value>> {
    let (names, requests): (Vec<String>, Vec<_>) = requests.into_iter().unzip();
    let results = futures::future::join_all(requests).await;
    let mut all = Vec::new();
    let mut error = None;
    for (name, result) in names.iter().zip(results) {
        match result {
            Ok(mut r) => {
                for action in r.as_array_mut().into_iter().flatten() {
                    tag_origin(action, name);
                }
                all.extend(r.as_array().cloned().unwrap_or_default());
            }
            Err(e) => error = Some(e),
        }
    }
    match error {
        Some(e) if all.is_empty() && names.len() == 1 => Err(e),
        _ => Ok(code_actions(&Value::Array(all))),
    }
}

/// `textDocument/codeAction` result (`Command` or `CodeAction`) without disabled ones,
/// preferred ones (`isPreferred`) first.
fn code_actions(result: &Value) -> Vec<Value> {
    let mut actions: Vec<Value> =
        result.as_array().into_iter().flatten().filter(|a| a.get("disabled").is_none() && a["title"].is_string()).cloned().collect();
    actions.sort_by_key(|a| a["isPreferred"] != true);
    actions
}

impl Workspace {
    /// Send document changes to servers: open new ones, send changed text, close those
    /// no longer shown. Called every render (cheap: only compares versions).
    /// Changes are sent as one range if the server supports incremental sync.
    pub(super) fn sync_lsp(&mut self, cx: &mut Context<Self>) {
        // Open documents: (path, text, version). Tabs first; hidden documents only if
        // the file is not open in a tab.
        let mut open: Vec<(PathBuf, Buffer, u64)> = Vec::new();
        for view in self.views() {
            let editor = &view.read(cx).editor;
            if let Some(path) = editor.path()
                && !open.iter().any(|(p, ..)| *p == path)
            {
                open.push((path, editor.buffer().clone(), editor.version()));
            }
        }
        // Hidden file now open in a tab: the tab is used (its version is in a different space,
        // so `Doc.version` won't coincidentally match).
        self.lsp.hidden.retain(|(p, ..)| !open.iter().any(|(o, ..)| o == p));
        open.extend(self.lsp.hidden.iter().cloned());
        let closed: Vec<PathBuf> = self.lsp.docs.keys().filter(|p| !open.iter().any(|(o, ..)| o == *p)).cloned().collect();
        for path in closed {
            let doc = self.lsp.docs.remove(&path).expect("key from docs");
            self.lsp.pulls.remove(&path);
            for server in doc.servers.iter().filter_map(|s| self.lsp.servers.get(s)) {
                server.client.notify("textDocument/didClose", json!({"textDocument": {"uri": lsp::path_to_uri(&path)}}));
            }
            // Diagnostics of closed files are kept (e.g. `cargo check` results); servers that
            // only check open files clear them themselves via `publishDiagnostics`.
        }
        let mut reopen = Vec::new();
        let mut changed = Vec::new();
        for (path, buffer, version) in open {
            let Some(doc) = self.lsp.docs.get_mut(&path) else {
                self.lsp.docs.insert(path.clone(), Doc { servers: Vec::new(), reopen: true, version, sent: buffer, lsp_version: 1 });
                reopen.push(path);
                continue;
            };
            if doc.reopen {
                reopen.push(path.clone());
            }
            if doc.version == version {
                continue;
            }
            doc.version = version;
            let sent = std::mem::replace(&mut doc.sent, buffer);
            // Undo went back to the already-sent text: nothing needs to be reported.
            let Some((old, new)) = doc.sent.changed_range(&sent) else { continue };
            doc.lsp_version += 1;
            for server in doc.servers.iter().filter_map(|s| self.lsp.servers.get(s)) {
                let change = if server.client.incremental_sync() {
                    let range = json!({"start": position(&sent, old.start), "end": position(&sent, old.end)});
                    json!({"range": range, "text": doc.sent.slice(new.start, new.end)})
                } else {
                    json!({"text": doc.sent.rope().to_string()})
                };
                let params = json!({
                    "textDocument": {"uri": lsp::path_to_uri(&path), "version": doc.lsp_version},
                    "contentChanges": [change],
                });
                server.client.notify("textDocument/didChange", params);
            }
            changed.push(path);
        }
        // New document, or one whose servers changed: open it on servers that haven't received it yet.
        for path in reopen {
            let names = self.start_servers(&path, cx);
            let Some(doc) = self.lsp.docs.get_mut(&path) else { continue };
            doc.reopen = false;
            for name in names.iter().filter(|n| !doc.servers.contains(n)) {
                let Some(server) = self.lsp.servers.get(name) else { continue };
                let text = doc.sent.rope().to_string();
                let item = json!({"uri": lsp::path_to_uri(&path), "languageId": lsp::language_id(&path), "version": doc.lsp_version, "text": text});
                server.client.notify("textDocument/didOpen", json!({"textDocument": item}));
            }
            doc.servers = names;
            changed.push(path);
        }
        for path in changed {
            self.pull_diagnostics(path, cx);
        }
    }

    /// Request diagnostics for `path` from its servers that use pull (see `Server::pulls`), 300 ms
    /// after the last change.
    fn pull_diagnostics(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let pulling = self.lsp.docs.get(&path).is_some_and(|d| d.servers.iter().filter_map(|n| self.lsp.servers.get(n)).any(Server::pulls));
        if !pulling {
            return;
        }
        let key = path.clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let Ok(requests) = this.update(cx, |this, _| {
                let doc = this.lsp.docs.get(&path)?;
                let params = json!({"textDocument": {"uri": lsp::path_to_uri(&path)}});
                let requests: Vec<_> = doc
                    .servers
                    .iter()
                    .filter_map(|n| Some((n.clone(), this.lsp.servers.get(n).filter(|s| s.pulls())?)))
                    .map(|(n, s)| (n, s.client.request("textDocument/diagnostic", params.clone())))
                    .collect();
                Some(requests)
            }) else { return };
            for (name, request) in requests.into_iter().flatten() {
                let result = request.await;
                this.update(cx, |this, cx| match result {
                    // `unchanged`: the old diagnostics still apply.
                    Ok(report) if report["kind"] == "full" => {
                        this.set_server_diagnostics(&path, &name, report["items"].clone(), cx);
                        this.lsp.refresh_problems();
                    }
                    Ok(_) => {}
                    Err(e) if lsp::ResponseError::is_retryable(&e) => {}
                    Err(e) => {
                        this.panel.log(&format!("Language server {name}: pull diagnostics failed: {e}"));
                        if let Some(server) = this.lsp.servers.get_mut(&name) {
                            server.pull_failed = true;
                        }
                    }
                })
                .ok();
            }
        });
        self.lsp.pulls.insert(key, task);
    }

    /// Replace server `name`'s diagnostics for `path`, then update the merged set and the editors that have
    /// that file open. The Problems panel follows at the caller's `Lsp::refresh_problems`.
    fn set_server_diagnostics(&mut self, path: &Path, name: &str, diagnostics: Value, cx: &mut Context<Self>) {
        let per_server = self.lsp.server_diagnostics.entry(path.to_path_buf()).or_default();
        per_server.insert(name.to_string(), diagnostics);
        self.lsp.diagnostics.insert(path.to_path_buf(), merge_diagnostics(per_server));
        self.lsp.problems_stale = true;
        for view in self.views() {
            if view.read(cx).editor.path().as_deref() == Some(path) {
                self.view_diagnostics(&view, cx);
            }
        }
        cx.notify();
    }

    /// Servers for `path` (main first, then extra servers whose project conditions are met),
    /// started first if not yet. Those not usable yet (downloading, failed) are left out.
    fn start_servers(&mut self, path: &Path, cx: &mut Context<Self>) -> Vec<String> {
        if !self.trusted {
            return Vec::new();
        }
        // Extension first, then the full file name (`Dockerfile`, `CMakeLists.txt`).
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_ascii_lowercase) else { return Vec::new() };
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let mut configs = self.settings.language_servers_for(ext);
        if configs.is_empty() {
            configs = self.settings.language_servers_for(&name);
        }
        let root = server_root(self.project.as_ref().map(|p| p.root.as_path()), path);
        let configs = active_servers(configs, |name| self.lsp.servers.contains_key(name), &root, path);
        configs.into_iter().filter_map(|config| self.start_server(config, &root, cx)).collect()
    }

    /// Start server `config` for project `root` if not yet running; its name, or `None` if it failed
    /// to start (the message is shown once) or is still downloading.
    fn start_server(&mut self, config: settings::ServerCommand, root: &Path, cx: &mut Context<Self>) -> Option<String> {
        if self.lsp.servers.contains_key(&config.name) {
            return Some(config.name);
        }
        if self.lsp.failed.contains(&config.name) {
            return None;
        }
        // Without the toolchain the server is useless: don't download, don't start. Goes into `failed`
        // so the hint shows only once; "Restart Language Servers" clears it again.
        if let Some(toolchain) = config.toolchain
            && let Some(missing) = toolchain.requires.iter().find(|p| lsp::install::toolchain_program(p).is_none())
        {
            self.lsp.failed.insert(config.name.clone());
            self.panel.log(&format!("Language server {} not started: `{missing}` not found", config.name));
            self.show_message(toolchain.hint.into(), cx);
            return None;
        }
        let package = lsp::install::package(&config.command);
        // Requirements that PATH alone doesn't satisfy (Java version for jdtls).
        if let Some(Err(problem)) = package.map(|p| p.check()) {
            self.lsp.failed.insert(config.name.clone());
            self.show_message(problem, cx);
            return None;
        }
        let root = root.to_path_buf();
        // Program from PATH first (the user's choice), then from the project's `node_modules` (Biome), then
        // the editor's downloaded version; if none exists, download in the background and open documents on the server
        // once done.
        let servers_dir = platform::config_dir().map(|d| d.join("servers"));
        let on_path = !self.lsp.broken_on_path.contains(&config.name) && platform::find_program(&config.command).is_some();
        let project = (!on_path).then(|| servers_dir.as_deref().and_then(|dir| lsp::install::project_command(&root, dir, &config.command))).flatten();
        let (mut command, downloaded) = match (project, package, &servers_dir) {
            (Some(command), ..) => (command, None),
            (None, Some(package), Some(dir)) if !on_path => match package.command(dir) {
                Some(command) => (command, Some(dir.join(package.dir))),
                None => {
                    self.install_server(config.name, package, dir.clone(), cx);
                    return None;
                }
            },
            _ => match platform::find_program(&config.command).and_then(|p| lsp::install::unwrap_sdk_program(&p)) {
                Some(program) => (platform::background_command(&program.to_string_lossy()), None),
                None => (platform::background_command(&config.command), None),
            },
        };
        command.args(&config.args).args(server_config::arguments(&config.name, &config.args, &root, downloaded.as_deref())).current_dir(&root);
        let id = self.lsp.next_id;
        self.lsp.next_id += 1;
        let tx = self.lsp.tx.clone();
        let user_settings = self.settings.language_server_settings();
        let servers = servers_dir.as_deref().unwrap_or(Path::new(""));
        let options = server_config::initialization_options(&config.name, config.initialization_options, downloaded.as_deref(), &user_settings, &root, servers);
        let settings = server_config::configuration(&config.name, user_settings, &root);
        let notifications = server_config::startup_notifications(&config.name, &settings);
        match lsp::Client::spawn(command, &root, options, settings, move |method, params| {
            let _ = tx.unbounded_send((id, method.to_string(), params));
        }) {
            Ok(client) => {
                self.panel.log(&format!("Language server {} started ({})", config.name, root.display()));
                if config.name == "clangd" && missing_compile_commands(&root) {
                    self.show_message("Configure CMake with -DCMAKE_EXPORT_COMPILE_COMMANDS=ON so clangd can find your includes.".into(), cx);
                }
                for (method, params) in notifications {
                    client.notify(method, params);
                }
                let replaceable = on_path && package.is_some();
                let server = Server {
                    id,
                    client,
                    root,
                    replaceable,
                    watchers: file_watchers("tubruk.client", &server_config::client_watchers(&config.name)),
                    started: Instant::now(),
                    busy: HashMap::new(),
                    pushes: false,
                    pull_failed: false,
                };
                self.lsp.servers.insert(config.name.clone(), server);
                Some(config.name)
            }
            Err(e) => {
                self.lsp.failed.insert(config.name.clone());
                let text = format!("Language server {} ({}) could not be started: {e}", config.name, config.command);
                // Built-in servers that simply aren't installed, and extra servers, are only logged
                // to Output; if there is an installation hint, the hint is shown.
                match (e.kind(), config.toolchain) {
                    (std::io::ErrorKind::NotFound, Some(toolchain)) => {
                        self.panel.log(&text);
                        self.show_message(toolchain.hint.into(), cx);
                    }
                    (std::io::ErrorKind::NotFound, None) => self.panel.log(&text),
                    _ if config.additional => self.panel.log(&text),
                    _ => self.show_message(text, cx),
                }
                None
            }
        }
    }

    /// Detach server `name` from all documents; `sync_lsp` opens them again on the server
    /// started next.
    fn release_server_docs(&mut self, name: &str) {
        for doc in self.lsp.docs.values_mut() {
            if doc.servers.iter().any(|s| s == name) {
                doc.servers.retain(|s| s != name);
                doc.reopen = true;
            }
        }
    }

    /// Stop server `name` (e.g. to run it again with new options); it is started again
    /// on the next render.
    pub(super) fn stop_server(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.lsp.servers.remove(name).is_some() {
            self.panel.log(&format!("Language server {name} stopped; restarting"));
            self.release_server_docs(name);
            cx.notify();
        }
    }

    /// Show progress `token` of server `name` that started at `since`, if still running.
    fn show_progress(&mut self, name: &str, token: &str, since: Instant, message: &str, cx: &mut Context<Self>) {
        let Some((title, _)) = self.lsp.servers.get(name).and_then(|s| s.busy.get(token)).filter(|(_, s)| *s == since) else { return };
        let detail = if message.is_empty() { String::new() } else { format!(": {message}") };
        self.panel.log(&format!("{name}: {title} started{detail}"));
        self.lsp.progress = Some(Progress::new(progress_title(name, title), message, None));
        cx.notify();
    }

    fn lsp_notification(&mut self, id: u64, method: &str, params: Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.lsp.servers.iter().find(|(_, s)| s.id == id).map(|(n, _)| n.clone()) else {
            return; // old server that has already been stopped
        };
        match method {
            "textDocument/publishDiagnostics" => {
                let Some(path) = params["uri"].as_str().and_then(lsp::uri_to_path) else { return };
                if let Some(server) = self.lsp.servers.get_mut(&name) {
                    server.pushes = true;
                }
                self.set_server_diagnostics(&path, &name, params["diagnostics"].clone(), cx);
            }
            // The server asks for pull diagnostics to be re-requested (e.g. ESLint config changed).
            "workspace/diagnostic/refresh" => {
                let paths: Vec<PathBuf> = self.lsp.docs.iter().filter(|(_, d)| d.servers.contains(&name)).map(|(p, _)| p.clone()).collect();
                for path in paths {
                    self.pull_diagnostics(path, cx);
                }
            }
            "window/showMessage" | "window/showMessageRequest" | "window/logMessage" => {
                let text = format!("{name}: {}", params["message"].as_str().unwrap_or(""));
                // Info (3) is logged too: that's where servers report indexing progress (number of files,
                // duration). Log (4) is too noisy.
                match params["type"].as_u64() {
                    Some(1) if method != "window/logMessage" => self.toast(text, false, cx),
                    Some(1..=3) => self.panel.log(&text),
                    _ => {}
                }
            }
            "client/registerCapability" => {
                let Some(server) = self.lsp.servers.get_mut(&name) else { return };
                for r in params["registrations"].as_array().into_iter().flatten() {
                    if r["method"] == "workspace/didChangeWatchedFiles" {
                        server.watchers.extend(file_watchers(r["id"].as_str().unwrap_or(""), &r["registerOptions"]));
                    }
                }
            }
            // The server asks for inlay hints to be re-requested (e.g. rust-analyzer finished indexing).
            "workspace/inlayHint/refresh" => {
                self.lsp.inlays.clear();
                cx.notify();
            }
            "workspace/semanticTokens/refresh" => self.refresh_semantic(cx),
            "workspace/codeLens/refresh" => self.refresh_code_lens(cx),
            "client/unregisterCapability" => {
                let Some(server) = self.lsp.servers.get_mut(&name) else { return };
                // `unregisterations`: genuinely misspelled in the LSP specification.
                for r in params["unregisterations"].as_array().into_iter().flatten() {
                    server.watchers.retain(|w| r["id"].as_str() != Some(w.id.as_str()));
                }
            }
            // The Vue server requests TypeScript features; forwarded to tsserver via the TypeScript server
            // (which loads the Vue plugin), the answer is sent back as `tsserver/response`.
            "tsserver/request" => {
                for (request_id, params) in tsserver_requests(&params) {
                    let request = self.lsp.servers.get("typescript").map(|ts| ts.client.request("workspace/executeCommand", params));
                    let name = name.clone();
                    cx.spawn(async move |this, cx| {
                        let result = match request {
                            Some(request) => request.await.ok(),
                            None => None,
                        };
                        this.update(cx, |this, _| {
                            if let Some(vue) = this.lsp.servers.get(&name) {
                                vue.client.notify("tsserver/response", tsserver_response(request_id, result.as_ref()));
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
            }
            // ESLint server specific requests (already answered empty by the client).
            "eslint/openDoc" => {
                if let Some(url) = params["url"].as_str() {
                    cx.open_url(url);
                }
            }
            "eslint/noLibrary" | "eslint/noConfig" | "eslint/probeFailed" => {
                let file = params["source"]["uri"].as_str().unwrap_or("");
                self.panel.log(&format!("{name}: {} {file}", method.trim_start_matches("eslint/")));
            }
            // Edit from the server (usually the result of `workspace/executeCommand`).
            "workspace/applyEdit" => self.answer_apply_edit(&name, params, window, cx),
            "$/progress" => {
                let Some(server) = self.lsp.servers.get_mut(&name) else { return };
                let value = &params["value"];
                let token = params["token"].to_string();
                let message = value["message"].as_str().unwrap_or("").to_string();
                // Progress that finishes before `PROGRESS_DELAY` is neither shown nor logged:
                // the Dart server sends "Analyzing…" on every keystroke, so its toast would flicker.
                // Only start and end are logged to Output; `report` can come hundreds of times.
                match value["kind"].as_str() {
                    Some("begin") => {
                        let title = value["title"].as_str().unwrap_or("").split(" — ").next().unwrap_or("").to_string();
                        let since = Instant::now();
                        server.busy.insert(token.clone(), (title, since));
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(PROGRESS_DELAY).await;
                            this.update(cx, |this, cx| this.show_progress(&name, &token, since, &message, cx)).ok();
                        })
                        .detach();
                    }
                    Some("end") => {
                        if let Some((title, since)) = server.busy.remove(&token)
                            && since.elapsed() >= PROGRESS_DELAY
                        {
                            self.panel.log(&format!("{name}: {title} finished in {:.1}s", since.elapsed().as_secs_f32()));
                        }
                        // Another progress of this server that's already shown replaces it.
                        self.lsp.progress = shown_progress(&server.busy, Instant::now()).map(|title| Progress::new(progress_title(&name, title), "", None));
                        cx.notify();
                    }
                    _ => {
                        let Some((title, since)) = server.busy.get(&token) else { return };
                        if since.elapsed() < PROGRESS_DELAY {
                            return;
                        }
                        let percentage = value["percentage"].as_u64().map(|p| p as u32);
                        self.lsp.progress = Some(Progress::new(progress_title(&name, title), message, percentage));
                        cx.notify();
                    }
                }
            }
            lsp::EXITED => {
                let Some(server) = self.lsp.servers.remove(&name) else { return };
                let started = server.client.capabilities().is_some();
                // A program on PATH that died right away (hadn't answered `initialize`): download
                // the editor's version. Its documents are detached so they're opened again on the new server.
                if server.replaceable && !started {
                    self.panel.log(&format!("Language server {name} from PATH exited before starting; using a downloaded copy"));
                    self.lsp.broken_on_path.insert(name.clone());
                    self.release_server_docs(&name);
                    cx.notify();
                    return;
                }
                self.lsp.progress = None;
                if let Some(error) = params["error"].as_str() {
                    self.panel.log(&format!("Language server {name}: invalid message from server: {error}"));
                }
                if let Some(stderr) = params["stderr"].as_str().filter(|s| !s.is_empty()) {
                    self.panel.log(&format!("Language server {name} stderr:\n{stderr}"));
                }
                // A server that had been running is restarted: its documents are detached so
                // `sync_lsp` opens them again on the new server.
                if started && note_crash(self.lsp.crashes.entry(name.clone()).or_default(), Instant::now()) {
                    self.panel.log(&format!("Language server {name} stopped unexpectedly; restarting"));
                    self.release_server_docs(&name);
                    cx.notify();
                    return;
                }
                self.lsp.failed.insert(name.clone());
                let reason = exit_reason(params["error"].as_str(), params["stderr"].as_str());
                self.show_message(format!("Language server {name} stopped; restart it from the command palette.{reason}"), cx);
            }
            _ => {}
        }
    }

    /// Apply stored diagnostics to the file of `view`.
    pub(super) fn view_diagnostics(&self, view: &Entity<EditorView>, cx: &mut Context<Self>) {
        let Some(path) = view.read(cx).editor.path() else { return };
        let raw = self.lsp.diagnostics.get(&path).cloned().unwrap_or(Value::Null);
        view.update(cx, |v, cx| {
            let list = diagnostics(&v.editor.buffer(), &raw);
            v.set_diagnostics(list, cx);
        });
    }

    /// Text of `path` as the language server sees it: from the tab that has it open, or from
    /// disk (registered as a hidden document so the server can be asked about that file).
    /// Returns the path used (the tab's if any; the drive letter case may differ
    /// from the argument) and its text.
    pub(super) fn tool_document(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(PathBuf, Buffer), String> {
        let norm = |p: &Path| lsp::uri_to_path(&lsp::path_to_uri(p));
        let want = norm(path);
        for view in self.views() {
            let editor = &view.read(cx).editor;
            if let Some(own) = editor.path().filter(|p| norm(p) == want) {
                return Ok((own, editor.buffer().clone()));
            }
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let buffer = Buffer::from_text(&text);
        let hidden = &mut self.lsp.hidden;
        let version = match hidden.iter().position(|(p, ..)| norm(p) == want) {
            // Disk content unchanged: the old version is reused (no didChange).
            Some(i) if hidden[i].1.rope() == buffer.rope() => hidden.remove(i).2,
            Some(i) => {
                hidden.remove(i);
                self.lsp.next_hidden_version += 1;
                self.lsp.next_hidden_version
            }
            None => {
                self.lsp.next_hidden_version += 1;
                self.lsp.next_hidden_version
            }
        };
        hidden.push((path.to_path_buf(), buffer.clone(), version));
        if hidden.len() > HIDDEN_DOCS {
            hidden.remove(0);
        }
        self.sync_lsp(cx);
        Ok((path.to_path_buf(), buffer))
    }

    /// The servers of `path` (after `tool_document`) support `provider`. `None` if that file
    /// has no server; servers that haven't answered `initialize` are assumed to support it.
    pub(super) fn path_supports(&self, path: &Path, provider: &str) -> Option<bool> {
        let doc = self.lsp.docs.get(path).filter(|d| !d.servers.is_empty())?;
        let mut servers = doc.servers.iter().filter_map(|s| self.lsp.servers.get(s));
        Some(servers.any(|s| s.client.capabilities().is_none() || s.client.supports(provider)))
    }

    /// One of the servers of `path` is still warming up (just started or indexing): an empty
    /// answer from it is not necessarily correct.
    pub(super) fn path_busy(&self, path: &Path) -> bool {
        let doc = self.lsp.docs.get(path);
        doc.is_some_and(|d| d.servers.iter().filter_map(|s| self.lsp.servers.get(s)).any(Server::is_busy))
    }

    /// Server of document `path` (main first) that handles `provider`: the first one supporting it,
    /// the project formatter first for formatting. Servers that haven't answered `initialize` are assumed
    /// to support it. `None` = main server.
    fn route(&self, path: &Path, provider: Option<&str>) -> Option<(&str, &Server)> {
        let doc = self.lsp.docs.get(path)?;
        let servers = || doc.servers.iter().filter_map(|n| Some((n.as_str(), self.lsp.servers.get(n)?)));
        let Some(provider) = provider else { return servers().next() };
        let ok = |s: &Server| s.client.capabilities().is_none() || s.client.supports(provider);
        let format = provider.starts_with("documentFormatting") || provider.starts_with("documentRangeFormatting");
        if format && let Some(found) = servers().find(|(n, s)| FORMATTERS.contains(n) && s.client.supports(provider)) {
            return Some(found);
        }
        servers().find(|(_, s)| ok(s))
    }

    /// All servers of document `path` that support `provider` (have answered `initialize`).
    fn servers_supporting(&self, path: &Path, provider: &str) -> Vec<(&str, &Server)> {
        let Some(doc) = self.lsp.docs.get(path) else { return Vec::new() };
        doc.servers
            .iter()
            .filter_map(|n| Some((n.as_str(), self.lsp.servers.get(n)?)))
            .filter(|(_, s)| s.client.supports(provider))
            .collect()
    }

    /// Request to the server of `path` (chosen by `method`) with `textDocument` plus
    /// `params`. `None` if that file has no server.
    pub(super) fn lsp_request_path(&mut self, path: &Path, method: &str, mut params: Value) -> Option<impl Future<Output = Result<Value>> + use<>> {
        let (_, server) = self.route(path, provider_for(method))?;
        params["textDocument"] = json!({"uri": lsp::path_to_uri(path)});
        Some(server.client.request(method, params))
    }

    /// `workspace/symbol` to all servers that support it.
    pub(super) fn workspace_symbol_requests(&self, query: &str) -> Vec<impl Future<Output = Result<Value>> + use<>> {
        let params = json!({"query": query});
        self.lsp
            .servers
            .values()
            .filter(|s| s.client.supports("workspaceSymbolProvider"))
            .map(|s| s.client.request("workspace/symbol", params.clone()))
            .collect()
    }

    /// Diagnostics for the `getDiagnostics` tool.
    pub(super) fn diagnostics_tool(&self, only: Option<&Path>) -> String {
        diagnostics_report(&self.lsp.diagnostics, only).to_string()
    }

    pub(super) fn lsp_did_save(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.sync_lsp(cx);
        let Some(doc) = self.lsp.docs.get(path) else { return };
        for server in doc.servers.iter().filter_map(|s| self.lsp.servers.get(s)) {
            // Only if the server asks for it (`textDocumentSync.save`).
            let Some(include_text) = server.client.save_sync() else { continue };
            let mut params = json!({"textDocument": {"uri": lsp::path_to_uri(path)}});
            if include_text {
                params["text"] = doc.sent.rope().to_string().into();
            }
            server.client.notify("textDocument/didSave", params);
        }
    }

    /// Symbol occurrence highlight and inlay hints: re-request stale ones. Called every
    /// render after `sync_lsp`.
    pub(super) fn sync_lsp_decorations(&mut self, cx: &mut Context<Self>) {
        self.sync_highlights(cx);
        self.sync_linked(cx);
        self.sync_lightbulb(cx);
        self.sync_inlays(cx);
        self.sync_colors(cx);
        self.sync_folds(cx);
        self.sync_semantic(cx);
        self.sync_code_lens(cx);
        self.sync_outlines(cx);
    }

    /// Visible editors (active tab of each pane): the ones that get language server decorations.
    pub(super) fn shown_views(&self) -> Vec<Entity<EditorView>> {
        self.panes.iter().filter_map(|p| p.active_item().and_then(Item::editor).cloned()).collect()
    }

    /// Breadcrumb symbols for the visible editor of each pane, recomputed when its text
    /// changes: tree-sitter if the language has `tags.scm` (300 ms after typing stops),
    /// otherwise `documentSymbol` (500 ms). Old symbols stay shown while waiting.
    fn sync_outlines(&mut self, cx: &mut Context<Self>) {
        let views = if self.settings.breadcrumbs { self.shown_views() } else { Vec::new() };
        self.lsp.outlines.retain(|id, _| views.iter().any(|v| v.entity_id() == *id));
        for view in views {
            let editor = &view.read(cx).editor;
            // The tree is still being parsed on another thread: no `tags.scm` symbols yet. The version is not recorded,
            // so the render after parsing finishes (which notifies the view) computes them.
            if editor.parse_pending() && editor.language().is_some_and(|l| l.has_tags()) {
                continue;
            }
            let version = editor.version();
            let outline = self.lsp.outlines.entry(view.entity_id()).or_default();
            if outline.version == Some(version) {
                continue;
            }
            let first = outline.version.is_none();
            outline.version = Some(version);
            outline.task = None;
            let editor = &view.read(cx).editor;
            if editor.language().is_some_and(|l| l.has_tags()) {
                let outline_of = |symbols: Vec<syntax::Symbol>| -> Vec<OutlineSymbol> {
                    symbols.into_iter().map(|s| OutlineSymbol { name: s.name, kind: tag_kind(s.kind), range: s.range }).collect()
                };
                // The `tags.scm` query scans the whole file (±15 ms per 5 thousand lines), so it runs
                // on the background executor. Small files just shown are computed directly so the
                // breadcrumb never goes empty; while typing it is deferred until a pause.
                if first && editor.buffer().len_chars() < SYNC_OUTLINE_CHARS {
                    outline.symbols = outline_of(editor.symbols());
                    continue;
                }
                let delay = if first { Duration::ZERO } else { Duration::from_millis(300) };
                let weak = view.downgrade();
                outline.task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    // The tree is parsed on the UI thread when the job is created; its query in the background.
                    let job = this.update(cx, |_, cx| {
                        let editor = &weak.upgrade()?.read(cx).editor;
                        if editor.version() != version {
                            return None;
                        }
                        editor.symbols_job()
                    });
                    let Ok(Some(job)) = job else { return };
                    let symbols = cx.background_executor().spawn(async move { outline_of(job()) }).await;
                    this.update(cx, |this, cx| {
                        let Some(view) = weak.upgrade() else { return };
                        if view.read(cx).editor.version() != version {
                            return;
                        }
                        if let Some(outline) = this.lsp.outlines.get_mut(&view.entity_id()) {
                            outline.symbols = symbols;
                            cx.notify();
                        }
                    })
                    .ok();
                }));
                continue;
            }
            if !self.server_for(&view, Some("documentSymbolProvider"), cx).is_some_and(|s| s.client.supports("documentSymbolProvider")) {
                // Server not ready yet: try again on the next render.
                if let Some(outline) = self.lsp.outlines.get_mut(&view.entity_id()) {
                    outline.version = None;
                }
                continue;
            }
            let weak = view.downgrade();
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let request = this.update(cx, |this, cx| {
                    let view = weak.upgrade()?;
                    this.lsp_request(&view, "textDocument/documentSymbol", json!({}), None, cx)
                });
                let Ok(Some(request)) = request else { return };
                let Ok(result) = request.await else { return };
                this.update(cx, |this, cx| {
                    let Some(view) = weak.upgrade() else { return };
                    let editor = &view.read(cx).editor;
                    // Text has changed again: the next request is the one used.
                    if editor.version() != version {
                        return;
                    }
                    let symbols = outline_symbols(&editor.buffer(), &result);
                    if let Some(outline) = this.lsp.outlines.get_mut(&view.entity_id()) {
                        outline.symbols = symbols;
                        cx.notify();
                    }
                })
                .ok();
            });
            if let Some(outline) = self.lsp.outlines.get_mut(&view.entity_id()) {
                outline.task = Some(task);
            }
        }
    }

    /// `documentHighlight` at the active editor's cursor, 250 ms after the cursor/text stops changing.
    fn sync_highlights(&mut self, cx: &mut Context<Self>) {
        let target = self.active_view().filter(|view| {
            view.read(cx).settings().occurrences_highlight != "off"
                && self.server_for(view, Some("documentHighlightProvider"), cx).is_some_and(|s| s.client.supports("documentHighlightProvider"))
        });
        let key = target.as_ref().map(|v| {
            let editor = &v.read(cx).editor;
            (v.entity_id(), editor.primary().head, editor.version())
        });
        if key == self.lsp.highlight_key {
            return;
        }
        self.lsp.highlight_key = key;
        self.lsp.highlight_task = None;
        // Old highlights are kept while the cursor is still in one of their ranges (same symbol),
        // so they don't flicker; otherwise they are removed immediately.
        if let Some(old) = self.lsp.highlight_view.take().and_then(|v| v.upgrade()) {
            let keep = target.as_ref() == Some(&old) && {
                let v = old.read(cx);
                v.highlight_contains(v.editor.primary().head)
            };
            if !keep {
                old.update(cx, |v, cx| v.set_highlights(Vec::new(), 0, cx));
            }
        }
        let (Some(view), Some((_, _, version))) = (target, key) else { return };
        let weak = view.downgrade();
        self.lsp.highlight_view = Some(weak.clone());
        self.lsp.highlight_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let request = this.update(cx, |this, cx| {
                let view = weak.upgrade()?;
                this.lsp_request(&view, "textDocument/documentHighlight", json!({}), None, cx)
            });
            let Ok(Some(request)) = request else { return };
            let result = request.await.unwrap_or_default();
            weak.update(cx, |v, cx| {
                if v.editor.version() == version {
                    let list = document_highlights(&v.editor.buffer(), &result);
                    v.set_highlights(list, version, cx);
                }
            })
            .ok();
        }));
    }

    /// Start Linked Editing: request linked editing ranges at the current cursor even when the setting is off.
    pub(super) fn start_linked_editing(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let editor = &view.read(cx).editor;
        self.lsp.linked_force = Some((view.entity_id(), editor.primary().head, editor.version()));
        self.lsp.linked_key = None;
        cx.notify();
    }

    /// Linked editing (`editor.linkedEditing`, or once via Start Linked Editing): the
    /// `textDocument/linkedEditingRange` ranges at the active editor's cursor, 100 ms after the cursor rests.
    /// While waiting, the old ranges are still used (shifting as you type).
    fn sync_linked(&mut self, cx: &mut Context<Self>) {
        let target = self.active_view().filter(|view| self.server_for(view, Some("linkedEditingRangeProvider"), cx).is_some_and(|s| s.client.supports("linkedEditingRangeProvider")));
        let key = target.as_ref().map(|v| {
            let editor = &v.read(cx).editor;
            (v.entity_id(), editor.primary().head, editor.version())
        });
        let enabled = target.as_ref().is_some_and(|v| v.read(cx).settings().linked_editing);
        if key == self.lsp.linked_key || !(enabled || (key.is_some() && key == self.lsp.linked_force)) {
            return;
        }
        self.lsp.linked_key = key;
        let (Some(view), Some((_, _, version))) = (target, key) else { return };
        let weak = view.downgrade();
        self.lsp.linked_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let request = this.update(cx, |this, cx| {
                let view = weak.upgrade()?;
                this.lsp_request(&view, "textDocument/linkedEditingRange", json!({}), None, cx)
            });
            let Ok(Some(request)) = request else { return };
            let result = request.await.unwrap_or_default();
            weak.update(cx, |v, cx| {
                let buffer = v.editor.buffer().clone();
                let ranges = result["ranges"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|r| range(&buffer, r)).collect();
                v.editor.set_linked_ranges(version, ranges);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Lightbulb in the gutter of the active editor's cursor line if there's a code action there, requested
    /// 250 ms after the cursor rests (`triggerKind` 2: automatic).
    fn sync_lightbulb(&mut self, cx: &mut Context<Self>) {
        let target = self.active_view().filter(|view| self.server_for(view, Some("codeActionProvider"), cx).is_some_and(|s| s.client.supports("codeActionProvider")));
        let key = target.as_ref().map(|v| {
            let editor = &v.read(cx).editor;
            let diagnostics = editor.path().and_then(|p| self.lsp.diagnostics.get(&p)).and_then(Value::as_array).map_or(0, Vec::len);
            (v.entity_id(), editor.primary().head, editor.version(), diagnostics)
        });
        if key == self.lsp.lightbulb_key {
            return;
        }
        self.lsp.lightbulb_key = key;
        self.lsp.lightbulb_task = None;
        // The old lightbulb stays shown while the cursor is still on the same line (no flicker).
        if let Some(old) = self.lsp.lightbulb_view.take().and_then(|v| v.upgrade()) {
            let line = |v: &EditorView| v.editor.buffer().char_to_line(v.editor.primary().head);
            let keep = target.as_ref() == Some(&old) && old.read(cx).lightbulb() == Some(line(old.read(cx)));
            if !keep {
                old.update(cx, |v, cx| v.set_lightbulb(None, cx));
            }
        }
        let (Some(view), Some((_, _, version, _))) = (target, key) else { return };
        let weak = view.downgrade();
        self.lsp.lightbulb_view = Some(weak.clone());
        self.lsp.lightbulb_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let Ok(Some(requests)) = this.update(cx, |this, cx| Some(this.code_action_requests(&weak.upgrade()?, 2, None, cx))) else { return };
            let any = futures::future::join_all(requests.into_iter().map(|(_, r)| r)).await.iter().any(|r| r.as_ref().is_ok_and(|r| !code_actions(r).is_empty()));
            weak.update(cx, |v, cx| {
                if v.editor.version() == version {
                    let line = v.editor.buffer().char_to_line(v.editor.primary().head);
                    v.set_lightbulb(any.then_some(line), cx);
                }
            })
            .ok();
        }));
    }

    /// Inlay hints for lines around the visible editor's viewport, 300 ms after the text stops changing
    /// or the viewport moves out of the already requested range. While waiting, old hints are
    /// shifted along with edits (`EditorView`).
    fn sync_inlays(&mut self, cx: &mut Context<Self>) {
        let views = self.shown_views();
        self.lsp.inlays.retain(|id, _| views.iter().any(|v| v.entity_id() == *id));
        for view in views {
            let enabled = view.read(cx).settings().inlay_hints_enabled();
            // Servers that haven't answered `initialize` are retried on the next render.
            let Some(server) = self.server_for(&view, Some("inlayHintProvider"), cx).filter(|s| s.client.capabilities().is_some()) else { continue };
            if !enabled || !server.client.supports("inlayHintProvider") {
                view.update(cx, |v, cx| v.set_inlays(Vec::new(), Buffer::from_text(""), 0, cx));
                continue;
            }
            let id = view.entity_id();
            let (version, lines, visible) = {
                let v = view.read(cx);
                (v.editor.version(), v.editor.buffer().len_lines(), v.visible_lines(cx))
            };
            let state = self.lsp.inlays.entry(id).or_default();
            let Some(want) = super::semantic::viewport_request(state.asked.as_ref(), version, visible, lines) else { continue };
            state.asked = Some((version, want.clone()));
            let weak = view.downgrade();
            state.task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let request = this.update(cx, |this, cx| {
                    let view = weak.upgrade()?;
                    let base = view.read(cx).editor.buffer().clone();
                    let end = if want.end >= base.len_lines() { base.len_chars() } else { base.line_start(want.end) };
                    let range = json!({"start": position(&base, base.line_start(want.start)), "end": position(&base, end)});
                    Some((this.lsp_request(&view, "textDocument/inlayHint", json!({"range": range}), None, cx)?, base))
                });
                let Ok(Some((request, base))) = request else { return };
                match request.await {
                    Ok(result) => {
                        let list = inlays(&base, &result);
                        weak.update(cx, |v, cx| v.set_inlays(list, base, version, cx)).ok();
                    }
                    // The server is still analyzing: request again (via the pause above). Other errors:
                    // old hints stay, a `refresh` from the server requests them again.
                    Err(e) if lsp::ResponseError::is_retryable(&e) => {
                        this.update(cx, |this, cx| {
                            if let Some(state) = this.lsp.inlays.get_mut(&id) {
                                state.asked = None;
                            }
                            cx.notify();
                        })
                        .ok();
                    }
                    Err(_) => {}
                }
            }));
        }
    }

    /// Color boxes (`textDocument/documentColor`) of the visible editor from all of its document's servers
    /// that support it (CSS, Tailwind), 300 ms after the text stops changing. A server that just became ready
    /// triggers a re-request. Turned off via `editor.colorDecorators: false`.
    fn sync_colors(&mut self, cx: &mut Context<Self>) {
        let views = self.shown_views();
        self.lsp.colors.retain(|id, _| views.iter().any(|v| v.entity_id() == *id));
        for view in views {
            let enabled = view.read(cx).settings().other.get("editor.colorDecorators") != Some(&Value::Bool(false));
            let Some(path) = view.read(cx).editor.path() else { continue };
            let servers = if enabled { self.servers_supporting(&path, "colorProvider").len() } else { 0 };
            let version = view.read(cx).editor.version();
            let state = self.lsp.colors.entry(view.entity_id()).or_default();
            if servers == 0 {
                if state.asked.take().is_some() {
                    view.update(cx, |v, cx| v.set_colors(Vec::new(), Buffer::from_text(""), 0, cx));
                }
                continue;
            }
            if state.asked == Some((version, servers)) {
                continue;
            }
            state.asked = Some((version, servers));
            let weak = view.downgrade();
            state.task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let Ok(Some((requests, base))) = this.update(cx, |this, cx| {
                    let view = weak.upgrade()?;
                    let base = view.read(cx).editor.buffer().clone();
                    let params = json!({"textDocument": {"uri": lsp::path_to_uri(&path)}});
                    let requests: Vec<_> =
                        this.servers_supporting(&path, "colorProvider").into_iter().map(|(_, s)| s.client.request("textDocument/documentColor", params.clone())).collect();
                    Some((requests, base))
                }) else {
                    return;
                };
                let results: Vec<Value> = futures::future::join_all(requests).await.into_iter().filter_map(Result::ok).collect();
                let list = document_colors(&base, &results);
                weak.update(cx, |v, cx| v.set_colors(list, base, version, cx)).ok();
            }));
        }
    }

    /// Color box at `offset` clicked: its range and color are re-requested (`documentColor`) so
    /// they surely match the current text, then the color picker opens there.
    fn open_color_picker(&mut self, view: &Entity<EditorView>, offset: usize, cx: &mut Context<Self>) {
        let Some(path) = view.read(cx).editor.path() else { return };
        let version = view.read(cx).editor.version();
        let params = json!({"textDocument": {"uri": lsp::path_to_uri(&path)}});
        let requests: Vec<_> =
            self.servers_supporting(&path, "colorProvider").into_iter().map(|(_, s)| s.client.request("textDocument/documentColor", params.clone())).collect();
        let weak = view.downgrade();
        let (settings, theme) = (self.settings.clone(), self.theme.clone());
        let menu_open = self.menu_open.clone();
        self.lsp.color_task = Some(cx.spawn(async move |_, cx| {
            for request in requests {
                let Ok(result) = request.await else { continue };
                let done = weak.update(cx, |v, cx| {
                    if v.editor.version() != version {
                        return true;
                    }
                    let buffer = v.editor.buffer().clone();
                    let hit = result.as_array().into_iter().flatten().find_map(|info| {
                        let r = range(&buffer, &info["range"]).filter(|r| r.start == offset)?;
                        let c = &info["color"];
                        let channel = |key: &str| c[key].as_f64().unwrap_or(0.) as f32;
                        Some((r, gpui::Rgba { r: channel("red"), g: channel("green"), b: channel("blue"), a: channel("alpha") }))
                    });
                    let found = hit.is_some();
                    if let Some((r, color)) = hit {
                        let hex = gpui::AppContext::new(cx, |cx| EditorView::input(&settings, &theme, cx));
                        v.open_color_picker(r, color, hex, menu_open.clone(), cx);
                    }
                    found
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    /// Color in the color picker changed: presentation number `presentation` (cycled) from the first server
    /// that provides one replaces the color text. Successive changes while dragging cancel the
    /// previous request.
    /// `choice`: presentation index (cycled), or the original text format (`#`, `rgb`, `hsl`) to look for.
    fn request_color_presentation(
        &mut self,
        view: &Entity<EditorView>,
        target: Range<usize>,
        version: u64,
        color: gpui::Rgba,
        choice: Result<usize, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = view.read(cx).editor.path() else { return };
        let buffer = view.read(cx).editor.buffer().clone();
        let params = json!({
            "textDocument": {"uri": lsp::path_to_uri(&path)},
            "color": {"red": color.r, "green": color.g, "blue": color.b, "alpha": color.a},
            "range": {"start": position(&buffer, target.start), "end": position(&buffer, target.end)},
        });
        let weak = view.downgrade();
        self.lsp.color_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let Ok(requests) = this.update(cx, |this, _| {
                this.servers_supporting(&path, "colorProvider").into_iter().map(|(_, s)| s.client.request("textDocument/colorPresentation", params.clone())).collect::<Vec<_>>()
            }) else {
                return;
            };
            for request in requests {
                let Ok(result) = request.await else { continue };
                let list = result.as_array().map(Vec::as_slice).unwrap_or_default();
                if list.is_empty() {
                    continue;
                }
                let index = match &choice {
                    Ok(i) => i % list.len(),
                    Err(format) => list.iter().position(|p| color_format(p["label"].as_str().unwrap_or_default()) == format).unwrap_or(0),
                };
                let choice = &list[index];
                weak.update(cx, |v, cx| {
                    let (r, text) = match choice["textEdit"].is_object() {
                        true => (range(&buffer, &choice["textEdit"]["range"]).unwrap_or(target.clone()), choice["textEdit"]["newText"].as_str()),
                        false => (target.clone(), choice["label"].as_str()),
                    };
                    v.apply_color_presentation(version, r, text.unwrap_or_default().to_string(), index, cx);
                })
                .ok();
                return;
            }
            // No server gave a presentation: a named Tailwind class becomes an arbitrary value.
            if let Some(text) = tailwind_arbitrary(&buffer.slice(target.start, target.end), color) {
                weak.update(cx, |v, cx| v.apply_color_presentation(version, target, text, 0, cx)).ok();
            }
        }));
    }

    /// Folding ranges from the first server that supports `textDocument/foldingRange` and gives an
    /// answer, 300 ms after the text stops changing; while waiting (or without a server, or with
    /// `editor.foldingStrategy: "indentation"`) the editor uses indentation.
    fn sync_folds(&mut self, cx: &mut Context<Self>) {
        let views = self.shown_views();
        self.lsp.folds.retain(|id, _| views.iter().any(|v| v.entity_id() == *id));
        for view in views {
            let indentation = view.read(cx).settings().folding_strategy == "indentation";
            let Some(path) = view.read(cx).editor.path() else { continue };
            let servers = if indentation { 0 } else { self.servers_supporting(&path, "foldingRangeProvider").len() };
            let version = view.read(cx).editor.version();
            let state = self.lsp.folds.entry(view.entity_id()).or_default();
            if servers == 0 || state.asked == Some((version, servers)) {
                continue;
            }
            state.asked = Some((version, servers));
            let weak = view.downgrade();
            state.task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let Ok(requests) = this.update(cx, |this, _| {
                    let params = json!({"textDocument": {"uri": lsp::path_to_uri(&path)}});
                    this.servers_supporting(&path, "foldingRangeProvider").into_iter().map(|(_, s)| s.client.request("textDocument/foldingRange", params.clone())).collect::<Vec<_>>()
                }) else {
                    return;
                };
                for request in requests {
                    let Ok(result) = request.await else { continue };
                    let regions = folding_ranges(&result);
                    if regions.is_empty() {
                        continue;
                    }
                    weak.update(cx, |v, cx| {
                        v.editor.set_fold_regions(version, regions);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }));
        }
    }

    /// `editor.inlayHints.enabled` or `editor.occurrencesHighlight` changed: recompute.
    pub(super) fn lsp_decoration_settings_changed(&mut self, cx: &mut Context<Self>) {
        self.lsp.inlays.clear();
        self.lsp.colors.clear();
        self.lsp.folds.clear();
        self.lsp.lenses.clear();
        self.refresh_semantic(cx);
        self.lsp.highlight_key = None;
        cx.notify();
    }

    /// A file on disk changed (`created`: newly created): notify servers that registered
    /// patterns for that file.
    pub(super) fn lsp_files_changed(&self, paths: &[PathBuf], created: &[PathBuf]) {
        if self.lsp.servers.values().all(|s| s.watchers.is_empty()) {
            return;
        }
        let watchers: Vec<&FileWatcher> = self.lsp.servers.values().flat_map(|s| &s.watchers).collect();
        let created: HashSet<&PathBuf> = created.iter().collect();
        let paths: Vec<(PathBuf, FileState)> = watched_paths(&watchers, paths).into_iter().map(|p| {
            let state = if !p.exists() { FileState::Deleted } else if created.contains(p) { FileState::Created } else { FileState::Changed };
            (p.clone(), state)
        }).collect();
        for server in self.lsp.servers.values() {
            let changes = watched_file_events(&server.watchers, &paths);
            if !changes.is_empty() {
                server.client.notify("workspace/didChangeWatchedFiles", json!({"changes": changes}));
            }
        }
    }

    /// Settings for language servers changed: send the new tree to all servers.
    pub(super) fn lsp_settings_changed(&self) {
        let settings = self.settings.language_server_settings();
        for (name, server) in &self.lsp.servers {
            server.client.set_configuration(server_config::configuration(name, settings.clone(), &server.root));
        }
    }

    /// Stop all servers; they are started again on the next render (with the current project
    /// root).
    pub(super) fn restart_language_servers(&mut self, cx: &mut Context<Self>) {
        self.lsp.servers.clear();
        self.lsp.docs.clear();
        self.lsp.failed.clear();
        self.lsp.crashes.clear();
        self.lsp.diagnostics.clear();
        self.lsp.server_diagnostics.clear();
        self.lsp.problems.clear();
        (self.lsp.problems_stale, self.lsp.counts) = (false, (0, 0));
        self.lsp.progress = None;
        for view in self.views() {
            view.update(cx, |v, cx| v.set_diagnostics(Vec::new(), cx));
        }
        cx.notify();
    }

    /// Server of document `view` that handles `provider` (see `route`); `None` = main server.
    pub(super) fn server_for(&self, view: &Entity<EditorView>, provider: Option<&str>, cx: &App) -> Option<&Server> {
        let path = view.read(cx).editor.path()?;
        self.route(&path, provider).map(|(_, s)| s)
    }

    /// Request params for document `view`: `textDocument` (and `position` at `offset`,
    /// default the main cursor, unless `extra` carries a `range`) plus the fields of `extra`.
    fn request_params(view: &Entity<EditorView>, extra: Value, offset: Option<usize>, cx: &App) -> Option<Value> {
        let editor = &view.read(cx).editor;
        let path = editor.path()?;
        let mut params = json!({"textDocument": {"uri": lsp::path_to_uri(&path)}});
        if extra.get("range").is_none() {
            params["position"] = position(&editor.buffer(), offset.unwrap_or(editor.primary().head));
        }
        if let (Some(p), Value::Object(extra)) = (params.as_object_mut(), extra) {
            p.extend(extra);
        }
        Some(params)
    }

    /// Request to the server of document `view` that handles `method` (see `request_params`). `None`
    /// if there is no server. Location requests (definition, references, ...) answered empty
    /// are forwarded to the next server supporting them: in `.vue` the answer comes from the
    /// TypeScript server, not the Vue server.
    pub(super) fn lsp_request(
        &mut self,
        view: &Entity<EditorView>,
        method: &str,
        extra: Value,
        offset: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<impl Future<Output = Result<Value>> + use<>> {
        self.sync_lsp(cx);
        let params = Self::request_params(view, extra, offset, cx)?;
        let path = view.read(cx).editor.path()?;
        let provider = provider_for(method);
        let first = self.route(&path, provider)?;
        let mut targets = vec![first];
        if LOCATION_FALLBACK.contains(&method) {
            let rest = self.servers_supporting(&path, provider.unwrap_or_default());
            targets.extend(rest.into_iter().filter(|(n, _)| *n != first.0));
        }
        let requests: Vec<_> = targets.into_iter().map(|(_, s)| s.client.request(method, params.clone())).collect();
        Some(async move {
            let mut last = Ok(Value::Null);
            for request in requests {
                match request.await {
                    Ok(v) if !(v.is_null() || v.as_array().is_some_and(Vec::is_empty)) => return Ok(v),
                    Err(e) if last.as_ref().is_ok_and(Value::is_null) => last = Err(e),
                    Ok(v) if last.is_err() => last = Ok(v),
                    _ => {}
                }
            }
            last
        })
    }

    /// Request `method` to **all** servers of document `view` that support it (completion, hover,
    /// code action), with their server names. Empty if there are none; a main server that hasn't
    /// answered `initialize` yet is still asked.
    fn lsp_requests(
        &mut self,
        view: &Entity<EditorView>,
        method: &str,
        extra: Value,
        offset: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<(String, impl Future<Output = Result<Value>> + use<>)> {
        self.sync_lsp(cx);
        let Some(params) = Self::request_params(view, extra, offset, cx) else { return Vec::new() };
        let Some(path) = view.read(cx).editor.path() else { return Vec::new() };
        let provider = provider_for(method).unwrap_or_default();
        let mut targets = self.servers_supporting(&path, provider);
        if let Some(primary) = self.route(&path, None).filter(|(_, s)| s.client.capabilities().is_none()) {
            targets.insert(0, primary);
        }
        targets.into_iter().map(|(name, s)| (name.to_string(), s.client.request(method, params.clone()))).collect()
    }

    pub(super) fn no_server(&mut self, cx: &mut Context<Self>) {
        let message = match self.lsp.installing.iter().next() {
            Some(dir) => format!("Language server {dir} is still being installed"),
            None => "No language server for this file".into(),
        };
        self.show_message(message, cx);
    }

    /// Download server `name` from `package` to `dir` in the background. Once done, documents that
    /// don't have a server yet are detached so `sync_lsp` opens them again (and starts the server).
    fn install_server(&mut self, name: String, package: lsp::install::Package, dir: PathBuf, cx: &mut Context<Self>) {
        if !self.lsp.installing.insert(package.dir) {
            return;
        }
        self.panel.log(&format!("Installing language server {} into {}", package.dir, dir.display()));
        let status = format!("Installing language server {}", package.dir);
        self.lsp.progress = Some(Progress::new(status.clone(), "", None));
        cx.notify();
        let (tx, mut lines) = unbounded::<String>();
        let job = cx.background_executor().spawn(async move {
            package.install(&dir, &|line| {
                let _ = tx.unbounded_send(line.to_string());
            })
        });
        cx.spawn(async move |this, cx| {
            // npm/go steps and output appear in Output while running; the channel closes
            // when installation finishes (`tx` is dropped too).
            while let Some(line) = lines.next().await {
                let status = status.clone();
                this.update(cx, |this, cx| {
                    this.panel.log(&format!("  {line}"));
                    this.lsp.progress = Some(Progress::new(status, line, None));
                    cx.notify();
                })
                .ok();
            }
            let result = job.await;
            this.update(cx, |this, cx| {
                this.lsp.installing.remove(package.dir);
                this.lsp.progress = None;
                match result {
                    Ok(exe) => {
                        this.panel.log(&format!("Language server {} installed: {}", package.dir, exe.display()));
                        // The Vue plugin just became available: restart the TypeScript server so it loads it.
                        if package.dir == server_config::VUE_PACKAGE {
                            this.stop_server("typescript", cx);
                        }
                        for doc in this.lsp.docs.values_mut() {
                            doc.reopen = true;
                        }
                    }
                    Err(e) => {
                        this.lsp.failed.insert(name);
                        this.show_message(format!("Could not install language server {}: {e:#}", package.dir), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn on_editor_event(&mut self, view: Entity<EditorView>, event: &EditorEvent, cx: &mut Context<Self>) {
        match *event {
            EditorEvent::Copied => {}
            EditorEvent::Hover(offset) => self.request_hover(&view, offset, cx),
            EditorEvent::ResolveCompletion(index, ref raw) => self.resolve_completion(&view, Some(index), raw.clone(), cx),
            EditorEvent::CompletionAccepted(ref raw) => self.resolve_completion(&view, None, raw.clone(), cx),
            EditorEvent::ContextMenu(position, gutter) => {
                let target = match gutter {
                    Some(line) => super::context_menu::Target::Gutter(view, line),
                    None => super::context_menu::Target::Editor(view),
                };
                self.open_context_menu(target, position, cx);
            }
            EditorEvent::ColorBoxClicked(offset) => self.open_color_picker(&view, offset, cx),
            EditorEvent::ColorChanged { ref range, version, color, presentation, ref original } => {
                let format = presentation.ok_or_else(|| color_format(original).to_string());
                self.request_color_presentation(&view, range.clone(), version, color, format, cx)
            }
            EditorEvent::DiffMarkClicked(position, line) => {
                self.open_context_menu(super::context_menu::Target::GitHunk(view, line), position, cx)
            }
            EditorEvent::ToggleBreakpoint(line) => {
                if let Some(path) = view.read(cx).editor.path() {
                    self.toggle_breakpoint_at(path, line, cx);
                } else {
                    self.show_message("Debug: save the file before adding a breakpoint.".into(), cx);
                }
            }
            EditorEvent::Typed(c) => {
                if let Some(pets) = &mut self.pets {
                    pets.typed = true;
                }
                let mut buf = [0; 4];
                let typed = &*c.encode_utf8(&mut buf);
                // Union of the trigger characters of all servers of this document.
                let path = view.read(cx).editor.path();
                let doc = path.as_ref().and_then(|p| self.lsp.docs.get(p));
                let servers: Vec<&Server> = doc.map(|d| d.servers.iter().filter_map(|n| self.lsp.servers.get(n)).collect()).unwrap_or_default();
                let listed = |provider: &str, key: &str| {
                    servers.iter().filter_map(|s| s.client.capabilities()?[provider][key].as_array()).flatten().any(|t| t.as_str() == Some(typed))
                };
                // Effective settings of this document (`"[language]"`, e.g. quick suggestions off in Markdown).
                let s = view.read(cx).settings();
                let (on_trigger, hints, quick, on_type) = (s.suggest_on_trigger_characters, s.parameter_hints, s.quick_suggestions(), s.format_on_type);
                let trigger = on_trigger && listed("completionProvider", "triggerCharacters");
                let signature = hints
                    && (listed("signatureHelpProvider", "triggerCharacters")
                        || listed("signatureHelpProvider", "retriggerCharacters"));
                let word = quick && (c.is_alphanumeric() || c == '_');
                // An already open menu filters by itself, unless its list is incomplete.
                if trigger || (word && view.read(cx).completion_state() != Some(false)) {
                    self.request_completion(&view, trigger.then_some(c), cx);
                }
                // An open signature help is updated on every keystroke (active parameter changes,
                // or it closes when the cursor leaves the parentheses).
                if signature || (hints && view.read(cx).signature_open()) {
                    self.request_signature(&view, signature.then_some(c), cx);
                }
                if on_type {
                    self.format_on_type(&view, c, cx);
                }
            }
        }
    }

    /// Hover at `offset` from all servers of that document, merged (Tailwind next to HTML, TS next
    /// to Vue).
    fn request_hover(&mut self, view: &Entity<EditorView>, offset: usize, cx: &mut Context<Self>) {
        let requests = self.lsp_requests(view, "textDocument/hover", json!({}), Some(offset), cx);
        if requests.is_empty() {
            return;
        }
        let view = view.downgrade();
        self.lsp.hover = Some(cx.spawn(async move |_, cx| {
            let results = futures::future::join_all(requests.into_iter().map(|(_, r)| r)).await;
            let results: Vec<Value> = results.into_iter().filter_map(Result::ok).filter(|r| !r.is_null()).collect();
            let text = merge_hovers(results.iter().map(|r| hover_text(&r["contents"])).collect());
            if text.is_empty() {
                return;
            }
            let lsp_range = results.iter().map(|r| &r["range"]).find(|r| r.is_object()).cloned().unwrap_or_default();
            view.update(cx, |v, cx| {
                if v.hover_target() == Some(offset) {
                    let r = range(&v.editor.buffer(), &lsp_range);
                    v.show_hover(offset, Some((r, text)), cx);
                }
            })
            .ok();
        }));
    }

    pub(super) fn show_hover_action(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let head = view.read(cx).editor.primary().head;
        view.update(cx, |v, cx| v.begin_hover(head, cx));
        self.request_hover(&view, head, cx);
    }

    pub(super) fn request_completion(&mut self, view: &Entity<EditorView>, trigger: Option<char>, cx: &mut Context<Self>) {
        let start = {
            let v = view.read(cx);
            let head = v.editor.primary().head;
            v.word_range(head).start.min(head)
        };
        let context = match trigger {
            Some(c) => json!({"triggerKind": 2, "triggerCharacter": c.to_string()}),
            None => json!({"triggerKind": 1}),
        };
        // Live templates and postfix are included in the list, also without a server.
        let local = self.template_completions(view, trigger.is_none(), cx);
        // Emmet suggestions depend on the whole abbreviation: the list is re-requested on every keystroke.
        let emmet = local.iter().any(|i| i.detail == crate::emmet::DETAIL);
        let requests = self.lsp_requests(view, "textDocument/completion", json!({"context": context}), None, cx);
        if requests.is_empty() {
            let mut items = self.word_completions(view, start, cx);
            items.extend(local);
            if !items.is_empty() {
                view.update(cx, |v, cx| v.set_completion(start, items, emmet, cx));
            } else if trigger.is_none() {
                self.no_server(cx);
            }
            return;
        }
        let view = view.downgrade();
        self.lsp.completion = Some(cx.spawn(async move |this, cx| {
            let (names, requests): (Vec<String>, Vec<_>) = requests.into_iter().unzip();
            let results: Vec<(String, Value)> =
                names.into_iter().zip(futures::future::join_all(requests).await).map(|(n, r)| (n, r.unwrap_or(Value::Null))).collect();
            // Servers still warming up (Dart analyzing, rust-analyzer loading the project) answer
            // empty rather than delaying: wait until done then request again, as long as the document and
            // cursor haven't changed.
            let waiting = this
                .update(cx, |this, cx| {
                    let view = view.upgrade()?;
                    // Suggestions of all servers are merged; each suggestion records its origin server for resolve.
                    // With several servers, `sortText` is prefixed with the server order: suggestions of the main
                    // server come before Tailwind's when their match scores are equal.
                    let (mut items, mut incomplete) = (Vec::new(), false);
                    let several = results.len() > 1;
                    for (n, (name, result)) in results.iter().enumerate() {
                        let (list, more) = completion_items(&view.read(cx).editor.buffer(), result, start);
                        incomplete |= more;
                        items.extend(list.into_iter().map(|mut item| {
                            tag_origin(&mut item.raw, name);
                            if several {
                                item.sort = format!("{n}{}", item.sort);
                            }
                            item
                        }));
                    }
                    let v = view.read(cx);
                    let state = (v.editor.version(), v.editor.primary().head);
                    let busy = items.is_empty() && v.editor.path().is_some_and(|p| this.path_busy(&p));
                    // Like VS Code, words from documents are only a fallback when the server has no suggestions.
                    if items.is_empty() {
                        items = this.word_completions(&view, start, cx);
                    }
                    items.extend(local);
                    view.update(cx, |v, cx| v.set_completion(start, items, incomplete || emmet, cx));
                    busy.then_some(state)
                })
                .ok()
                .flatten();
            let Some(state) = waiting else { return };
            let deadline = Instant::now() + COMPLETION_RETRY;
            while Instant::now() < deadline {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let Ok(Some(busy)) = this.update(cx, |this, cx| {
                    let view = view.upgrade()?;
                    let v = view.read(cx);
                    ((v.editor.version(), v.editor.primary().head) == state).then(|| v.editor.path().is_some_and(|p| this.path_busy(&p)))
                }) else {
                    return; // view closed, or the user already typed/moved the cursor
                };
                if !busy {
                    this.update(cx, |this, cx| {
                        if let Some(view) = view.upgrade() {
                            this.request_completion(&view, trigger, cx);
                        }
                    })
                    .ok();
                    return;
                }
            }
        }));
    }

    /// Word suggestions from open documents (`editor.wordBasedSuggestions`), except the word at the cursor.
    fn word_completions(&self, view: &Entity<EditorView>, start: usize, cx: &App) -> Vec<CompletionItem> {
        // ponytail: documents over 2 million chars are skipped so typing doesn't stutter; cache words
        // per document (dropped on change) if this limit becomes noticeable.
        const MAX_CHARS: usize = 2_000_000;
        let v = view.read(cx);
        let mode = v.settings().word_based_suggestions.as_str();
        if mode == "off" {
            return Vec::new();
        }
        let mut words = BTreeSet::new();
        let buffer = v.editor.buffer();
        if buffer.len_chars() <= MAX_CHARS {
            collect_words(buffer.rope().chars(), v.word_range(v.editor.primary().head), &mut words);
        }
        if mode != "currentDocument" {
            let (language, path) = (v.editor.language().map(|l| l.name), v.editor.path());
            for other in self.views() {
                let o = other.read(cx);
                let same_doc = other == *view || (path.is_some() && o.editor.path() == path);
                if same_doc || (mode == "matchingDocuments" && o.editor.language().map(|l| l.name) != language) {
                    continue;
                }
                let buffer = o.editor.buffer();
                if buffer.len_chars() <= MAX_CHARS {
                    collect_words(buffer.rope().chars(), 0..0, &mut words);
                }
            }
        }
        words.into_iter().map(|w| word_completion(w, start)).collect()
    }

    /// `completionItem/resolve`: documentation and additional edits for suggestion number `index` currently
    /// highlighted, or (`None`) additional edits of the just-accepted suggestion, applied afterwards.
    fn resolve_completion(&mut self, view: &Entity<EditorView>, index: Option<usize>, raw: Value, cx: &mut Context<Self>) {
        let (origin, item) = split_origin(&raw);
        let Some(server) = origin.and_then(|o| self.lsp.servers.get(&o)) else { return };
        if !server.client.capabilities().is_some_and(|c| c["completionProvider"]["resolveProvider"] == true) {
            return;
        }
        let request = server.client.request("completionItem/resolve", item);
        let view = view.downgrade();
        let task = cx.spawn(async move |_, cx| {
            let Ok(item) = request.await else { return };
            view.update(cx, |v, cx| {
                let additional = text_edits(&v.editor.buffer(), &item["additionalTextEdits"]);
                match index {
                    Some(i) => {
                        let mut docs = hover_text(&item["documentation"]);
                        // Full `detail` (signature) above the documentation, as a code block.
                        if let Some(detail) = item["detail"].as_str().filter(|d| !d.is_empty()) {
                            docs = format!("```
{detail}
```
{docs}");
                        }
                        v.completion_resolved(i, &raw, docs, additional, cx);
                    }
                    None => v.apply_lsp_edits(additional, cx),
                }
            })
            .ok();
        });
        match index {
            // Only the last highlighted suggestion needs its documentation.
            Some(_) => self.lsp.resolve = Some(task),
            None => task.detach(),
        }
    }

    /// Signature help at the cursor. `trigger`: the just-typed character that triggered it; `None`
    /// from a command, or other keystrokes while the popup is open.
    pub(super) fn request_signature(&mut self, view: &Entity<EditorView>, trigger: Option<char>, cx: &mut Context<Self>) {
        let open = view.read(cx).signature_open();
        let context = match trigger {
            Some(c) => json!({"triggerKind": 2, "triggerCharacter": c.to_string(), "isRetrigger": open}),
            None => json!({"triggerKind": if open { 3 } else { 1 }, "isRetrigger": open}),
        };
        let Some(request) = self.lsp_request(view, "textDocument/signatureHelp", json!({"context": context}), None, cx) else {
            if trigger.is_none() && !open {
                self.no_server(cx);
            }
            return;
        };
        let view = view.downgrade();
        self.lsp.signature = Some(cx.spawn(async move |_, cx| {
            let result = request.await.unwrap_or_default();
            view.update(cx, |v, cx| v.set_signature(signature(&result), cx)).ok();
        }));
    }

    pub(super) fn trigger_parameter_hints(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.update(cx, |v, cx| v.set_signature(None, cx));
            self.request_signature(&view, None, cx);
        }
    }

    /// Open `path` and put the cursor at the start of `lsp_range` (raw LSP range).
    pub(super) fn open_location(&mut self, path: PathBuf, lsp_range: &Value, window: &mut Window, cx: &mut Context<Self>) {
        self.open_location_inner(path, lsp_range, false, window, cx);
    }

    pub(super) fn open_highlighted_location(&mut self, path: PathBuf, lsp_range: &Value, window: &mut Window, cx: &mut Context<Self>) {
        self.open_location_inner(path, lsp_range, true, window, cx);
    }

    fn open_location_inner(&mut self, path: PathBuf, lsp_range: &Value, highlight: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path(path.clone(), window, cx);
        let Some(target) = self.active_view().filter(|v| v.read(cx).editor.path().as_deref() == Some(&path)) else {
            return;
        };
        target.update(cx, |v, cx| {
            let Some(range) = navigation_range(&v.editor.buffer(), lsp_range) else { return };
            let cursor = range.start..range.start;
            if highlight {
                v.select_with_highlight(cursor, range, cx);
            } else {
                v.select_range(cursor, cx);
            }
        });
    }

    /// F12, Ctrl+F12, and friends: jump to the location of the symbol at the cursor per `target`. A single
    /// location opens directly; several (e.g. trait implementations) are chosen via a picker.
    pub(super) fn go_to(&mut self, target: GoTo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let (method, provider, title) = target.request();
        self.sync_lsp(cx);
        if let Some(server) = self.server_for(&view, Some(provider), cx)
            && server.client.capabilities().is_some()
            && !server.client.supports(provider)
        {
            return self.show_message(format!("The language server does not support Go to {title}"), cx);
        }
        let Some(request) = self.lsp_request(&view, method, json!({}), None, cx) else {
            return self.no_server(cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result.map(|r| locations(&r)) {
                Ok(list) if list.is_empty() => this.show_message(format!("No {} found", title.to_lowercase()), cx),
                Ok(mut list) if list.len() == 1 => {
                    let (path, r) = list.remove(0);
                    if target == GoTo::Definition {
                        this.open_highlighted_location(path, &r, window, cx);
                    } else {
                        this.open_location(path, &r, window, cx);
                    }
                }
                Ok(list) => this.show_peek(target.plural(), list, target == GoTo::Definition, window, cx),
                Err(e) => this.show_message(format!("Go to {} failed: {e}", title.to_lowercase()), cx),
            })
            .ok();
        })
        .detach();
    }

    /// `@` picker: symbols of the active document. Tree-sitter fills the list instantly; the
    /// `textDocument/documentSymbol` result replaces it as soon as the server answers.
    pub(super) fn load_document_symbols(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let Some(path) = view.read(cx).editor.path() else { return };
        let quick = outline_entries(&view.read(cx).editor, &path);
        let has_quick = !quick.is_empty();
        self.set_picker_symbols('@', quick, cx);
        self.sync_lsp(cx);
        if !self.server_for(&view, Some("documentSymbolProvider"), cx).is_some_and(|s| s.client.supports("documentSymbolProvider")) {
            return;
        }
        let Some(request) = self.lsp_request(&view, "textDocument/documentSymbol", json!({}), None, cx) else { return };
        let task = cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                let mut entries = result.map(|r| symbol_entries(&r, Some(&path))).unwrap_or_default();
                let at = |e: &SymbolEntry| (e.range["start"]["line"].as_u64(), e.range["start"]["character"].as_u64());
                entries.sort_by_key(at);
                match entries.is_empty() {
                    // Server empty or failed: the tree-sitter list is kept.
                    true => {
                        if let Some(p) = this.picker.as_mut().filter(|p| p.mode == Some('@')) {
                            p.loading = false;
                            cx.notify();
                        }
                    }
                    false => this.set_picker_symbols('@', entries, cx),
                }
            })
            .ok();
        });
        if let Some(p) = &mut self.picker {
            p.loading = !has_quick;
            p.task = Some(task);
        }
    }

    /// `#` picker: `workspace/symbol` to all servers that support it, after a short pause
    /// so there's no request per keystroke. The previous request is cancelled when its task is replaced.
    /// While no server is ready (none, just started, or still indexing), project-wide tree-sitter
    /// symbols are shown first, and kept if the servers answer empty.
    pub(super) fn request_workspace_symbols(&mut self, query: String, cx: &mut Context<Self>) {
        let servers: Vec<bool> =
            self.lsp.servers.values().filter(|s| s.client.supports("workspaceSymbolProvider")).map(Server::is_busy).collect();
        let fallback = self.project.is_some() && servers.iter().all(|busy| *busy);
        if fallback {
            self.tree_sitter_workspace_symbols(&query, cx);
        }
        let Some(p) = &mut self.picker else { return };
        if servers.is_empty() {
            if !fallback {
                p.notice = Some("No running language server provides workspace symbols");
            }
            return;
        }
        p.loading |= !fallback;
        p.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let Ok(requests) = this.update(cx, |this, _| this.workspace_symbol_requests(&query)) else { return };
            let results = futures::future::join_all(requests).await;
            let entries: Vec<SymbolEntry> =
                results.iter().flat_map(|r| r.as_ref().map(|r| symbol_entries(r, None)).unwrap_or_default()).collect();
            this.update(cx, |this, cx| {
                if !(fallback && entries.is_empty()) {
                    this.set_picker_symbols('#', entries, cx);
                }
            })
            .ok();
        }));
    }

    /// Shift+F12: all occurrences of the symbol at the cursor, chosen via a picker.
    pub(super) fn find_references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let extra = json!({"context": {"includeDeclaration": true}});
        let Some(request) = self.lsp_request(&view, "textDocument/references", extra, None, cx) else {
            return self.no_server(cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result.map(|r| locations(&r)) {
                Ok(list) if list.is_empty() => this.show_message("No references found".into(), cx),
                Ok(list) => this.show_peek("References", list, false, window, cx),
                Err(e) => this.show_message(format!("Find references failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Ctrl+.: code actions (quick fix, refactor) for the main selection and the diagnostics there.
    /// Diagnostics in the selection add "Fix with Claude" at the end of the list.
    pub(super) fn quick_fix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let fix = self.claude_fix_prompt(&view, cx);
        let requests = self.code_action_requests(&view, 1, None, cx);
        if requests.is_empty() && fix.is_none() {
            return self.no_server(cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = merge_code_actions(requests).await;
            this.update_in(cx, |this, window, cx| match (result, fix) {
                (Ok(list), None) if list.is_empty() => this.show_message("No code actions available".into(), cx),
                (Err(e), None) => this.show_message(format!("Code actions failed: {e}"), cx),
                (list, fix) => this.show_code_actions(view, list.unwrap_or_default(), fix, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// "Fix with Claude" prompt for diagnostics (error/warning/info) touching the main selection
    /// of `view`; `None` if there are none.
    fn claude_fix_prompt(&self, view: &Entity<EditorView>, cx: &App) -> Option<String> {
        let editor = &view.read(cx).editor;
        let path = editor.path()?;
        let buffer = editor.buffer();
        let sel = editor.primary().range();
        let problems: Vec<(usize, String)> = self
            .lsp
            .diagnostics
            .get(&path)?
            .as_array()?
            .iter()
            .filter_map(|d| {
                let severity = match d["severity"].as_u64().unwrap_or(1) {
                    1 => "error",
                    2 => "warning",
                    3 => "info",
                    _ => return None,
                };
                let r = range(&buffer, &d["range"]).filter(|r| r.start <= sel.end && sel.start <= r.end)?;
                let source = super::problems::source_label(d);
                let message = d["message"].as_str()?.trim();
                let text = match source.is_empty() {
                    true => format!("{severity}: {message}"),
                    false => format!("{severity}: {message} ({source})"),
                };
                Some((buffer.char_to_line(r.start) + 1, text))
            })
            .collect();
        if problems.is_empty() {
            return None;
        }
        let root = self.claude_cwd();
        let relative = path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        Some(crate::agent_view::fix_prompt(&relative, &problems))
    }

    /// `textDocument/codeAction` for the main selection of `view` to all of its document's servers that
    /// support it. Each server only receives its own diagnostics touching the selection (the
    /// TypeScript server doesn't know ESLint rule codes). `trigger`: 1 = requested by the user (Ctrl+.),
    /// 2 = automatic (lightbulb).
    /// `only`: only that kind (e.g. `source.fixAll.eslint`), for the whole document.
    fn code_action_requests(
        &mut self,
        view: &Entity<EditorView>,
        trigger: u8,
        only: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Vec<(String, impl Future<Output = Result<Value>> + use<>)> {
        self.sync_lsp(cx);
        let editor = &view.read(cx).editor;
        let Some(path) = editor.path() else { return Vec::new() };
        let buffer = editor.buffer();
        let sel = match only {
            Some(_) => 0..buffer.len_chars(),
            None => editor.primary().range(),
        };
        let own = self.lsp.server_diagnostics.get(&path);
        let range_json = json!({"start": position(&buffer, sel.start), "end": position(&buffer, sel.end)});
        self.servers_supporting(&path, "codeActionProvider")
            .into_iter()
            .map(|(name, server)| {
                let raw = own.and_then(|o| o.get(name)).and_then(Value::as_array);
                let diagnostics: Vec<Value> = raw
                    .into_iter()
                    .flatten()
                    .filter(|d| range(&buffer, &d["range"]).is_some_and(|r| r.start <= sel.end && sel.start <= r.end))
                    .cloned()
                    .collect();
                let mut params = json!({
                    "textDocument": {"uri": lsp::path_to_uri(&path)},
                    "range": range_json,
                    "context": {"diagnostics": diagnostics, "triggerKind": trigger},
                });
                if let Some(kind) = only {
                    params["context"]["only"] = json!([kind]);
                }
                (name.to_string(), server.client.request("textDocument/codeAction", params))
            })
            .collect()
    }

    /// Run the chosen code action: complete it first via `codeAction/resolve` if the
    /// server defers its edit, then apply the edit and run its command.
    pub(super) fn run_code_action(&mut self, view: Entity<EditorView>, action: Value, window: &mut Window, cx: &mut Context<Self>) {
        // Plain `Command`: `command` is a name, not an object.
        if action["command"].is_string() {
            return self.execute_command(&view, &action, window, cx);
        }
        let (origin, clean) = split_origin(&action);
        let Some(server) = origin.as_ref().and_then(|o| self.lsp.servers.get(o)) else { return };
        let resolve = action.get("edit").is_none()
            && action.get("data").is_some()
            && server.client.capabilities().is_some_and(|c| c["codeActionProvider"]["resolveProvider"] == true);
        if !resolve {
            return self.finish_code_action(&view, &action, window, cx);
        }
        let request = server.client.request("codeAction/resolve", clean);
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(mut action) => {
                    if let Some(origin) = &origin {
                        tag_origin(&mut action, origin);
                    }
                    this.finish_code_action(&view, &action, window, cx)
                }
                Err(e) => this.show_message(format!("Code action failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// `editor.codeActionsOnSave`: run code actions of the requested kinds (e.g.
    /// `source.fixAll.eslint`, `source.organizeImports`) for the whole document `view`, in order,
    /// applied directly. `None` if nothing is requested. The task finishes after all of them.
    pub(super) fn code_actions_on_save(&mut self, view: &Entity<EditorView>, window: &mut Window, cx: &mut Context<Self>) -> Option<Task<()>> {
        view.read(cx).editor.path()?;
        let kinds = on_save_kinds(&view.read(cx).settings().other);
        if kinds.is_empty() {
            return None;
        }
        let view = view.clone();
        Some(cx.spawn_in(window, async move |this, cx| {
            for kind in kinds {
                let Ok(requests) = this.update(cx, |this, cx| this.code_action_requests(&view, 2, Some(&kind), cx)) else { return };
                let actions = merge_code_actions(requests).await.unwrap_or_default();
                let wanted = |k: &str| k == kind || k.starts_with(&format!("{kind}."));
                // One action per kind (preferred first): the next action's edit is computed from the
                // text before the first action is applied.
                let Some(action) = actions.into_iter().find(|a| a["kind"].as_str().is_some_and(wanted)) else { continue };
                let (origin, clean) = split_origin(&action);
                let resolve = this
                    .update(cx, |this, _| {
                        let server = this.lsp.servers.get(origin.as_deref()?)?;
                        let lazy = action.get("edit").is_none() && action.get("data").is_some();
                        let can = server.client.capabilities().is_some_and(|c| c["codeActionProvider"]["resolveProvider"] == true);
                        (lazy && can).then(|| server.client.request("codeAction/resolve", clean))
                    })
                    .ok()
                    .flatten();
                let action = match resolve {
                    Some(request) => match request.await {
                        Ok(mut resolved) => {
                            if let Some(origin) = &origin {
                                tag_origin(&mut resolved, origin);
                            }
                            resolved
                        }
                        Err(_) => continue,
                    },
                    None => action,
                };
                this.update_in(cx, |this, window, cx| {
                    if let Some(edit) = action.get("edit")
                        && let Err(e) = this.apply_workspace_edit(edit, window, cx)
                    {
                        this.panel.log(&format!("Code action on save ({kind}) failed: {e}"));
                    }
                    if action["command"].is_object() {
                        let mut command = action["command"].clone();
                        if let Some(origin) = action[ORIGIN].as_str() {
                            tag_origin(&mut command, origin);
                        }
                        this.execute_command(&view, &command, window, cx);
                    }
                })
                .ok();
            }
        }))
    }

    fn finish_code_action(&mut self, view: &Entity<EditorView>, action: &Value, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = action.get("edit") {
            // Actions that also carry a command are applied directly: the command may
            // depend on that edit, so it can't wait for a preview.
            match action["command"].is_object() {
                true => self.apply_workspace_edit(edit, window, cx).unwrap_or_else(|e| self.show_message(format!("Code action failed: {e}"), cx)),
                false => self.apply_or_preview(action["title"].as_str().unwrap_or("Code Action").to_string(), edit.clone(), window, cx),
            }
        }
        if action["command"].is_object() {
            let mut command = action["command"].clone();
            if let Some(origin) = action[ORIGIN].as_str() {
                tag_origin(&mut command, origin);
            }
            self.execute_command(view, &command, window, cx);
        }
    }

    /// Run a `Command` from a server: via `workspace/executeCommand` if the server
    /// registers it, or as an editor command if its name is a known VS Code command
    /// (e.g. `editor.action.triggerSuggest`).
    pub(super) fn execute_command(&mut self, view: &Entity<EditorView>, command: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = command["command"].as_str().map(str::to_string) else { return };
        // Server registering that command: the action's origin server first, then the other servers of this document.
        let (origin, command) = split_origin(command);
        let registers = |s: &Server| {
            s.client
                .capabilities()
                .and_then(|c| c["executeCommandProvider"]["commands"].as_array())
                .is_some_and(|list| list.iter().any(|c| c.as_str() == Some(&name)))
        };
        let path = view.read(cx).editor.path();
        let doc_servers = path.as_ref().and_then(|p| self.lsp.docs.get(p)).map(|d| d.servers.clone()).unwrap_or_default();
        let server = origin.iter().chain(&doc_servers).filter_map(|n| self.lsp.servers.get(n)).find(|s| registers(s));
        if let Some(server) = server {
            let mut params = json!({"command": name});
            if let Some(args) = command.get("arguments") {
                params["arguments"] = args.clone();
            }
            let request = server.client.request("workspace/executeCommand", params);
            cx.spawn(async move |this, cx| {
                if let Err(e) = request.await {
                    this.update(cx, |this, cx| this.show_message(format!("Command {name} failed: {e}"), cx)).ok();
                }
            })
            .detach();
        } else if let Some(action) = crate::command_action(&name) {
            window.dispatch_action(action(), cx);
        } else {
            self.panel.log(&format!("Unsupported language server command: {name}"));
        }
    }

    pub(super) fn format_document(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        match self.format_view(&view, cx) {
            Some(task) => task.detach(),
            None => self.no_server(cx),
        }
    }

    /// Format `view` with the project's formatter (Prettier, Pint; see `formatter.rs`), or
    /// ask the language server; `None` if neither exists. The task finishes after the result is
    /// applied (or fails).
    pub(super) fn format_view(&mut self, view: &Entity<EditorView>, cx: &mut Context<Self>) -> Option<Task<()>> {
        if let Some(task) = self.external_format(view, cx) {
            return Some(task);
        }
        self.request_format(view, "textDocument/formatting", json!({}), None, cx)
    }

    /// Ctrl+K Ctrl+F: format the main selection (or the cursor line if the selection is empty).
    pub(super) fn format_selection(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        self.sync_lsp(cx);
        if self.server_for(&view, Some("documentRangeFormattingProvider"), cx).is_some_and(|s| s.client.capabilities().is_some() && !s.client.supports("documentRangeFormattingProvider")) {
            return self.show_message("The language server does not support formatting a selection".into(), cx);
        }
        let range = {
            let editor = &view.read(cx).editor;
            let buffer = editor.buffer();
            let mut sel = editor.primary().range();
            if sel.is_empty() {
                let line = buffer.char_to_line(sel.start);
                sel = buffer.line_start(line)..buffer.line_start(line) + buffer.line_len(line);
            }
            json!({"start": position(&buffer, sel.start), "end": position(&buffer, sel.end)})
        };
        match self.request_format(&view, "textDocument/rangeFormatting", json!({"range": range}), None, cx) {
            Some(task) => task.detach(),
            None => self.no_server(cx),
        }
    }

    /// `editor.formatOnType`: character `c` was just typed; format if the server asks for it for
    /// that character (e.g. `}` or `;`).
    fn format_on_type(&mut self, view: &Entity<EditorView>, c: char, cx: &mut Context<Self>) {
        let caps = self.server_for(view, Some("documentOnTypeFormattingProvider"), cx).and_then(|s| s.client.capabilities());
        let provider = caps.map_or(&Value::Null, |c| &c["documentOnTypeFormattingProvider"]);
        let ch = c.to_string();
        let more = provider["moreTriggerCharacter"].as_array().is_some_and(|l| l.iter().any(|t| t.as_str() == Some(&ch)));
        if provider["firstTriggerCharacter"].as_str() != Some(&ch) && !more {
            return;
        }
        if let Some(task) = self.request_format(view, "textDocument/onTypeFormatting", json!({"ch": ch}), Some("format on type"), cx) {
            task.detach();
        }
    }

    /// Request format `method` (with `view`'s indentation `options`) and apply its edits if the
    /// text hasn't changed again. `quiet`: failures are only logged to Output.
    fn request_format(&mut self, view: &Entity<EditorView>, method: &str, mut extra: Value, quiet: Option<&'static str>, cx: &mut Context<Self>) -> Option<Task<()>> {
        let view = view.clone();
        let (insert_spaces, tab_size) = view.read(cx).indentation();
        extra["options"] = json!({"tabSize": tab_size, "insertSpaces": insert_spaces});
        let request = self.lsp_request(&view, method, extra, None, cx)?;
        let version = view.read(cx).editor.version();
        Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| match result {
                // Text changed again while waiting: the format result is stale.
                Ok(_) if view.read(cx).editor.version() != version => {}
                Ok(edits) => view.update(cx, |v, cx| {
                    let edits = text_edits(&v.editor.buffer(), &edits);
                    v.apply_lsp_edits(edits, cx);
                }),
                Err(e) => match quiet {
                    Some(what) => this.panel.log(&format!("{what} failed: {e}")),
                    None => this.show_message(format!("Format failed: {e}"), cx),
                },
            })
            .ok();
        }))
    }
}

/// CMake project without `compile_commands.json` (in root or `build/`): clangd still runs,
/// but the project's includes and flags are not recognized.
fn missing_compile_commands(root: &Path) -> bool {
    root.join("CMakeLists.txt").is_file() && !["compile_commands.json", "build/compile_commands.json"].iter().any(|p| root.join(p).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailwind_named_colors_become_arbitrary() {
        let c = gpui::Rgba { r: 69. / 255., g: 85. / 255., b: 108. / 255., a: 1. };
        assert_eq!(tailwind_arbitrary("text-slate-600", c).as_deref(), Some("text-[#45556c]"));
        assert_eq!(tailwind_arbitrary("hover:md:bg-red-500/50", c).as_deref(), Some("hover:md:bg-[#45556c]"));
        assert_eq!(tailwind_arbitrary("border-x-slate-200", c).as_deref(), Some("border-x-[#45556c]"));
        assert_eq!(tailwind_arbitrary("bg-white", c).as_deref(), Some("bg-[#45556c]"));
        assert_eq!(tailwind_arbitrary("bg-white", gpui::Rgba { a: 0.5, ..c }).as_deref(), Some("bg-[#45556c80]"));
        for not_class in ["#ff0000", "rgb(1, 2, 3)", "red", "bg-[#fff]", "slate-600", ""] {
            assert_eq!(tailwind_arbitrary(not_class, c), None, "{not_class}");
        }
    }

    #[test]
    fn color_format_matches_presentations() {
        use super::color_format;
        assert_eq!(color_format("#ff0000"), "#");
        assert_eq!(color_format("rgba(1, 2, 3, 0.5)"), color_format("rgb(1, 2, 3)"));
        assert_eq!(color_format("hsla(0, 0%, 0%, 1)"), "hsl");
        assert_eq!(color_format("hwb(0 0% 0%)"), "hwb");
    }

    #[test]
    fn cmake_without_compile_commands_needs_hint() {
        let root = std::env::temp_dir().join(format!("tubruk-cmake-{}", std::process::id()));
        std::fs::create_dir_all(root.join("build")).unwrap();
        assert!(!missing_compile_commands(&root), "not a CMake project");
        std::fs::write(root.join("CMakeLists.txt"), "").unwrap();
        assert!(missing_compile_commands(&root));
        std::fs::write(root.join("build/compile_commands.json"), "[]").unwrap();
        assert!(!missing_compile_commands(&root), "present in build/");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn progress_toast_titles() {
        assert_eq!(progress_title("intelephense", "Intelephense (1.18.5) indexing"), "Intelephense (1.18.5) indexing", "already mentions the server");
        assert_eq!(progress_title("rust-analyzer", "Indexing"), "rust-analyzer: Indexing");
        assert_eq!(Progress::new("a", "", Some(130)).percentage, Some(100), "percentage capped at 100");
    }

    #[test]
    fn short_progress_is_not_shown() {
        let now = Instant::now();
        let mut busy = HashMap::new();
        busy.insert("a".to_string(), ("Analyzing…".to_string(), now - Duration::from_millis(100)));
        assert_eq!(shown_progress(&busy, now), None, "per-keystroke analysis doesn't show a toast");
        busy.insert("b".to_string(), ("Indexing".to_string(), now - PROGRESS_DELAY));
        assert_eq!(shown_progress(&busy, now), Some("Indexing"));
    }

    #[test]
    fn server_root_follows_open_project() {
        let project = Path::new("/w/project");
        assert_eq!(server_root(Some(project), Path::new("/w/project/api/app/A.php")), project);
        assert_eq!(server_root(Some(project), Path::new("/w/other/app/B.php")), project, "a tab from another project doesn't move the root");
        assert_eq!(server_root(None, Path::new("/w/other/app/B.php")), Path::new("/w/other/app"), "no project: the file's folder");
    }

    #[test]
    fn diagnostics_of_several_servers_are_merged() {
        let mut per_server = BTreeMap::new();
        per_server.insert("typescript".to_string(), json!([{"message": "type"}]));
        per_server.insert("eslint".to_string(), json!([{"message": "lint"}]));
        assert_eq!(merge_diagnostics(&per_server), json!([{"message": "lint"}, {"message": "type"}]));
        // An empty publish from one server doesn't clear other servers' diagnostics.
        per_server.insert("eslint".to_string(), json!([]));
        assert_eq!(merge_diagnostics(&per_server), json!([{"message": "type"}]));
    }

    #[test]
    fn merged_results_remember_their_server() {
        assert_eq!(merge_hovers(vec!["a".into(), String::new(), "a".into(), "b".into()]), "a\n\n---\n\nb");
        let mut item = json!({"label": "bg-red-500"});
        tag_origin(&mut item, "tailwindcss");
        let (origin, clean) = split_origin(&item);
        assert_eq!((origin.as_deref(), clean), (Some("tailwindcss"), json!({"label": "bg-red-500"})), "the mark is not sent");
        assert_eq!(split_origin(&json!({"label": "x"})).0, None);

        let actions = vec![
            ("typescript".to_string(), futures::future::ready(Ok(json!([{"title": "Add import"}])))),
            ("eslint".to_string(), futures::future::ready(Ok(json!([{"title": "Fix all", "isPreferred": true}])))),
        ];
        let merged = futures::executor::block_on(merge_code_actions(actions)).unwrap();
        assert_eq!(merged.iter().map(|a| (a["title"].as_str().unwrap(), a[ORIGIN].as_str().unwrap())).collect::<Vec<_>>(), [("Fix all", "eslint"), ("Add import", "typescript")]);
    }

    #[test]
    fn code_actions_on_save_per_language() {
        let s: settings::Settings = serde_json::from_value(json!({
            "editor.codeActionsOnSave": {"source.fixAll.eslint": "explicit", "source.organizeImports": "never", "source.addMissingImports": false},
            "[python]": {"editor.codeActionsOnSave": ["source.organizeImports.ruff"]},
        }))
        .unwrap();
        assert_eq!(on_save_kinds(&s.for_language("typescript").other), ["source.fixAll.eslint"]);
        assert_eq!(on_save_kinds(&s.for_language("python").other), ["source.organizeImports.ruff"], "per-language block wins");
        assert!(on_save_kinds(&serde_json::Map::new()).is_empty());
    }

    #[test]
    fn document_colors_become_boxes() {
        let buffer = Buffer::from_text("a { color: #ff0000; }");
        let red = json!({"range": {"start": {"line": 0, "character": 11}, "end": {"line": 0, "character": 18}}, "color": {"red": 1.0, "green": 0.0, "blue": 0.0, "alpha": 1.0}});
        let boxes = document_colors(&buffer, &[json!([red.clone()]), json!([red]), Value::Null]);
        assert_eq!(boxes.len(), 1, "the same color from two servers appears once");
        assert_eq!(boxes[0].offset, 11);
        assert_eq!(boxes[0].color, Some(gpui::Rgba { r: 1., g: 0., b: 0., a: 1. }.into()));
    }

    #[test]
    fn forwards_vue_tsserver_requests() {
        let args = json!({"file": "c:/app/src/App.vue", "needFileNameList": false});
        let wrapped = json!([[7, "_vue:projectInfo", args]]);
        let execute = json!({"command": "typescript.tsserverRequest", "arguments": ["_vue:projectInfo", args]});
        assert_eq!(tsserver_requests(&wrapped), vec![(json!(7), execute.clone())]);
        assert_eq!(tsserver_requests(&json!([7, "_vue:projectInfo", args])), vec![(json!(7), execute)], "without the wrapper");
        assert!(tsserver_requests(&json!(null)).is_empty());
        let answer = json!({"seq": 0, "type": "response", "success": true, "body": {"configFileName": "c:/app/tsconfig.json"}});
        assert_eq!(tsserver_response(json!(7), Some(&answer)), json!([[7, {"configFileName": "c:/app/tsconfig.json"}]]));
        assert_eq!(tsserver_response(json!(8), None), json!([[8, null]]), "failure still answered");
    }

    #[test]
    fn requests_map_to_providers() {
        assert_eq!(provider_for("textDocument/hover"), Some("hoverProvider"));
        assert_eq!(provider_for("textDocument/semanticTokens/full/delta"), Some("semanticTokensProvider"));
        assert_eq!(provider_for("callHierarchy/incomingCalls"), Some("callHierarchyProvider"));
        assert_eq!(provider_for("textDocument/prepareRename"), Some("renameProvider"));
        assert_eq!(provider_for("workspace/symbol"), None);
    }

    #[test]
    fn deno_replaces_typescript_in_deno_projects() {
        let root = std::env::temp_dir().join(format!("deno-replaces-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let names = |running: &[&str]| {
            let configs = settings::Settings::default().language_servers_for("ts");
            active_servers(configs, |n| running.contains(&n), &root, &root.join("main.ts")).into_iter().map(|c| c.name).collect::<Vec<_>>()
        };
        assert_eq!(names(&[]), ["typescript"]);
        assert_eq!(names(&["eslint"]), ["typescript", "eslint"], "an already running server stays in use");
        std::fs::write(root.join("deno.json"), "{}").unwrap();
        assert_eq!(names(&[]), ["deno"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn builtin_servers_can_be_installed() {
        // A built-in server's program must match the name in the `lsp::install` download table.
        let settings = settings::Settings::default();
        for ext in ["rs", "c", "lua", "md", "zig", "toml", "go", "ts", "py", "php", "html", "css", "json", "yaml", "svelte", "sh", "dockerfile", "prisma", "graphql", "xml", "astro", "mdx"] {
            let command = settings.language_server_for(ext).unwrap().command;
            assert!(lsp::install::package(&command).is_some(), "{command} (.{ext}) can't be downloaded");
        }
        // Extra servers too, except Biome (from the project's `node_modules`) and Deno (from PATH).
        for (ext, name) in [("ts", "eslint"), ("py", "ruff"), ("html", "tailwindcss"), ("vue", "vue"), ("html", "angular"), ("css", "stylelint")] {
            let command = settings.language_servers_for(ext).into_iter().find(|c| c.name == name).unwrap().command;
            assert!(lsp::install::package(&command).is_some(), "{command} ({name}) can't be downloaded");
        }
    }

    #[test]
    fn converts_diagnostics_and_edits() {
        let buffer = Buffer::from_text("let 😀x = 1;\nfoo();\n");
        let raw = json!([
            {"range": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 7}}, "severity": 2, "message": "unused", "source": "rustc"},
            {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}, "message": "missing"},
            {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}, "severity": 4, "message": "hint", "tags": [1, 2]},
            {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}, "severity": 9, "message": "weird"},
        ]);
        let d = diagnostics(&buffer, &raw);
        assert_eq!(d.len(), 3, "unknown severity dropped");
        assert_eq!((d[2].severity, d[2].unnecessary, d[2].deprecated), (Severity::Hint, true, true));
        assert!(!d[0].unnecessary && !d[0].deprecated);
        assert_eq!((d[0].range.clone(), d[0].severity), (5..6, Severity::Warning), "UTF-16 column → char");
        assert_eq!(d[0].message, "unused (rustc)");
        assert_eq!((d[1].range.clone(), d[1].severity), (12..15, Severity::Error), "no severity = error");

        let edits = json!([{"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 0}}, "newText": "a\r\nb"}]);
        assert_eq!(text_edits(&buffer, &edits), vec![(12..12, "a\nb".to_string())]);
    }

    #[test]
    fn diagnostics_report_for_claude() {
        let range = json!({"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 2}});
        let (a, b) = (std::env::temp_dir().join("a.rs"), std::env::temp_dir().join("b.rs"));
        let all = HashMap::from([
            (b.clone(), json!([{"range": range, "severity": 2, "message": "unused", "source": "rustc", "code": "E1"}])),
            (a.clone(), json!([{"range": range, "message": "no"}])),
            (std::env::temp_dir().join("clean.rs"), json!([])),
        ]);
        let report = diagnostics_report(&all, None);
        assert_eq!(report.as_array().unwrap().len(), 2, "clean file skipped");
        assert_eq!(report[0]["uri"], lsp::path_to_uri(&a));
        assert_eq!(report[0]["diagnostics"][0], json!({"message": "no", "severity": "Error", "range": range}));
        assert_eq!(report[1]["diagnostics"][0]["severity"], "Warning");
        assert_eq!(report[1]["diagnostics"][0]["code"], "E1");
        let one = diagnostics_report(&all, Some(&b));
        assert_eq!(one.as_array().unwrap().len(), 1);
        assert_eq!(one[0]["uri"], lsp::path_to_uri(&b));
    }

    #[test]
    fn converts_completion_items() {
        let buffer = Buffer::from_text("self.fo");
        let result = json!({"isIncomplete": true, "items": [
            {"label": "foo", "kind": 3, "insertTextFormat": 2, "detail": "fn foo(x: i32)\nmore",
             "textEdit": {"range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}}, "newText": "foo(${1:x})"},
             "additionalTextEdits": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "use a;\n"}]},
            {"label": "format", "insertText": "format!", "commitCharacters": ["(", ""], "preselect": true, "tags": [1], "labelDetails": {"detail": "($attributes)"}, "documentation": {"kind": "markdown", "value": "Creates a `String`."}},
        ]});
        let (items, incomplete) = completion_items(&buffer, &result, 5);
        assert!(incomplete);
        assert_eq!((items[0].start, items[0].text.as_str(), items[0].tabstops[0].clone()), (5, "foo(x)", vec![4..5]));
        assert_eq!((items[0].kind, items[0].detail.as_str()), (3, "fn foo(x: i32)"));
        assert_eq!(items[1].signature, "($attributes)", "labelDetails.detail shown after the label");
        assert_eq!(items[0].additional, vec![(0..0, "use a;\n".to_string())]);
        assert_eq!((items[1].start, items[1].text.as_str(), items[1].tabstops.clone()), (5, "format!", vec![vec![7..7]]));
        assert_eq!((items[1].docs.as_str(), items[0].docs.as_str()), ("Creates a `String`.", ""), "documentation for the side panel");
        assert_eq!((items[0].resolve, &items[0].raw["label"]), (Resolve::Unresolved, &json!("foo")), "raw item kept for resolve");
        assert_eq!(completion_items(&buffer, &json!([{"label": "x"}]), 0).0.len(), 1, "plain array");
        assert_eq!((items[0].commit.clone(), items[1].commit.clone()), (vec![], vec!['(']), "commitCharacters, empty string dropped");
        assert_eq!((items[0].preselect, items[0].deprecated, items[1].preselect, items[1].deprecated), (false, false, true, true));
        assert_eq!((items[0].replace_tail, items[1].replace_tail), (Some(0), None), "TextEdit doesn't overwrite the tail; no edit: up to the end of the word");
        let buffer = Buffer::from_text("self.fo_bar()");
        let replace = json!([{"label": "foo", "textEdit": {"newText": "foo",
            "insert": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 7}},
            "replace": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 11}}}},
            {"label": "old", "deprecated": true}]);
        let (items, _) = completion_items(&buffer, &replace, 5);
        assert_eq!((items[0].start, items[0].replace_tail, items[1].deprecated), (5, Some(4), true), "InsertReplaceEdit: `_bar` is overwritten too");
    }

    #[test]
    fn collects_document_words() {
        let text = "let foo_bar = 1x + foo; fo 42";
        let mut words = BTreeSet::new();
        // `fo` at chars 24..26 is being typed: excluded, as are digits at the start of a word.
        collect_words(text.chars(), 24..26, &mut words);
        assert_eq!(words.into_iter().collect::<Vec<_>>(), ["foo", "foo_bar", "let"]);
        let mut words = BTreeSet::new();
        collect_words("fo fo".chars(), 0..2, &mut words);
        assert_eq!(words.into_iter().collect::<Vec<_>>(), ["fo"], "other occurrences of the typed word stay");
    }

    #[test]
    fn reads_hover_and_locations() {
        assert_eq!(hover_text(&json!({"kind": "markdown", "value": " **x** "})), "**x**");
        assert_eq!(hover_text(&json!(["a", {"language": "rust", "value": "fn a()"}])), "a\n\n```rust\nfn a()\n```");

        let r = json!({"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 1}});
        let link = json!([{"targetUri": "file:///tmp/a.rs", "targetRange": {}, "targetSelectionRange": r}]);
        assert_eq!(locations(&link), vec![(PathBuf::from("/tmp/a.rs"), r.clone())]);
        assert_eq!(locations(&json!({"uri": "file:///tmp/b.rs", "range": r}))[0].0, PathBuf::from("/tmp/b.rs"));
        assert!(locations(&Value::Null).is_empty());
        let refs = json!([{"uri": "file:///tmp/a.rs", "range": r}, {"uri": "file:///tmp/b.rs", "range": r}]);
        assert_eq!(locations(&refs).len(), 2);
    }

    #[test]
    fn navigation_range_keeps_utf16_span_and_accepts_start_only() {
        let buffer = Buffer::from_text("a😀name");
        let start = json!({"line": 0, "character": 3});
        let end = json!({"line": 0, "character": 7});

        assert_eq!(navigation_range(&buffer, &json!({"start": start, "end": end})), Some(2..6));
        assert_eq!(navigation_range(&buffer, &json!({"start": start})), Some(2..2));
        assert_eq!(navigation_range(&buffer, &json!({"start": start, "end": start})), Some(2..2));
        assert_eq!(navigation_range(&buffer, &json!({"end": end})), None);
    }

    #[test]
    fn reads_document_and_workspace_symbols() {
        let r = |line: u64| json!({"start": {"line": line, "character": 3}, "end": {"line": line, "character": 4}});
        let nested = json!([{
            "name": "A", "kind": 5, "range": r(0), "selectionRange": r(1),
            "children": [{"name": "m", "kind": 6, "range": r(2), "selectionRange": r(3)}]
        }]);
        let got = symbol_entries(&nested, Some(Path::new("a.rs")));
        let flat: Vec<_> = got.iter().map(|e| (e.name.as_str(), e.kind, e.container.as_str(), e.range["start"]["line"].as_u64())).collect();
        assert_eq!(flat, [("A", 5, "", Some(1)), ("m", 6, "A", Some(3))], "uses selectionRange, children follow their container");

        let uri = lsp::path_to_uri(Path::new("/p/b.rs"));
        let info = json!([
            {"name": "f", "kind": 12, "containerName": "M", "location": {"uri": uri, "range": r(7)}},
            {"name": "g", "kind": 12, "location": {"uri": uri}},
            {"name": "bad", "kind": 12, "location": {"uri": "untitled:x"}}
        ]);
        let got = symbol_entries(&info, None);
        assert_eq!(got.len(), 2, "non-file URIs skipped");
        assert_eq!((got[0].container.as_str(), got[0].path.clone(), got[0].range["start"]["line"].as_u64()), ("M", lsp::uri_to_path(&uri).unwrap(), Some(7)));
        assert_eq!(got[1].range["start"]["line"], 0, "WorkspaceSymbol without range → start of file");
        assert!(symbol_entries(&Value::Null, None).is_empty());
        assert_eq!((tag_kind("method"), tag_kind("class"), tag_kind("other")), (6, 5, 13));
    }

    #[test]
    fn go_to_methods_match_capabilities() {
        for target in [GoTo::Definition, GoTo::Declaration, GoTo::TypeDefinition, GoTo::Implementation] {
            let (method, provider, _) = target.request();
            let name = method.strip_prefix("textDocument/").unwrap();
            assert_eq!(provider, format!("{name}Provider"), "{target:?}");
        }
    }

    #[test]
    fn outline_symbols_and_crumbs() {
        let buffer = Buffer::from_text("class A {\n  m() {\n    x\n  }\n}\nf()\n");
        let r = |a: (u64, u64), b: (u64, u64)| json!({"start": {"line": a.0, "character": a.1}, "end": {"line": b.0, "character": b.1}});
        let result = json!([
            {"name": "A", "kind": 5, "range": r((0, 0), (4, 1)), "selectionRange": r((0, 6), (0, 7)),
             "children": [{"name": "m", "kind": 6, "range": r((1, 2), (3, 3)), "selectionRange": r((1, 2), (1, 3))}]},
            {"name": "f", "kind": 12, "location": {"uri": "file:///a", "range": r((5, 0), (5, 3))}}
        ]);
        let symbols = outline_symbols(&buffer, &result);
        assert_eq!(symbols.len(), 3);
        let names = |offset| crumbs(&symbols, offset).iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        let x = buffer.point_to_offset(2, 4);
        assert_eq!(names(x), ["A", "m"], "outermost first");
        assert_eq!(names(0), ["A"]);
        assert_eq!(names(buffer.point_to_offset(5, 1)), ["f"], "SymbolInformation uses location.range");
        assert!(names(buffer.len_chars()).is_empty());
    }

    #[test]
    fn reads_signature_help() {
        let help = json!({
            "activeSignature": 0,
            "activeParameter": 1,
            "signatures": [{
                "label": "fn max(x: i32, y: i32) -> i32",
                "documentation": {"kind": "markdown", "value": "Largest.\n```rust\nmax(1, 2)\n```"},
                "parameters": [{"label": "x: i32"}, {"label": "y: i32", "documentation": "second"}],
            }],
        });
        let s = signature(&help).unwrap();
        assert_eq!(&s.label[s.active.clone().unwrap()], "y: i32");
        assert_eq!(s.doc, "second\n\nLargest.\nmax(1, 2)");

        // Parameter labels as UTF-16 offsets, activeParameter per signature.
        let help = json!({"signatures": [{"label": "f(😀a, b)", "activeParameter": 0, "parameters": [{"label": [2, 5]}]}]});
        let s = signature(&help).unwrap();
        assert_eq!(&s.label[s.active.unwrap()], "😀a");
        assert_eq!(signature(&json!({"signatures": []})), None);
        assert_eq!(signature(&Value::Null), None);
    }

    #[test]
    fn converts_inlays_and_highlights() {
        let buffer = Buffer::from_text("let 😀x = f(1);");
        let pos = |c: u64| json!({"line": 0, "character": c});
        let result = json!([
            {"position": pos(7), "label": ": i32", "kind": 1},
            {"position": pos(12), "label": [{"value": "a"}, {"value": ":"}], "kind": 2, "paddingRight": true},
            {"position": pos(15), "label": "x
y", "paddingLeft": true},
            {"position": pos(1), "label": 5},
        ]);
        let list = inlays(&buffer, &result);
        let got: Vec<(usize, &str, bool)> = list.iter().map(|i| (i.offset, i.text.as_str(), i.attach_left)).collect();
        assert_eq!(got, [(6, ": i32", true), (11, "a: ", false), (14, " x y", true)], "UTF-16 position → char, label without newlines");

        // Label pieces with a location become links (byte ranges in the hint text) and their tooltips.
        let vec_at = json!({"uri": lsp::path_to_uri(Path::new("/std/vec.rs")), "range": {"start": pos(3), "end": pos(6)}});
        let result = json!([{"position": pos(0), "paddingLeft": true, "tooltip": {"kind": "markdown", "value": "type"}, "label": [
            {"value": ": "}, {"value": "Vec", "location": vec_at, "tooltip": "struct Vec"}, {"value": "<u8>"}
        ]}]);
        let hint = &inlays(&buffer, &result)[0];
        assert_eq!(hint.text, " : Vec<u8>");
        assert_eq!(hint.links.len(), 1);
        assert_eq!(&hint.text[hint.links[0].0.clone()], "Vec");
        assert_eq!(hint.links[0].2["start"], pos(3));
        assert_eq!(hint.tooltip, "type\n\nstruct Vec");

        let r = |a: u64, b: u64| json!({"start": pos(a), "end": pos(b)});
        let result = json!([{"range": r(6, 7)}, {"range": r(0, 3), "kind": 3}, {"range": r(4, 6), "kind": 2}]);
        assert_eq!(document_highlights(&buffer, &result), vec![(5..6, false), (0..3, true), (4..5, false)]);
        assert!(document_highlights(&buffer, &Value::Null).is_empty());
    }

    #[test]
    fn counts_errors_and_warnings() {
        let all = HashMap::from([
            (PathBuf::from("a.rs"), json!([{"severity": 1}, {"severity": 2}, {"message": "no severity"}, {"severity": 3}])),
            (PathBuf::from("b.rs"), json!([{"severity": 2}])),
            (PathBuf::from("c.rs"), Value::Null),
        ]);
        assert_eq!(diagnostic_counts(&all), (2, 2));
    }

    #[test]
    fn matches_watched_files() {
        let root = std::env::temp_dir().join("project");
        let options = json!({"watchers": [
            {"globPattern": "**/*.rs"},
            {"globPattern": {"baseUri": lsp::path_to_uri(&root), "pattern": "Cargo.toml"}, "kind": 4},
            {"globPattern": "[not-valid"},
            {"globPattern": format!("{}/**/*.md", root.join("docs").display())},
        ]});
        let watchers = file_watchers("r1", &options);
        assert_eq!(watchers.len(), 3, "invalid pattern skipped");
        let md = root.join("docs").join("a").join("b.md");
        assert_eq!(watched_file_events(&watchers, &[(md, FileState::Changed)]).len(), 1, "absolute path with OS separators in the pattern");
        let rs = root.join("src").join("Main.RS");
        let toml = root.join("Cargo.toml");
        let paths = [(rs.clone(), FileState::Changed), (toml.clone(), FileState::Created), (root.join("a.txt"), FileState::Deleted), (root.join("sub").join("Cargo.toml"), FileState::Deleted)];
        let events = watched_file_events(&watchers, &paths);
        assert_eq!(events, vec![json!({"uri": lsp::path_to_uri(&rs), "type": 2})], "Cargo.toml registered only for deletion, and only at the root");
        let events = watched_file_events(&watchers, &[(toml.clone(), FileState::Deleted)]);
        assert_eq!(events, vec![json!({"uri": lsp::path_to_uri(&toml), "type": 3})]);
        let changed = [toml.clone(), root.join("target").join("a.o"), rs.clone(), toml.clone()];
        assert_eq!(watched_paths(&watchers.iter().collect::<Vec<_>>(), &changed), [&toml, &rs], "unwatched paths dropped before they are looked up on disk");
        // Intelephense doesn't register patterns: the client-side watcher must catch PHP files.
        let php = file_watchers("c", &server_config::client_watchers("intelephense"));
        let a = root.join("app").join("Exceptions").join("A.php");
        let paths = [(a.clone(), FileState::Created), (root.join("a.rs"), FileState::Changed)];
        assert_eq!(watched_file_events(&php, &paths), vec![json!({"uri": lsp::path_to_uri(&a), "type": 1})], "a new file is sent as created");
    }

    #[test]
    fn exit_reason_shows_stderr_tail() {
        let stderr = (1..=8).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n\n");
        assert_eq!(exit_reason(None, Some(&stderr)), "\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8", "last 6 lines, without empty lines");
        assert_eq!(exit_reason(Some("bad header"), Some("x")), "\nbad header");
        assert_eq!(exit_reason(None, Some("  \n")), "");
    }

    #[test]
    fn crash_restarts_are_limited() {
        let start = Instant::now();
        let mut crashes = Vec::new();
        for i in 0..MAX_CRASHES - 1 {
            assert!(note_crash(&mut crashes, start + Duration::from_secs(i as u64)));
        }
        assert!(!note_crash(&mut crashes, start + Duration::from_secs(10)), "dies too often");
        assert!(note_crash(&mut crashes, start + CRASH_WINDOW + Duration::from_secs(5)), "old ones have expired");
    }

    #[test]
    fn filters_and_orders_code_actions() {
        let result = json!([
            {"title": "Extract", "kind": "refactor"},
            {"title": "Disabled", "disabled": {"reason": "x"}},
            {"title": "Import Foo", "kind": "quickfix", "isPreferred": true},
            {"title": "Organize", "command": "x.organize"},
        ]);
        let actions = code_actions(&result);
        let titles: Vec<&str> = actions.iter().map(|a| a["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Import Foo", "Extract", "Organize"]);
        assert!(code_actions(&Value::Null).is_empty());
    }
}
