//! Language Server Protocol client: server process over stdio with JSON-RPC framing
//! (`Content-Length: N\r\n\r\n<json>`), requests with futures, notifications via callback,
//! plus URI, languageId, and snippet helpers.
//!
//! Messages are raw `serde_json::Value`; LSP structures are read by callers as needed.

use std::collections::HashMap;
use std::future::Future;
use std::io::{self, BufRead, BufReader, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures::channel::oneshot;
use serde_json::{Value, json};

pub mod install;

pub fn encode(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Read one message from `r`; `Ok(None)` if the stream has ended.
pub fn read_message(r: &mut impl BufRead) -> Result<Option<Value>> {
    let mut len = None;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            len = Some(value.trim().parse::<usize>().context("invalid Content-Length")?);
        }
    }
    let Some(len) = len else { bail!("LSP header without Content-Length") };
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Name of the fake "notification" sent to the callback when the server process stops.
pub const EXITED: &str = "$/exited";

/// Key in `params` of a server request the UI must answer (`workspace/applyEdit`): request id for
/// `Client::respond`.
pub const REQUEST_ID: &str = "$requestId";

/// Error answer from the server (`ResponseError`); get it from `anyhow::Error` with `downcast_ref`.
#[derive(Debug)]
pub struct ResponseError {
    pub code: i64,
    pub message: String,
}

impl ResponseError {
    /// Document changed or server not ready yet (`ContentModified`, `ServerCancelled`): the same
    /// request is worth retrying.
    pub fn is_retryable(error: &anyhow::Error) -> bool {
        error.downcast_ref::<Self>().is_some_and(|e| matches!(e.code, -32801 | -32802))
    }
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ResponseError {}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

/// One language server process. Used from one thread (UI); pipe reading and writing
/// run on their own threads. When dropped, the server is asked to shut down and then killed.
pub struct Client {
    outgoing: mpsc::Sender<Value>,
    pending: Pending,
    next_id: AtomicU64,
    capabilities: Arc<OnceLock<Value>>,
    /// Settings tree for `workspace/configuration` (see `configuration_section`).
    configuration: Arc<Mutex<Value>>,
    child: Option<Child>,
}

impl Client {
    /// Run the server and send `initialize` for folder `root`. Other messages sent
    /// before the server answers `initialize` are held until `initialized` is sent.
    /// `initialization_options` (`Null` = none) goes into `initialize`; `configuration` is the
    /// settings tree the server reads via `workspace/configuration`.
    /// `on_notification(method, params)` is called from the reader thread.
    pub fn spawn(
        mut command: Command,
        root: &Path,
        initialization_options: Value,
        configuration: Value,
        on_notification: impl Fn(&str, Value) + Send + 'static,
    ) -> io::Result<Self> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        // The stderr tail is sent when its pipe closes, to be reported together with `EXITED`.
        let stderr = child.stderr.take().expect("stderr is piped");
        let (stderr_tx, stderr_rx) = mpsc::channel();
        std::thread::spawn(move || stderr_tx.send(tail(BufReader::new(stderr), 20)));
        let (tx, rx) = mpsc::channel();
        let mut params = initialize_params(root);
        if !initialization_options.is_null() {
            params["initializationOptions"] = initialization_options;
        }
        let folders = params["workspaceFolders"].clone();
        tx.send(message(Some(0), "initialize", params)).expect("receiver is still alive");
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::spawn(move || write_loop(stdin, rx, ready_rx));
        let pending = Pending::default();
        let capabilities = Arc::new(OnceLock::new());
        let configuration = Arc::new(Mutex::new(configuration));
        let reader = Reader {
            tx: tx.clone(),
            pending: pending.clone(),
            capabilities: capabilities.clone(),
            configuration: configuration.clone(),
            folders,
            ready: ready_tx,
            stderr: stderr_rx,
        };
        std::thread::spawn(move || reader.run(stdout, on_notification));
        Ok(Self { outgoing: tx, pending, next_id: AtomicU64::new(1), capabilities, configuration, child: Some(child) })
    }

    /// Replace the settings tree and notify the server (`workspace/didChangeConfiguration`); servers
    /// using `workspace/configuration` will request it again.
    pub fn set_configuration(&self, configuration: Value) {
        *self.configuration.lock().unwrap() = configuration.clone();
        self.notify("workspace/didChangeConfiguration", json!({"settings": configuration}));
    }

    /// `capabilities` from the `initialize` answer (`None` until answered).
    pub fn capabilities(&self) -> Option<&Value> {
        self.capabilities.get()
    }

    /// The server declares support for `provider` (e.g. `hoverProvider`): `true` or an object.
    pub fn supports(&self, provider: &str) -> bool {
        self.capabilities().and_then(|c| c.get(provider)).is_some_and(|v| v.as_bool() != Some(false) && !v.is_null())
    }

    /// Answer a server request forwarded to the UI (`params[REQUEST_ID]`).
    pub fn respond(&self, id: Value, result: Value) {
        let _ = self.outgoing.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.outgoing.send(message(None, method, params));
    }

    /// The server accepts document changes per range (`TextDocumentSyncKind::Incremental`).
    pub fn incremental_sync(&self) -> bool {
        let sync = self.capabilities().map_or(&Value::Null, |c| &c["textDocumentSync"]);
        sync.as_u64().or(sync["change"].as_u64()) == Some(2)
    }

    /// The server wants `textDocument/didSave`: `Some(include_text)`, `None` if not.
    pub fn save_sync(&self) -> Option<bool> {
        save_sync(self.capabilities().map_or(&Value::Null, |c| &c["textDocumentSync"]))
    }

    /// Send a request; the future completes with `result`, or an error from the server/a stopped process.
    /// A future dropped before being answered sends `$/cancelRequest` so the server stops
    /// working on it.
    pub fn request(&self, method: &str, params: Value) -> impl Future<Output = Result<Value>> + use<> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let sent = self.outgoing.send(message(Some(id), method, params));
        let cancel = Cancel { id, outgoing: self.outgoing.clone(), pending: self.pending.clone() };
        async move {
            let _cancel = cancel;
            sent.map_err(|_| anyhow!("language server has stopped"))?;
            rx.await.map_err(|_| anyhow!("language server stopped before responding"))?
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.outgoing.send(message(Some(id), "shutdown", Value::Null));
        let _ = self.outgoing.send(message(None, "exit", Value::Null));
        if let Some(child) = self.child.take() {
            platform::reap(child, Duration::from_secs(2));
        }
    }
}

/// Carried by a request future; when dropped before the answer arrives, the request is cancelled.
struct Cancel {
    id: u64,
    outgoing: mpsc::Sender<Value>,
    pending: Pending,
}

impl Drop for Cancel {
    fn drop(&mut self) {
        if self.pending.lock().unwrap().remove(&self.id).is_some() {
            let _ = self.outgoing.send(message(None, "$/cancelRequest", json!({"id": self.id})));
        }
    }
}

/// Read `r` to the end and return the last `keep` non-empty lines.
fn tail(r: impl BufRead, keep: usize) -> String {
    let mut lines = std::collections::VecDeque::with_capacity(keep);
    for line in r.split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line).trim_end().to_string();
        if line.is_empty() {
            continue;
        }
        if lines.len() == keep {
            lines.pop_front();
        }
        lines.push_back(line);
    }
    Vec::from(lines).join("\n")
}

fn message(id: Option<u64>, method: &str, params: Value) -> Value {
    let mut m = json!({"jsonrpc": "2.0", "method": method, "params": params});
    if let Some(id) = id {
        m["id"] = id.into();
    }
    m
}

fn write_loop(mut stdin: ChildStdin, rx: mpsc::Receiver<Value>, ready: mpsc::Receiver<()>) {
    let mut write = |m: &Value| stdin.write_all(&encode(m)).and_then(|_| stdin.flush()).is_ok();
    // The first message is always `initialize`; the rest wait for its answer.
    let Ok(init) = rx.recv() else { return };
    if !write(&init) || ready.recv().is_err() || !write(&message(None, "initialized", json!({}))) {
        return;
    }
    for m in rx {
        if !write(&m) {
            break;
        }
    }
}

struct Reader {
    tx: mpsc::Sender<Value>,
    pending: Pending,
    capabilities: Arc<OnceLock<Value>>,
    configuration: Arc<Mutex<Value>>,
    /// Answer to `workspace/workspaceFolders`: same as what was sent in `initialize`.
    folders: Value,
    ready: mpsc::Sender<()>,
    stderr: mpsc::Receiver<String>,
}

impl Reader {
    /// Read messages until stdout ends or breaks, then send `EXITED` with
    /// `{"error": read/parse error message or null, "stderr": last stderr lines}`.
    fn run(self, stdout: ChildStdout, on_notification: impl Fn(&str, Value)) {
        let mut stdout = BufReader::with_capacity(64 * 1024, stdout);
        let error = loop {
            match read_message(&mut stdout) {
                Ok(Some(m)) => self.handle(m, &on_notification),
                Ok(None) => break None,
                Err(e) => break Some(format!("{e:#}")),
            }
        };
        // Sender dropped → requests still waiting complete with an error.
        self.pending.lock().unwrap().clear();
        // A process that exited closes stderr shortly; one still alive (broken stdout) is not
        // waited on for long.
        let stderr = self.stderr.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
        on_notification(EXITED, json!({"error": error, "stderr": stderr}));
    }

    fn handle(&self, mut m: Value, on_notification: &impl Fn(&str, Value)) {
        let params = m.get_mut("params").map(Value::take).unwrap_or_default();
        let method = m.get("method").and_then(Value::as_str).map(str::to_string);
        let id = m.get("id").cloned();
        match (method.as_deref(), id) {
            // Request from the server: give a minimal answer so the server doesn't wait.
            (Some(method), Some(id)) => {
                let result = match method {
                    "workspace/configuration" => {
                        let config = self.configuration.lock().unwrap();
                        let items = params["items"].as_array().map(Vec::as_slice).unwrap_or_default();
                        items.iter().map(|item| configuration_section(&config, item["section"].as_str())).collect()
                    }
                    "workspace/workspaceFolders" => self.folders.clone(),
                    // Answered by the UI via `Client::respond` after the edit is actually applied; the
                    // request id is included in `params` as `REQUEST_ID`.
                    "workspace/applyEdit" => {
                        let mut params = params;
                        params[REQUEST_ID] = id;
                        return on_notification(method, params);
                    }
                    _ => Value::Null,
                };
                let _ = self.tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                on_notification(method, params);
            }
            (Some(method), None) => on_notification(method, params),
            (None, Some(id)) => {
                let result = match m.get("error") {
                    Some(e) => Err(ResponseError {
                        code: e["code"].as_i64().unwrap_or(0),
                        message: e["message"].as_str().unwrap_or("error without message").to_string(),
                    }
                    .into()),
                    None => Ok(m.get_mut("result").map(Value::take).unwrap_or_default()),
                };
                match id.as_u64() {
                    Some(0) => match result {
                        Ok(mut r) => {
                            let _ = self.capabilities.set(r["capabilities"].take());
                            let _ = self.ready.send(());
                        }
                        Err(e) => on_notification(
                            "window/showMessage",
                            json!({"type": 1, "message": format!("initialize failed: {e}")}),
                        ),
                    },
                    Some(id) => {
                        if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                            let _ = tx.send(result);
                        }
                    }
                    None => {}
                }
            }
            (None, None) => {}
        }
    }
}

/// Part `section` (dotted, e.g. `python.analysis`) of the settings tree; `None` = the whole
/// tree, missing part = `null` (the server uses its default).
/// `textDocumentSync.save` → `Some(includeText)`. The numeric form (old versions) is taken as wanting
/// `didSave` without text, like vscode-languageclient. Without `save`, `didSave` is not sent:
/// the Dart server answers it with an "Unknown method" error.
fn save_sync(sync: &Value) -> Option<bool> {
    match sync {
        Value::Number(_) => Some(false),
        _ => match &sync["save"] {
            Value::Bool(true) => Some(false),
            Value::Object(o) => Some(o.get("includeText").and_then(Value::as_bool).unwrap_or(false)),
            _ => None,
        },
    }
}

fn configuration_section(tree: &Value, section: Option<&str>) -> Value {
    let Some(section) = section.filter(|s| !s.is_empty()) else { return tree.clone() };
    section.split('.').try_fold(tree, |node, part| node.get(part)).cloned().unwrap_or_default()
}

/// Standard LSP semantic token types the client recognizes (the server legend may contain more).
const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "namespace", "type", "class", "enum", "interface", "struct", "typeParameter", "parameter", "variable", "property",
    "enumMember", "event", "function", "method", "macro", "keyword", "modifier", "comment", "string", "number", "regexp",
    "operator", "decorator", "label",
];
const SEMANTIC_TOKEN_MODIFIERS: &[&str] = &[
    "declaration", "definition", "readonly", "static", "deprecated", "abstract", "async", "modification", "documentation",
    "defaultLibrary",
];

fn initialize_params(root: &Path) -> Value {
    let uri = path_to_uri(root);
    let name = root.file_name().map_or_else(|| uri.clone(), |n| n.to_string_lossy().into_owned());
    json!({
        "processId": std::process::id(),
        "clientInfo": {"name": "tubruk"},
        "rootUri": uri,
        "rootPath": root,
        "workspaceFolders": [{"uri": uri, "name": name}],
        "capabilities": {
            "general": {"positionEncodings": ["utf-16"]},
            // Without this, servers (intelephense, rust-analyzer) don't send `$/progress`, so
            // long indexing isn't visible in the status bar.
            "window": {"workDoneProgress": true},
            // rust-analyzer client commands run by the editor (code lens Run/Debug/references).
            "experimental": {"commands": {"commands": [
                "rust-analyzer.runSingle", "rust-analyzer.debugSingle", "rust-analyzer.showReferences"
            ]}},
            "workspace": {
                "configuration": true,
                "didChangeConfiguration": {},
                "didChangeWatchedFiles": {"dynamicRegistration": true},
                "inlayHint": {"refreshSupport": true},
                "semanticTokens": {"refreshSupport": true},
                "codeLens": {"refreshSupport": true},
                "symbol": {},
                "workspaceFolders": true,
                "applyEdit": true,
                "workspaceEdit": {"documentChanges": true, "resourceOperations": ["create", "rename", "delete"]},
                "fileOperations": {"willRename": true, "didRename": true}
            },
            "textDocument": {
                "synchronization": {"didSave": true},
                "publishDiagnostics": {"tagSupport": {"valueSet": [1, 2]}},
                "documentHighlight": {},
                "linkedEditingRange": {},
                "inlayHint": {},
                // Like VS Code: only whole lines, the server doesn't hide the closing `}`.
                "foldingRange": {"lineFoldingOnly": true, "foldingRangeKind": {"valueSet": ["comment", "imports", "region"]}},
                "hover": {"contentFormat": ["markdown", "plaintext"]},
                "definition": {"linkSupport": true},
                "declaration": {"linkSupport": true},
                "typeDefinition": {"linkSupport": true},
                "implementation": {"linkSupport": true},
                "references": {},
                "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                "completion": {"completionItem": {
                    "snippetSupport": true,
                    "commitCharactersSupport": true,
                    "insertReplaceSupport": true,
                    "preselectSupport": true,
                    "deprecatedSupport": true,
                    "tagSupport": {"valueSet": [1]},
                    "labelDetailsSupport": true,
                    "documentationFormat": ["markdown", "plaintext"],
                    "resolveSupport": {"properties": ["documentation", "detail", "additionalTextEdits"]}
                }},
                "signatureHelp": {
                    "signatureInformation": {
                        "documentationFormat": ["plaintext", "markdown"],
                        "parameterInformation": {"labelOffsetSupport": true},
                        "activeParameterSupport": true
                    }
                },
                "codeAction": {
                    "codeActionLiteralSupport": {"codeActionKind": {"valueSet": [
                        "", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite",
                        "source", "source.organizeImports"
                    ]}},
                    "isPreferredSupport": true,
                    "disabledSupport": true,
                    "dataSupport": true,
                    "resolveSupport": {"properties": ["edit"]}
                },
                "rename": {"prepareSupport": true},
                "formatting": {},
                "rangeFormatting": {},
                "onTypeFormatting": {},
                "semanticTokens": {
                    "requests": {"range": true, "full": {"delta": true}},
                    "tokenTypes": SEMANTIC_TOKEN_TYPES,
                    "tokenModifiers": SEMANTIC_TOKEN_MODIFIERS,
                    "formats": ["relative"],
                    "overlappingTokenSupport": false,
                    "multilineTokenSupport": false,
                    "augmentsSyntaxTokens": true
                },
                "codeLens": {},
                "callHierarchy": {},
                "typeHierarchy": {}
            }
        }
    })
}

// ---------- URI ----------

/// Absolute path → `file://` URI (characters outside the safe set are percent-encoded).
pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from(if s.starts_with('/') { "file://" } else { "file:///" });
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `file://` URI → path. Drive letters (`/c%3A/x`) are returned as `C:\x`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let mut bytes = Vec::with_capacity(rest.len());
    let mut i = 0;
    let b = rest.as_bytes();
    while i < b.len() {
        if b[i] == b'%' && let Some(v) = rest.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            bytes.push(v);
            i += 3;
        } else {
            bytes.push(b[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(bytes).ok()?;
    let d = s.as_bytes();
    if d.len() >= 3 && d[0] == b'/' && d[1].is_ascii_alphabetic() && d[2] == b':' {
        let path = format!("{}{}", (d[1] as char).to_ascii_uppercase(), &s[2..]);
        return Some(PathBuf::from(path.replace('/', std::path::MAIN_SEPARATOR_STR)));
    }
    Some(PathBuf::from(s))
}

/// LSP `languageId` for file `path` (from its extension, or the file name for `Dockerfile`
/// and the like). Unknown extensions are used as is (`go`, `php`, `java`, ...).
pub fn language_id(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let id = match ext.as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" | "pyw" | "pyi" => "python",
        "h" | "c" => "c",
        "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" | "tpp" | "ixx" | "cppm" => "cpp",
        "cu" | "cuh" => "cuda-cpp",
        "m" => "objective-c",
        "mm" => "objective-cpp",
        "cs" | "csx" => "csharp",
        "kt" | "kts" => "kotlin",
        "sc" | "sbt" => "scala",
        "gradle" | "gvy" => "groovy",
        "rb" | "rake" | "gemspec" | "ru" => "ruby",
        "phtml" => "php",
        "ex" | "exs" => "elixir",
        "erl" | "hrl" => "erlang",
        "hs" => "haskell",
        "ml" => "ocaml",
        "mli" => "ocaml.interface",
        "fs" | "fsx" | "fsi" => "fsharp",
        "zon" => "zig",
        "tf" | "tfvars" => "terraform",
        "gql" | "graphqls" => "graphql",
        "sh" | "bash" | "zsh" | "ksh" => "shellscript",
        "ps1" | "psm1" | "psd1" => "powershell",
        "bat" | "cmd" => "bat",
        "md" | "markdown" => "markdown",
        "yml" | "yaml" => "yaml",
        "htm" | "html" | "xhtml" => "html",
        "xsd" | "xsl" | "xslt" | "svg" | "plist" | "xaml" | "csproj" | "fsproj" | "vbproj" | "props" | "targets" => "xml",
        "jsonc" => "jsonc",
        "json5" => "json5",
        "mk" | "mak" => "makefile",
        "erb" => "erb",
        "glsl" | "vert" | "frag" | "geom" | "comp" | "tesc" | "tese" => "glsl",
        "" => match name.as_str() {
            "dockerfile" | "containerfile" => "dockerfile",
            "makefile" | "gnumakefile" => "makefile",
            "gemfile" | "rakefile" | "podfile" | "vagrantfile" => "ruby",
            "jenkinsfile" => "groovy",
            _ => "plaintext",
        },
        "txt" if name == "cmakelists.txt" => "cmake",
        "txt" => "plaintext",
        other => return other.to_string(),
    };
    id.to_string()
}

// ---------- snippet ----------

/// Escape `text` so it reads literally inside a snippet.
pub fn escape_snippet(text: &str) -> String {
    text.replace('\\', "\\\\").replace('$', "\\$").replace('}', "\\}")
}

/// Replace snippet variables (`$NAME`, `${NAME}`, `${NAME:default}`) whose value is given by
/// `value` with that value (escaped). Variables without a value use their default text if any,
/// otherwise they are left alone; tabstops (`$1`, `${1:x}`) are not touched.
pub fn resolve_snippet_variables(snippet: &str, value: impl Fn(&str) -> Option<String>) -> String {
    let chars: Vec<char> = snippet.chars().collect();
    let name_len = |from: usize| {
        let first = chars.get(from).is_some_and(|c| c.is_ascii_alphabetic() || *c == '_');
        if !first {
            return 0;
        }
        chars[from..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').count()
    };
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            out.extend(&chars[i..i + 2]);
            i += 2;
            continue;
        }
        if c == '$' && name_len(i + 1) > 0 {
            let n = name_len(i + 1);
            let name: String = chars[i + 1..i + 1 + n].iter().collect();
            match value(&name) {
                Some(v) => out.push_str(&escape_snippet(&v)),
                None => out.extend(&chars[i..i + 1 + n]),
            }
            i += 1 + n;
            continue;
        }
        if c == '$' && chars.get(i + 1) == Some(&'{') && name_len(i + 2) > 0 {
            let n = name_len(i + 2);
            let name: String = chars[i + 2..i + 2 + n].iter().collect();
            // Its matching `}`, skipping nested `${..}` in the default text.
            let (mut depth, mut end) = (0usize, None);
            let mut j = i + 2 + n;
            while j < chars.len() {
                match chars[j] {
                    '\\' => j += 1,
                    '{' => depth += 1,
                    '}' if depth == 0 => {
                        end = Some(j);
                        break;
                    }
                    '}' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let Some(end) = end else {
                out.extend(&chars[i..]);
                break;
            };
            let default = (chars.get(i + 2 + n) == Some(&':')).then(|| chars[i + 3 + n..end].iter().collect::<String>());
            match (value(&name), default) {
                (Some(v), _) => out.push_str(&escape_snippet(&v)),
                (None, Some(d)) => out.push_str(&d),
                (None, None) => out.extend(&chars[i..=end]),
            }
            i = end + 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Turn an LSP snippet (`foo(${1:x}, $2)$0`) into plain text plus tabstop ranges (char) in
/// Tab order: `$1`, `$2`, ..., then `$0` (or the end of the text if absent). Each tabstop holds
/// all occurrences of its number (the same placeholder is edited together).
// ponytail: variables (`$TM_FILENAME`) are left as is, choices `${1|a,b|}` take the
// first one without a choice menu.
pub fn expand_snippet(snippet: &str) -> (String, Vec<Vec<Range<usize>>>) {
    let mut out = String::new();
    let mut len = 0usize;
    let mut stops: Vec<(u32, Range<usize>)> = Vec::new();
    // `${n:` placeholders not closed yet: (number, start).
    let mut open: Vec<(u32, usize)> = Vec::new();
    let chars: Vec<char> = snippet.chars().collect();
    let mut i = 0;
    let push = |out: &mut String, len: &mut usize, c: char| {
        out.push(c);
        *len += 1;
    };
    while i < chars.len() {
        let c = chars[i];
        let digits = |from: usize| chars[from..].iter().take_while(|c| c.is_ascii_digit()).count();
        if c == '\\' && i + 1 < chars.len() {
            push(&mut out, &mut len, chars[i + 1]);
            i += 2;
        } else if c == '$' && digits(i + 1) > 0 {
            let n = digits(i + 1);
            let num: u32 = chars[i + 1..i + 1 + n].iter().collect::<String>().parse().unwrap_or(0);
            stops.push((num, len..len));
            i += 1 + n;
        } else if c == '$' && chars.get(i + 1) == Some(&'{') && digits(i + 2) > 0 {
            let n = digits(i + 2);
            let num: u32 = chars[i + 2..i + 2 + n].iter().collect::<String>().parse().unwrap_or(0);
            i += 2 + n;
            match chars.get(i) {
                Some(':') => {
                    open.push((num, len));
                    i += 1;
                }
                Some('|') => {
                    let end = chars[i..].iter().position(|&c| c == '}').map_or(chars.len(), |p| i + p);
                    let choice: String = chars[i + 1..end].iter().collect();
                    let first = choice.trim_end_matches('|').split(',').next().unwrap_or("").to_string();
                    let start = len;
                    first.chars().for_each(|c| push(&mut out, &mut len, c));
                    stops.push((num, start..len));
                    i = end + 1;
                }
                _ => {
                    stops.push((num, len..len));
                    i += 1; // `}`
                }
            }
        } else if c == '}' && !open.is_empty() {
            let (num, start) = open.pop().unwrap();
            stops.push((num, start..len));
            i += 1;
        } else {
            push(&mut out, &mut len, c);
            i += 1;
        }
    }
    // The final `$0`; without `$0`, the end of the text.
    if !stops.iter().any(|(n, _)| *n == 0) {
        stops.push((0, len..len));
    }
    stops.sort_by_key(|(n, r)| (n.wrapping_sub(1), r.start));
    let mut groups: Vec<Vec<Range<usize>>> = Vec::new();
    let mut last = None;
    for (n, r) in stops {
        match groups.last_mut() {
            Some(g) if last == Some(n) => g.push(r),
            _ => groups.push(vec![r]),
        }
        last = Some(n);
    }
    (out, groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_last_nonempty_lines() {
        let input = b"a\r\n\nb\nc\xff\nd";
        assert_eq!(tail(&input[..], 3), "b\nc\u{fffd}\nd");
        assert_eq!(tail(&b""[..], 3), "");
    }

    #[test]
    fn asks_for_progress_reports() {
        let params = initialize_params(Path::new("/x"));
        assert_eq!(params["capabilities"]["window"]["workDoneProgress"], true, "without this, indexing is not reported");
    }

    #[test]
    fn reads_consecutive_messages() {
        let a = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        let b = json!({"jsonrpc": "2.0", "method": "x", "params": "é"});
        let mut bytes = encode(&a);
        bytes.extend(b"content-length: 2
Content-Type: x

{}");
        bytes.extend(encode(&b));
        let mut r = io::Cursor::new(bytes);
        assert_eq!(read_message(&mut r).unwrap(), Some(a));
        assert_eq!(read_message(&mut r).unwrap(), Some(json!({})), "other headers and lowercase");
        assert_eq!(read_message(&mut r).unwrap(), Some(b));
        assert_eq!(read_message(&mut r).unwrap(), None);
        assert!(read_message(&mut io::Cursor::new(&b"Content-Type: x

{}"[..])).is_err());
        assert!(read_message(&mut io::Cursor::new(&encode(&json!(1))[..5])).unwrap().is_none());
    }

    #[test]
    fn dropped_request_is_cancelled() {
        let (tx, rx) = mpsc::channel();
        let pending = Pending::default();
        let (otx, _orx) = oneshot::channel();
        pending.lock().unwrap().insert(3, otx);
        drop(Cancel { id: 3, outgoing: tx.clone(), pending: pending.clone() });
        assert_eq!(rx.try_recv().unwrap(), json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": 3}}));
        assert!(pending.lock().unwrap().is_empty());
        // Already answered (not in pending): no cancellation.
        drop(Cancel { id: 3, outgoing: tx, pending });
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn uris_roundtrip() {
        assert_eq!(path_to_uri(Path::new("/home/a b/x.rs")), "file:///home/a%20b/x.rs");
        assert_eq!(uri_to_path("file:///home/a%20b/x.rs"), Some(PathBuf::from("/home/a b/x.rs")));
        assert_eq!(path_to_uri(Path::new(r"C:\Users\x\main.rs")), "file:///C:/Users/x/main.rs");
        let sep = std::path::MAIN_SEPARATOR;
        let expected = PathBuf::from(format!("C:{sep}Users{sep}x{sep}main.rs"));
        assert_eq!(uri_to_path("file:///c%3A/Users/x/main.rs"), Some(expected.clone()));
        assert_eq!(uri_to_path("file:///C:/Users/x/main.rs"), Some(expected));
        assert_eq!(uri_to_path("https://x"), None);
    }

    #[test]
    fn did_save_only_when_requested() {
        // Dart server: without `save`.
        assert_eq!(save_sync(&json!({"change": 2, "openClose": true, "willSave": false})), None);
        assert_eq!(save_sync(&Value::Null), None);
        assert_eq!(save_sync(&json!(2)), Some(false), "old numeric form still gets didSave");
        assert_eq!(save_sync(&json!({"save": true})), Some(false));
        assert_eq!(save_sync(&json!({"save": false})), None);
        assert_eq!(save_sync(&json!({"save": {"includeText": true}})), Some(true));
        assert_eq!(save_sync(&json!({"save": {}})), Some(false));
    }

    #[test]
    fn language_ids() {
        assert_eq!(language_id(Path::new("a.RS")), "rust");
        assert_eq!(language_id(Path::new("a.tsx")), "typescriptreact");
        assert_eq!(language_id(Path::new("a.go")), "go");
        assert_eq!(language_id(Path::new("A.cs")), "csharp");
        assert_eq!(language_id(Path::new("x/Dockerfile")), "dockerfile");
        assert_eq!(language_id(Path::new("CMakeLists.txt")), "cmake");
        assert_eq!(language_id(Path::new("notes.txt")), "plaintext");
        assert_eq!(language_id(Path::new("a.php")), "php");
    }

    #[test]
    fn resolves_snippet_variables() {
        let value = |name: &str| match name {
            "TM_FILENAME" => Some("a.rs".to_string()),
            "EXPR" => Some("m[\"$k\"]".to_string()),
            _ => None,
        };
        let out = resolve_snippet_variables("// $TM_FILENAME ${TM_FILENAME} ${1:x} $2 ${NOPE:${3:y}} $UNKNOWN \\$TM_FILENAME", value);
        assert_eq!(out, "// a.rs a.rs ${1:x} $2 ${3:y} $UNKNOWN \\$TM_FILENAME");
        let (text, _) = expand_snippet(&resolve_snippet_variables("if ${EXPR} {$0}", value));
        assert_eq!(text, "if m[\"$k\"] {}", "value is escaped, so `$` is not read as a tabstop");
    }

    #[test]
    fn snippets_expand_to_text_and_tabstops() {
        assert_eq!(expand_snippet("foo(${1:x}, ${2:y})$0"), ("foo(x, y)".into(), vec![vec![4..5], vec![7..8], vec![9..9]]));
        assert_eq!(expand_snippet("bar($0)"), ("bar()".into(), vec![vec![4..4]]));
        assert_eq!(expand_snippet("plain"), ("plain".into(), vec![vec![5..5]]), "without $0: end of text");
        assert_eq!(expand_snippet(r"a\$1${1|one,two|}").1[0], [3..6]);
        assert_eq!(expand_snippet("${1:outer(${2:in})}").1, [vec![0..9], vec![6..8], vec![9..9]], "nested placeholder");
        assert_eq!(expand_snippet("x$2y$1").1, [vec![2..2], vec![1..1], vec![2..2]], "$1 comes first even though it is later");
        assert_eq!(expand_snippet("${1:a} = $1;").1, [vec![0..1, 4..4], vec![5..5]], "same numbers are grouped");
    }

    #[test]
    fn spawn_missing_server_fails() {
        let spawn = Client::spawn(Command::new("nonexistent-lsp-server"), Path::new("."), Value::Null, Value::Null, |_, _| {});
        assert!(spawn.is_err());
    }

    #[test]
    fn reader_answers_server_requests_and_routes_responses() {
        let (tx, rx) = mpsc::channel();
        let (ready, ready_rx) = mpsc::channel();
        let configuration = Arc::new(Mutex::new(json!({"python": {"analysis": {"mode": "strict"}}})));
        let reader =
            Reader { tx, pending: Pending::default(), capabilities: Arc::new(OnceLock::new()), configuration, folders: json!([{"uri": "file:///w"}]), ready, stderr: mpsc::channel().1 };
        let (otx, mut orx) = oneshot::channel();
        reader.pending.lock().unwrap().insert(5, otx);
        let seen = Mutex::new(Vec::new());
        let note = |m: &str, _: Value| seen.lock().unwrap().push(m.to_string());

        reader.handle(json!({"id": 0, "result": {"capabilities": {"hoverProvider": true}}}), &note);
        assert!(ready_rx.try_recv().is_ok(), "the initialize answer opens the writer gate");
        assert_eq!(reader.capabilities.get().unwrap()["hoverProvider"], true);

        let items = json!([{"section": "python.analysis"}, {"section": "rust-analyzer"}, {}]);
        reader.handle(json!({"id": 7, "method": "workspace/configuration", "params": {"items": items}}), &note);
        let all = json!({"python": {"analysis": {"mode": "strict"}}});
        assert_eq!(rx.try_recv().unwrap(), json!({"jsonrpc": "2.0", "id": 7, "result": [{"mode": "strict"}, null, all]}));

        reader.handle(json!({"id": 10, "method": "workspace/workspaceFolders"}), &note);
        assert_eq!(rx.try_recv().unwrap()["result"], json!([{"uri": "file:///w"}]), "same folders as `initialize`");

        reader.handle(json!({"id": 8, "method": "workspace/applyEdit", "params": {"edit": {}}}), &note);
        assert!(rx.try_recv().is_err(), "applyEdit is answered by the UI, not the reader");
        let forwarded = std::cell::RefCell::new(Value::Null);
        reader.handle(json!({"id": 9, "method": "workspace/applyEdit", "params": {"edit": {}}}), &|_: &str, p: Value| *forwarded.borrow_mut() = p);
        assert_eq!(forwarded.borrow()[REQUEST_ID], 9);

        reader.handle(json!({"id": 5, "result": [1]}), &note);
        assert_eq!(orx.try_recv().unwrap().unwrap().unwrap(), json!([1]));

        let (etx, mut erx) = oneshot::channel();
        reader.pending.lock().unwrap().insert(6, etx);
        reader.handle(json!({"id": 6, "error": {"code": -32801, "message": "content modified"}}), &note);
        let error = erx.try_recv().unwrap().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "content modified");
        assert!(ResponseError::is_retryable(&error));
        assert!(!ResponseError::is_retryable(&anyhow!("other")));

        reader.handle(json!({"method": "textDocument/publishDiagnostics", "params": {}}), &note);
        assert_eq!(*seen.lock().unwrap(), ["workspace/configuration", "workspace/workspaceFolders", "workspace/applyEdit", "textDocument/publishDiagnostics"]);
    }
}
