//! Editor tools for agents (Claude: the `tubruk` MCP server, Codex: `dynamicTools`, Gemini: an HTTP MCP server; the list is in `agent_view::editor_tools`):
//! diagnostics, definition/references/hover/call hierarchy at a position, file symbols and workspace
//! symbols. All of them
//! read-only. Files not open in a tab can still be queried: their content from disk is registered with the
//! language server as a hidden document (`Workspace::tool_document`). Lines and columns are
//! 1-based, columns in characters (not UTF-16 like LSP).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use editor::{Buffer, Editor};
use futures::future::{Either, join_all, select};
use gpui::{AsyncApp, Context, Task, WeakEntity};
use serde_json::{Value, json};

use super::Workspace;
use super::language::{GoTo, hover_text, locations, position, symbol_entries, tag_kind, utf16_to_byte};

/// Result lists hold at most this many; the total count is still reported.
const MAX_RESULTS: usize = 200;
/// Limit for waiting on a server answer (e.g. still indexing).
const TIMEOUT: Duration = Duration::from_secs(30);

/// LSP `SymbolKind` names (1-based).
const SYMBOL_KINDS: [&str; 26] = [
    "file", "module", "namespace", "package", "class", "method", "property", "field", "constructor", "enum", "interface",
    "function", "variable", "constant", "string", "number", "boolean", "array", "object", "key", "null", "enumMember",
    "struct", "event", "operator", "typeParameter",
];

fn kind_name(kind: u64) -> &'static str {
    (kind as usize).checked_sub(1).and_then(|i| SYMBOL_KINDS.get(i)).copied().unwrap_or("symbol")
}

/// Starting byte of the first occurrence of `word` in `text` as a whole word (if none: the first
/// occurrence of any kind).
fn find_word(text: &str, word: &str) -> Option<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let whole = text.match_indices(word).map(|(i, _)| i).find(|&i| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    });
    whole.or_else(|| text.find(word))
}

/// Char offset for the `line` argument (1-based) and `symbol` (a word on that line) or `column`
/// (1-based). Without either: the first non-space character on that line.
fn tool_offset(buffer: &Buffer, args: &Value) -> Result<usize, String> {
    let line = args["line"].as_u64().filter(|l| *l >= 1).ok_or("`line` (1-based) is required")? as usize - 1;
    if line >= buffer.len_lines() {
        return Err(format!("Line {} is past the end of the file ({} lines)", line + 1, buffer.len_lines()));
    }
    let text = buffer.line(line);
    let col = if let Some(symbol) = args["symbol"].as_str().filter(|s| !s.is_empty()) {
        let byte = find_word(&text, symbol).ok_or_else(|| format!("`{symbol}` was not found on line {}", line + 1))?;
        text[..byte].chars().count()
    } else if let Some(column) = args["column"].as_u64().filter(|c| *c >= 1) {
        (column as usize - 1).min(text.chars().count())
    } else {
        text.chars().take_while(|c| c.is_whitespace()).count()
    };
    Ok(buffer.line_start(line) + col)
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).display().to_string()
}

/// LSP location → `{file, line, column, text}`; `text` is the content of that line.
fn location_json(root: &Path, path: &Path, range: &Value, text: &str) -> Value {
    let line = range["start"]["line"].as_u64().unwrap_or(0) + 1;
    let units = range["start"]["character"].as_u64().unwrap_or(0) as usize;
    let column = utf16_to_byte(text, units).map_or(units, |b| text[..b].chars().count()) + 1;
    json!({"file": relative(root, path), "line": line, "column": column, "text": text.trim()})
}

/// `{count, results}`, truncated at `MAX_RESULTS` (`truncated: true`).
fn results_json(mut results: Vec<Value>) -> Value {
    let count = results.len();
    results.truncate(MAX_RESULTS);
    let mut out = json!({"count": count, "results": results});
    if count > MAX_RESULTS {
        out["truncated"] = json!(true);
    }
    out
}

/// `textDocument/documentSymbol` result: nested (`DocumentSymbol`, children in `children`) or
/// flat with `container` (`SymbolInformation`). Lines 1-based.
fn symbols_json(result: &Value) -> Vec<Value> {
    let list = result.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|s| {
            let name = s["name"].as_str()?;
            let range = s.get("range").or(s["location"].get("range"))?;
            let line = |p: &str| range[p]["line"].as_u64().unwrap_or(0) + 1;
            let mut out = json!({"name": name, "kind": kind_name(s["kind"].as_u64().unwrap_or(0)), "line": line("start"), "endLine": line("end")});
            if let Some(detail) = s["detail"].as_str().filter(|d| !d.is_empty()) {
                out["detail"] = json!(detail);
            }
            if let Some(container) = s["containerName"].as_str().filter(|c| !c.is_empty()) {
                out["container"] = json!(container);
            }
            let children = symbols_json(&s["children"]);
            if !children.is_empty() {
                out["children"] = json!(children);
            }
            Some(out)
        })
        .collect()
}

/// Symbols from tree-sitter (`tags.scm`), for languages without a server or when the server fails.
fn tree_sitter_symbols(buffer: &Buffer, path: &Path) -> Vec<Value> {
    let symbols = Editor::new(buffer.clone(), Some(path.to_path_buf())).symbols();
    symbols
        .iter()
        .map(|s| {
            let line = |offset: usize| buffer.char_to_line(offset) + 1;
            let mut out = json!({"name": s.name, "kind": kind_name(tag_kind(s.kind)), "line": line(s.range.start), "endLine": line(s.range.end)});
            if let Some(parent) = s.parent {
                out["container"] = json!(symbols[parent].name);
            }
            out
        })
        .collect()
}

/// `CallHierarchyItem` → `{name, kind, detail, file, line}` (1-based line of the symbol's name).
fn hierarchy_item(root: &Path, item: &Value) -> Value {
    let file = item["uri"].as_str().and_then(lsp::uri_to_path).map(|p| relative(root, &p)).unwrap_or_default();
    let mut out = json!({
        "name": item["name"],
        "kind": kind_name(item["kind"].as_u64().unwrap_or(0)),
        "file": file,
        "line": item["selectionRange"]["start"]["line"].as_u64().unwrap_or(0) + 1,
    });
    if let Some(detail) = item["detail"].as_str().filter(|d| !d.is_empty()) {
        out["detail"] = json!(detail);
    }
    out
}

/// `incomingCalls` (`from`) / `outgoingCalls` (`to`) result → items plus the line of each call.
fn call_results(root: &Path, result: &Value, incoming: bool) -> Vec<Value> {
    let key = if incoming { "from" } else { "to" };
    result
        .as_array()
        .into_iter()
        .flatten()
        .map(|call| {
            let mut out = hierarchy_item(root, &call[key]);
            let lines: Vec<u64> = call["fromRanges"].as_array().into_iter().flatten().filter_map(|r| r["start"]["line"].as_u64()).map(|l| l + 1).collect();
            out["callLines"] = json!(lines);
            out
        })
        .collect()
}

const NOT_IN_TIME: &str = "The language server did not answer in time (it may still be indexing the project)";

/// Wait for `request`, at most until `timer` finishes.
async fn with_timeout(request: impl Future<Output = Result<Value>>, timer: impl Future<Output = ()>) -> Result<Value, String> {
    match select(Box::pin(request), Box::pin(timer)).await {
        Either::Left((result, _)) => result.map_err(|e| format!("Language server error: {e}")),
        Either::Right(_) => Err(NOT_IN_TIME.into()),
    }
}

/// Errors that go away if the request is retried a little later: the server is still getting ready
/// (`ContentModified`/`ServerCancelled`), or its process stopped before answering (e.g. just
/// replaced by the editor's downloaded version; `sync_lsp` starts it again). Other server errors don't.
fn retryable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<lsp::ResponseError>().is_none() || lsp::ResponseError::is_retryable(error)
}

/// Answers without content: `null`, an empty list, or a hover without text.
fn is_empty_result(result: &Value) -> bool {
    match result {
        Value::Null => true,
        Value::Array(list) => list.is_empty(),
        Value::Object(o) => o.get("contents").is_some_and(|c| hover_text(c).is_empty()),
        _ => false,
    }
}

/// Request to the server owning `path`, retried for at most `TIMEOUT` while its error is `retryable`
/// or the answer is empty while the server is still getting ready (rust-analyzer answers empty while
/// loading the project, rather than delaying its answer).
async fn request_until_ready(this: &WeakEntity<Workspace>, cx: &mut AsyncApp, path: &Path, method: &str, params: &Value) -> Result<Value, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let request = this
            .update(cx, |this, cx| {
                this.sync_lsp(cx);
                this.lsp_request_path(path, method, params.clone())
            })
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("No language server is available for {}", path.display()))?;
        let timer = cx.background_executor().timer(deadline.saturating_duration_since(Instant::now()));
        match select(Box::pin(request), Box::pin(timer)).await {
            Either::Left((Ok(result), _)) => {
                let busy = this.update(cx, |this, _| this.path_busy(path)).unwrap_or(false);
                if !(busy && is_empty_result(&result) && Instant::now() < deadline) {
                    return Ok(result);
                }
                cx.background_executor().timer(Duration::from_millis(500)).await;
            }
            Either::Left((Err(e), _)) if retryable(&e) && Instant::now() < deadline => {
                cx.background_executor().timer(Duration::from_millis(500)).await;
            }
            Either::Left((Err(e), _)) => return Err(format!("Language server error: {e}")),
            Either::Right(_) => return Err(NOT_IN_TIME.into()),
        }
    }
}

type ToolTask = Task<Result<String, String>>;

impl Workspace {
    /// Run an editor tool called by the agent.
    pub(super) fn agent_tool(&mut self, call: &agent_protocol::ToolCall, cx: &mut Context<Self>) -> ToolTask {
        let args = &call.arguments;
        let task = match call.name.as_str() {
            "getDiagnostics" => {
                // Via the URI so the drive letter matches the keys from the server.
                let only = args["uri"]
                    .as_str()
                    .filter(|u| !u.is_empty())
                    .map(|u| self.tool_path(u))
                    .map(|p| lsp::uri_to_path(&lsp::path_to_uri(&p)).unwrap_or(p));
                return Task::ready(Ok(self.diagnostics_tool(only.as_deref())));
            }
            "documentSymbols" => self.document_symbols_tool(args, cx),
            "workspaceSymbols" => self.workspace_symbols_tool(args, cx),
            "goToDefinition" | "findReferences" | "hover" => self.position_tool(&call.name, args, cx),
            "callHierarchy" => self.call_hierarchy_tool(args, cx),
            name => Err(format!("Unknown tool: {name}")),
        };
        task.unwrap_or_else(|e| Task::ready(Err(e)))
    }

    fn project_root(&self) -> PathBuf {
        self.project.as_ref().map(|p| p.root.clone()).unwrap_or_default()
    }

    /// Path from an argument: a `file://` URI, an absolute path, or relative to the project folder.
    fn tool_path(&self, file: &str) -> PathBuf {
        lsp::uri_to_path(file).unwrap_or_else(|| match Path::new(file) {
            p if p.is_absolute() => p.to_path_buf(),
            p => self.project_root().join(p),
        })
    }

    fn tool_file(&mut self, args: &Value, cx: &mut Context<Self>) -> Result<(PathBuf, Buffer), String> {
        let file = args["file"].as_str().filter(|f| !f.is_empty()).ok_or("`file` is required")?;
        let path = self.tool_path(file);
        self.tool_document(&path, cx)
    }

    /// `goToDefinition`, `findReferences`, `hover` at a position.
    fn position_tool(&mut self, tool: &str, args: &Value, cx: &mut Context<Self>) -> Result<ToolTask, String> {
        let (path, buffer) = self.tool_file(args, cx)?;
        let offset = tool_offset(&buffer, args)?;
        let (method, provider, mut params) = match tool {
            "hover" => ("textDocument/hover", "hoverProvider", json!({})),
            "findReferences" => {
                let declaration = args["includeDeclaration"].as_bool().unwrap_or(true);
                ("textDocument/references", "referencesProvider", json!({"context": {"includeDeclaration": declaration}}))
            }
            _ => {
                let target = match args["kind"].as_str().unwrap_or("definition") {
                    "definition" => GoTo::Definition,
                    "declaration" => GoTo::Declaration,
                    "typeDefinition" => GoTo::TypeDefinition,
                    "implementation" => GoTo::Implementation,
                    other => return Err(format!("Unknown kind `{other}`")),
                };
                let (method, provider, _) = target.request();
                (method, provider, json!({}))
            }
        };
        match self.path_supports(&path, provider) {
            None => return Err(format!("No language server is available for {}", path.display())),
            Some(false) => return Err(format!("The language server for {} does not support {method}", path.display())),
            Some(true) => {}
        }
        params["position"] = position(&buffer, offset);
        let root = self.project_root();
        let hover = tool == "hover";
        Ok(cx.spawn(async move |this, cx| {
            let result = request_until_ready(&this, cx, &path, method, &params).await?;
            if hover {
                let text = hover_text(&result["contents"]);
                return Ok(if text.is_empty() { "No hover information at this position".into() } else { text });
            }
            let list = locations(&result);
            this.update(cx, |this, cx| {
                let texts = this.location_lines(&list, cx);
                let results = list.iter().zip(&texts).map(|((p, r), t)| location_json(&root, p, r, t)).collect();
                results_json(results).to_string()
            })
            .map_err(|e| e.to_string())
        }))
    }

    /// `documentSymbols`: from the language server if there is one, otherwise (or if the server fails)
    /// from tree-sitter.
    fn document_symbols_tool(&mut self, args: &Value, cx: &mut Context<Self>) -> Result<ToolTask, String> {
        let (path, buffer) = self.tool_file(args, cx)?;
        let fallback = json!({"source": "tree-sitter", "symbols": tree_sitter_symbols(&buffer, &path)}).to_string();
        if self.path_supports(&path, "documentSymbolProvider") != Some(true) {
            return Ok(Task::ready(Ok(fallback)));
        }
        Ok(cx.spawn(async move |this, cx| {
            let symbols = request_until_ready(&this, cx, &path, "textDocument/documentSymbol", &json!({})).await.map(|r| symbols_json(&r));
            Ok(match symbols {
                Ok(symbols) if !symbols.is_empty() => json!({"source": "languageServer", "symbols": symbols}).to_string(),
                _ => fallback,
            })
        }))
    }

    /// `callHierarchy`: prepare the item at that position, then callers/callees one level deep.
    fn call_hierarchy_tool(&mut self, args: &Value, cx: &mut Context<Self>) -> Result<ToolTask, String> {
        let (path, buffer) = self.tool_file(args, cx)?;
        let offset = tool_offset(&buffer, args)?;
        let incoming = match args["direction"].as_str().unwrap_or("incoming") {
            "incoming" => true,
            "outgoing" => false,
            other => return Err(format!("Unknown direction `{other}`")),
        };
        match self.path_supports(&path, "callHierarchyProvider") {
            None => return Err(format!("No language server is available for {}", path.display())),
            Some(false) => return Err(format!("The language server for {} does not support call hierarchy", path.display())),
            Some(true) => {}
        }
        let params = json!({"position": position(&buffer, offset)});
        let root = self.project_root();
        Ok(cx.spawn(async move |this, cx| {
            let prepared = request_until_ready(&this, cx, &path, "textDocument/prepareCallHierarchy", &params).await?;
            let item = prepared.as_array().and_then(|l| l.first()).cloned().ok_or("No function or method at this position")?;
            let method = if incoming { "callHierarchy/incomingCalls" } else { "callHierarchy/outgoingCalls" };
            let calls = request_until_ready(&this, cx, &path, method, &json!({"item": item})).await?;
            let mut out = results_json(call_results(&root, &calls, incoming));
            out["symbol"] = hierarchy_item(&root, &item);
            out["direction"] = json!(if incoming { "incoming" } else { "outgoing" });
            Ok(out.to_string())
        }))
    }

    fn workspace_symbols_tool(&mut self, args: &Value, cx: &mut Context<Self>) -> Result<ToolTask, String> {
        let query = args["query"].as_str().ok_or("`query` is required")?.to_string();
        let requests = self.workspace_symbol_requests(&query);
        if requests.is_empty() {
            return Err("No running language server provides workspace symbols; servers start when a file of their \
                        language is opened (documentSymbols on any file of that language starts one)"
                .into());
        }
        let root = self.project_root();
        Ok(cx.spawn(async move |_, cx| {
            let all = async { Ok(json!(join_all(requests).await.into_iter().filter_map(Result::ok).collect::<Vec<_>>())) };
            let all = with_timeout(all, cx.background_executor().timer(TIMEOUT)).await?;
            let results = all
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|r| symbol_entries(r, None))
                .map(|e| {
                    let line = e.range["start"]["line"].as_u64().unwrap_or(0) + 1;
                    json!({"name": e.name, "kind": kind_name(e.kind), "container": e.container, "file": relative(&root, &e.path), "line": line})
                })
                .collect();
            Ok(results_json(results).to_string())
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_from_line_symbol_or_column() {
        let buffer = Buffer::from_text("fn main() {\n    let xs = max(x, xs);\n}\n");
        let at = |args: Value| tool_offset(&buffer, &args);
        let line2 = buffer.line_start(1);
        assert_eq!(at(json!({"line": 2, "symbol": "xs"})), Ok(line2 + 8), "first whole word, not part of another `xs`");
        assert_eq!(at(json!({"line": 2, "symbol": "x"})), Ok(line2 + 17), "`x` inside `xs` is skipped");
        assert_eq!(at(json!({"line": 2, "column": 5})), Ok(line2 + 4));
        assert_eq!(at(json!({"line": 2})), Ok(line2 + 4), "no column: first non-space");
        assert!(at(json!({"line": 9})).unwrap_err().contains("past the end"));
        assert!(at(json!({"line": 2, "symbol": "nope"})).is_err());
        assert!(at(json!({})).is_err());
    }

    #[test]
    fn only_transient_errors_are_retried() {
        let server = |code| anyhow::Error::new(lsp::ResponseError { code, message: String::new() });
        assert!(retryable(&server(-32801)), "content modified");
        assert!(retryable(&anyhow::anyhow!("language server stopped before responding")));
        assert!(!retryable(&server(-32603)), "ordinary server errors are reported immediately");
        assert!(is_empty_result(&Value::Null) && is_empty_result(&json!([])) && is_empty_result(&json!({"contents": ""})));
        assert!(!is_empty_result(&json!([{"uri": "file:///a"}])) && !is_empty_result(&json!({"contents": "fn a()"})));
    }

    #[test]
    fn locations_and_symbols_for_claude() {
        // LSP columns in UTF-16: `é` is one unit, emoji two units.
        let range = json!({"start": {"line": 4, "character": 4}});
        let got = location_json(Path::new("/p"), Path::new("/p/src/a.rs"), &range, "  😀x = 1");
        assert_eq!(got["line"], 5);
        assert_eq!(got["column"], 4, "😀 = 2 UTF-16 units but 1 character");
        assert_eq!(got["text"], "😀x = 1");

        let many = results_json((0..250).map(|i| json!(i)).collect());
        assert_eq!((many["count"].as_u64(), many["results"].as_array().unwrap().len(), many["truncated"].as_bool()), (Some(250), MAX_RESULTS, Some(true)));

        let r = |a: u64, b: u64| json!({"start": {"line": a, "character": 0}, "end": {"line": b, "character": 0}});
        let nested = json!([{"name": "A", "kind": 23, "range": r(0, 9), "selectionRange": r(0, 0), "children": [
            {"name": "m", "kind": 6, "detail": "fn(&self)", "range": r(2, 4), "selectionRange": r(2, 2)}
        ]}]);
        let got = symbols_json(&nested);
        assert_eq!(got[0]["kind"], "struct");
        assert_eq!((got[0]["line"].as_u64(), got[0]["endLine"].as_u64()), (Some(1), Some(10)));
        assert_eq!(got[0]["children"][0]["detail"], "fn(&self)");
        assert_eq!(kind_name(0), "symbol");

        let buffer = Buffer::from_text("struct A;\nimpl A {\n    fn m(&self) {}\n}\n");
        let ts = tree_sitter_symbols(&buffer, Path::new("a.rs"));
        let m = ts.iter().find(|s| s["name"] == "m").unwrap();
        let at = |line: u64| json!({"start": {"line": line, "character": 3}, "end": {"line": line, "character": 6}});
        let calls = json!([{"from": {"name": "main", "kind": 12, "detail": "fn main()", "uri": lsp::path_to_uri(Path::new("/p/src/main.rs")), "selectionRange": at(2)}, "fromRanges": [at(4), at(7)]}]);
        let got = call_results(Path::new("/p"), &calls, true);
        assert_eq!(got[0]["kind"], "function");
        assert_eq!((got[0]["line"].as_u64(), got[0]["detail"].as_str()), (Some(3), Some("fn main()")));
        assert_eq!(got[0]["callLines"], json!([5, 8]));
        assert!(call_results(Path::new("/p"), &calls, false)[0]["name"].is_null(), "outgoing reads `to`");
        assert_eq!((m["kind"].as_str(), m["line"].as_u64(), m["container"].as_str()), (Some("method"), Some(3), Some("A")));
    }
}
