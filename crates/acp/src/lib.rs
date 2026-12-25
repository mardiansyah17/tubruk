//! Client for the Agent Client Protocol (<https://agentclientprotocol.com>, protocol version 1): JSON-RPC
//! with one message per line over the stdio of an agent CLI. Used for Gemini through Google's Antigravity
//! CLI (`agy acp`), but nothing in here is specific to it: the program and its arguments are options.
//! Sessions (`session/new`, `session/load`, `session/list`), turns (`session/prompt`, `session/cancel`),
//! permissions (`session/request_permission`), and questions (`elicitation/create`) are translated into
//! [`agent_protocol::Event`], so the same chat tab (`ui::agent_view`) shows it (see `tools.rs` for tool calls).
//!
//! Mode, model, and thinking level are session config options; agents without those are driven through
//! the older `modes`/`models` of `session/new`. The agent edits files and runs commands itself: the `fs` and
//! `terminal` client capabilities are not offered. Parsing is lenient: missing fields become empty values and
//! unknown updates are ignored.

pub mod agy;
mod mcp;
mod tools;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_protocol::{Decision, Event, McpTool, PermissionRequest, SessionInfo, ToolCall, base64, parse_iso8601, without_ide_blocks};
use anyhow::{Result, anyhow};
use futures::FutureExt;
use futures::channel::oneshot;
use futures::future::{BoxFuture, ready};
use serde_json::{Value, json};

const AUTH_REQUIRED: i64 = -32000;
const SIGN_IN: &str = "You are not signed in. Use \u{201c}Sign in\u{201d} or /login, then send your message again.";

/// How to run one session.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Project folder; also filters the session list.
    pub cwd: PathBuf,
    /// Chosen model, thinking level, and mode as values of the agent's options; skipped if it doesn't offer them.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    /// Session to continue; its content is sent again as events.
    pub resume: Option<String>,
    /// Connection without a session (the session list in the side bar).
    pub detached: bool,
    /// Editor tools, offered if the agent can use MCP servers over HTTP. They only read, so they need no permission.
    pub tools: Vec<McpTool>,
}

/// Error answer of the agent; the code tells a missing login from other failures.
#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RpcError {}

fn needs_sign_in(e: &anyhow::Error) -> bool {
    e.downcast_ref::<RpcError>().is_some_and(|e| e.code == AUTH_REQUIRED)
}

type Callback = Box<dyn FnOnce(Result<Value>) + Send>;

/// Agent requests awaiting a user answer, keyed by `request_id` in [`PermissionRequest`].
enum Request {
    /// JSON-RPC id and the offered options.
    Permission(Value, Vec<Value>),
    /// JSON-RPC id and the fields asked for.
    Form(Value, Vec<Field>),
    /// Plan shown by this tool call; the agent isn't waiting for an answer, approving it sends a message.
    Plan(String),
}

/// One field of an elicitation form, shown as one question.
struct Field {
    question: String,
    name: String,
    /// `string`, `number`, `integer`, `boolean`, or `array`.
    kind: String,
    /// Label shown → value sent.
    options: Vec<(String, Value)>,
    /// Field for an answer that is not among the options (`agy`: `q1` and `q1_other`).
    other: Option<String>,
}

#[derive(Default)]
struct State {
    /// `initialize` has been answered; before that other requests are held in `backlog`.
    ready: bool,
    backlog: Vec<Value>,
    /// `initialize` answer: capabilities, sign-in methods, agent name.
    agent: Value,
    /// `mcpServers` entry of the editor tools.
    tool_server: Option<Value>,
    session: Option<String>,
    /// Every session this process has had: `agy` keeps their files open until it ends.
    opened: HashSet<String>,
    /// Session set up and configured; before that prompts are held in `inputs`.
    open: bool,
    /// Why there is no session (not signed in, failed to open): answers every prompt until one is opened.
    blocked: Option<String>,
    /// Woken when `initialize` is answered.
    waiting: Vec<oneshot::Sender<()>>,
    /// `session/load` is replaying the old conversation.
    loading: bool,
    /// Number of the last open-session request; answers to older ones are dropped.
    opens: u64,
    /// Session to open once signed in.
    resume: Option<String>,
    /// `session/prompt` requests not answered yet: more than one when a message was steered into a turn.
    prompts: usize,
    /// First failure among those prompts.
    failure: Option<String>,
    inputs: Vec<Vec<Value>>,
    /// Chosen values by option category (`model`, `thought_level`, `mode`).
    wanted: HashMap<&'static str, String>,
    config: Vec<Value>,
    modes: Value,
    models: Value,
    commands: Vec<Value>,
    requests: HashMap<String, Request>,
    tools: tools::Tools,
    /// User message being replayed: (message id, text).
    user: Option<(Value, String)>,
    /// Message id of the last text/thinking shown, while nothing else came after it.
    text: Option<Value>,
    thinking: Option<Value>,
    plans: u64,
}

struct Shared {
    tx: mpsc::Sender<Option<Value>>,
    next_id: AtomicU64,
    calls: Mutex<HashMap<u64, Callback>>,
    state: Mutex<State>,
    cwd: PathBuf,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
}

/// One agent process with one conversation at a time. Pipe reads/writes run on their own threads. On drop,
/// stdin is closed, then the process is killed if it is still alive.
pub struct Session {
    shared: Arc<Shared>,
    child: Option<Child>,
    tools: Option<mcp::Server>,
}

impl Session {
    /// Run `program args` (looked up on PATH), then `initialize` and open the session. The second future finishes
    /// once the session is usable, with an object shaped like Claude Code's `initialize` answer: `account.email`
    /// (`null` = not signed in), `models`, `commands`. `on_event` is called from the reader thread and from callers.
    pub fn spawn<F: Fn(Event) + Send + Sync + 'static>(program: &str, args: &[&str], options: &Options, on_event: F) -> io::Result<(Self, BoxFuture<'static, Result<Value>>)> {
        let mut child = platform::background_command(program)
            .args(args)
            .current_dir(&options.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || write_loop(stdin, rx));
        let stderr = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            let s = String::from_utf8_lossy(&bytes);
            let tail = s.char_indices().rev().nth(4000).map_or(0, |(i, _)| i);
            s[tail..].trim().to_string()
        });
        let shared = Shared::new(tx, options, Box::new(on_event));
        let reader = shared.clone();
        std::thread::spawn(move || {
            for line in BufReader::with_capacity(64 * 1024, stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    reader.handle(m);
                }
            }
            // Callbacks dropped → requests still waiting finish with an error.
            let calls = std::mem::take(&mut *reader.calls.lock().unwrap());
            drop(calls);
            reader.state.lock().unwrap().waiting.clear();
            reader.emit(Event::Exited { stderr: stderr.join().unwrap_or_default() });
        });
        let tools = (!options.tools.is_empty() && !options.detached).then(|| {
            let shared = Arc::downgrade(&shared);
            mcp::Server::start(options.tools.clone(), move |e| {
                if let Some(shared) = shared.upgrade() {
                    shared.emit(e);
                }
            })
        });
        // Without a free port the agent still works, just without the editor tools.
        let tools = tools.and_then(io::Result::ok);
        shared.state.lock().unwrap().tool_server = tools.as_ref().map(mcp::Server::config);
        let init = shared.initialize(options.resume.clone(), options.detached);
        Ok((Self { shared, child: Some(child), tools }, init))
    }

    /// Switch to a new session (or continue `resume`) in the same process. The old session's turn is stopped and
    /// its updates are no longer forwarded.
    pub fn open_session(&self, resume: Option<String>) -> BoxFuture<'static, Result<()>> {
        let (old, close) = {
            let mut st = self.shared.state.lock().unwrap();
            let close = !st.agent["agentCapabilities"]["sessionCapabilities"]["close"].is_null();
            let running = st.prompts > 0;
            st.inputs.clear();
            (st.session.take().map(|id| (id, running)), close)
        };
        self.shared.cancel_requests(|_| true);
        if let Some((id, running)) = old {
            if running {
                self.shared.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": id}}));
            }
            if close {
                self.shared.call("session/close", json!({"sessionId": id}), Box::new(|_| {}));
            }
        }
        let (tx, rx) = oneshot::channel();
        self.shared.open_session(resume, tx);
        async move {
            match rx.await.map_err(|_| anyhow!("The agent stopped before the conversation started"))? {
                // Already told by `open_session`.
                Err(e) if needs_sign_in(&e) => Ok(()),
                result => result,
            }
        }
        .boxed()
    }

    /// Send a user message, followed by `context` blocks and `(MIME type, content)` images. While the agent works
    /// the message goes to the running turn.
    pub fn send_message(&self, text: &str, context: &[String], images: &[(&str, &[u8])]) {
        let can_see = self.shared.state.lock().unwrap().agent["agentCapabilities"]["promptCapabilities"]["image"] != false;
        if !images.is_empty() && !can_see {
            self.shared.emit(notice("This agent cannot read images; they were not sent.", true));
        }
        // The message is the answer to a plan that is still open.
        self.shared.cancel_requests(|r| matches!(r, Request::Plan(_)));
        self.shared.prompt(prompt_blocks(text, context, if can_see { images } else { &[] }));
    }

    /// Stop the running turn; the agent then answers its prompt as cancelled.
    pub fn interrupt(&self) -> BoxFuture<'static, Result<Value>> {
        let session = self.shared.state.lock().unwrap().session.clone();
        if let Some(id) = session {
            self.shared.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": id}}));
        }
        self.shared.cancel_requests(|_| true);
        ready(Ok(Value::Null)).boxed()
    }

    pub fn set_model(&self, model: &str) -> BoxFuture<'static, Result<String>> {
        let (request, model) = (self.shared.set_option("model", model), model.to_string());
        async move { request.await.map(|_| model) }.boxed()
    }

    pub fn effort(&self) -> BoxFuture<'static, Result<Option<String>>> {
        ready(Ok(self.shared.state.lock().unwrap().current("thought_level"))).boxed()
    }

    pub fn set_effort(&self, level: &str) -> BoxFuture<'static, Result<Value>> {
        self.shared.set_option("thought_level", level)
    }

    pub fn set_mode(&self, mode: &str) -> BoxFuture<'static, Result<Value>> {
        self.shared.set_option("mode", mode)
    }

    /// Answer [`Event::ToolCall`]: result text, or an error message.
    pub fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        if let Some(tools) = &self.tools {
            tools.answer(call, result);
        }
    }

    /// Answer [`Event::Permission`].
    pub fn respond(&self, request_id: &str, decision: &Decision) {
        let Some(request) = self.shared.state.lock().unwrap().requests.remove(request_id) else { return };
        match request {
            Request::Permission(id, options) => {
                match choose_option(&options, decision) {
                    Some(option) => self.shared.reply(&id, json!({"outcome": {"outcome": "selected", "optionId": option}})),
                    None => {
                        self.shared.reply(&id, json!({"outcome": {"outcome": "cancelled"}}));
                        if matches!(decision, Decision::Allow { .. }) {
                            self.shared.emit(notice("The agent does not offer this answer, so the request was cancelled.", true));
                        }
                    }
                }
                // An approved plan continues in the mode picked along with it.
                if let Some(mode) = chosen_mode(decision)
                    && !options.iter().any(|o| o["optionId"] == mode)
                {
                    drop(self.shared.set_option("mode", mode));
                }
            }
            Request::Plan(tool) => {
                self.shared.emit(closed(tool));
                if matches!(decision, Decision::Allow { .. }) {
                    if let Some(mode) = chosen_mode(decision) {
                        drop(self.shared.set_option("mode", mode));
                    }
                    self.shared.prompt(prompt_blocks("The plan is approved. Implement it now.", &[], &[]));
                }
            }
            Request::Form(id, fields) => {
                self.shared.emit(closed(format!("ask-{request_id}")));
                let content = match decision {
                    Decision::Allow { input, .. } => form_content(&fields, &input["answers"]),
                    Decision::Deny { .. } => return self.shared.reply(&id, json!({"action": "decline"})),
                };
                match content {
                    Some(content) => self.shared.reply(&id, json!({"action": "accept", "content": content})),
                    None => {
                        self.shared.reply(&id, json!({"action": "cancel"}));
                        self.shared.emit(notice("That answer does not fit the question, so it was not sent.", true));
                    }
                }
            }
        }
    }

    /// Whether this process has had session `id` open, even if it moved on to another one.
    pub fn has_opened(&self, id: &str) -> bool {
        self.shared.state.lock().unwrap().opened.contains(id)
    }

    /// Saved sessions of this project or of all (`everywhere`), newest first. For `agy` with the archived ones, see
    /// [`agy::archived`].
    pub fn list_sessions(&self, everywhere: bool) -> BoxFuture<'static, Result<Vec<SessionInfo>>> {
        let shared = self.shared.clone();
        // The first request is made now: before `initialize` is answered it waits in the backlog.
        let mut params = if everywhere { json!({}) } else { json!({"cwd": shared.cwd}) };
        let mut page = shared.request("session/list", params.clone());
        async move {
            let mut sessions = Vec::new();
            // Bounded: an agent that keeps returning a cursor must not loop forever.
            for _ in 0..100 {
                let v = page.await?;
                sessions.extend(v["sessions"].as_array().into_iter().flatten().filter_map(session_info));
                let Some(cursor) = v["nextCursor"].as_str() else { break };
                params["cursor"] = cursor.into();
                page = shared.request("session/list", params.clone());
            }
            // Times are whole seconds and `agy` doesn't keep an order among equal ones.
            sessions.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.id.cmp(&b.id)));
            Ok(sessions)
        }
        .boxed()
    }

    /// Who is signed in, or the agent's name if it doesn't tell; `None` = signed out.
    pub fn account(&self) -> BoxFuture<'static, Result<Option<String>>> {
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.shared.state.lock().unwrap();
            match st.ready {
                true => _ = tx.send(()),
                false => st.waiting.push(tx),
            }
        }
        let shared = self.shared.clone();
        async move {
            rx.await.map_err(|_| anyhow!("The agent stopped before responding"))?;
            Ok(shared.account().await)
        }
        .boxed()
    }

    pub fn logout(&self) -> BoxFuture<'static, Result<Value>> {
        if self.shared.state.lock().unwrap().agent["agentCapabilities"]["auth"]["logout"].is_null() {
            return ready(Err(anyhow!("this agent cannot sign out from here"))).boxed();
        }
        self.shared.request("logout", json!({}))
    }

    /// Sign in through the agent (it opens the browser itself), then open the session that was waiting for it.
    pub fn login(&self) -> BoxFuture<'static, Result<()>> {
        let method = login_method(&self.shared.state.lock().unwrap().agent["authMethods"]);
        let Some(method) = method else {
            return ready(Err(anyhow!("this agent has no sign-in that works inside the editor"))).boxed();
        };
        let request = self.shared.request("authenticate", json!({"methodId": method}));
        let shared = self.shared.clone();
        async move {
            request.await?;
            let (waiting, resume) = {
                let st = shared.state.lock().unwrap();
                (st.session.is_none(), st.resume.clone())
            };
            if waiting {
                let (tx, rx) = oneshot::channel();
                shared.open_session(resume, tx);
                rx.await.map_err(|_| anyhow!("The agent stopped before the conversation started"))??;
            }
            let account = shared.account().await;
            let mut update = shared.state.lock().unwrap().init_value(account);
            update["type"] = "account".into();
            update["email"] = update["account"]["email"].clone();
            shared.emit(Event::Other(update));
            Ok(())
        }
        .boxed()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.shared.tx.send(None);
        if let Some(child) = self.child.take() {
            platform::reap(child, Duration::from_secs(3));
        }
    }
}

fn write_loop(mut stdin: ChildStdin, rx: mpsc::Receiver<Option<Value>>) {
    // Stops at `None`: the reader also holds a sender to answer agent requests.
    while let Ok(Some(m)) = rx.recv() {
        if writeln!(stdin, "{m}").and_then(|_| stdin.flush()).is_err() {
            break;
        }
    }
}

impl State {
    fn option(&self, category: &str) -> Option<&Value> {
        self.config.iter().find(|o| o["category"] == category).or_else(|| self.config.iter().find(|o| o["id"] == category))
    }

    /// Values of option `category`: (value, name, description).
    fn values(&self, category: &str) -> Vec<(String, String, String)> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let list = |v: &Value, key: &str| -> Vec<_> {
            // Options may be grouped.
            let flat = v.as_array().into_iter().flatten().flat_map(|o| o["options"].as_array().map_or_else(|| vec![o], |g| g.iter().collect()));
            flat.filter(|o| o[key].is_string()).map(|o| (text(&o[key]), text(&o["name"]), text(&o["description"]))).collect()
        };
        match (self.option(category), category) {
            (Some(option), _) => list(&option["options"], "value"),
            (None, "mode") => list(&self.modes["availableModes"], "id"),
            (None, "model") => list(&self.models["availableModels"], "modelId"),
            _ => Vec::new(),
        }
    }

    fn current(&self, category: &str) -> Option<String> {
        let value = match (self.option(category), category) {
            (Some(option), _) => &option["currentValue"],
            (None, "mode") => &self.modes["currentModeId"],
            (None, "model") => &self.models["currentModelId"],
            _ => return None,
        };
        value.as_str().map(str::to_string)
    }

    /// Request that sets option `category` to `value`.
    fn set_request(&self, category: &str, value: &str) -> Option<(&'static str, Value)> {
        let session = self.session.as_ref()?;
        match (self.option(category), category) {
            (Some(option), _) => Some(("session/set_config_option", json!({"sessionId": session, "configId": option["id"], "value": value}))),
            (None, "mode") if !self.modes.is_null() => Some(("session/set_mode", json!({"sessionId": session, "modeId": value}))),
            (None, "model") if !self.models.is_null() => Some(("session/set_model", json!({"sessionId": session, "modelId": value}))),
            _ => None,
        }
    }

    /// Take over the options in `v` (answer or update).
    fn read_options(&mut self, v: &Value) {
        if let Some(config) = v["configOptions"].as_array() {
            self.config = config.clone();
        }
        for (key, target) in [("modes", &mut self.modes), ("models", &mut self.models)] {
            if v[key].is_object() {
                *target = v[key].clone();
            }
        }
    }

    /// Shape of Claude Code's `initialize` answer. The thinking levels belong to the session, not to a model: they are
    /// attached to every model and sent again when the model changes them.
    fn init_value(&self, account: Option<String>) -> Value {
        let efforts: Vec<String> = self.values("thought_level").into_iter().map(|(v, ..)| v).collect();
        let models: Vec<Value> = self
            .values("model")
            .into_iter()
            .map(|(value, name, description)| json!({"value": value, "displayName": if name.is_empty() { &value } else { &name }, "description": description, "supportedEffortLevels": efforts}))
            .collect();
        let commands: Vec<Value> = self.commands.iter().map(|c| json!({"name": c["name"], "description": c["description"], "argumentHint": c["input"]["hint"]})).collect();
        json!({"account": account.map(|a| json!({"email": a})), "models": models, "commands": commands, "effort": self.current("thought_level")})
    }

    fn init_event(&self) -> Event {
        Event::Init { session_id: self.session.clone().unwrap_or_default(), model: self.current("model").unwrap_or_default(), permission_mode: self.current("mode").unwrap_or_default() }
    }
}

impl Shared {
    fn new(tx: mpsc::Sender<Option<Value>>, options: &Options, on_event: Box<dyn Fn(Event) + Send + Sync>) -> Arc<Self> {
        let wanted = [("model", &options.model), ("thought_level", &options.effort), ("mode", &options.mode)];
        let wanted = wanted.into_iter().filter_map(|(k, v)| Some((k, v.clone()?))).collect();
        let state = State { wanted, ..Default::default() };
        Arc::new(Self { tx, next_id: AtomicU64::new(1), calls: Mutex::default(), state: Mutex::new(state), cwd: options.cwd.clone(), on_event })
    }

    fn emit(&self, event: Event) {
        (self.on_event)(event);
    }

    fn send(&self, message: Value) {
        let _ = self.tx.send(Some(message));
    }

    /// Send request `method`; `callback` is called from the reader thread with its answer.
    fn call(&self, method: &str, params: Value, callback: Callback) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.calls.lock().unwrap().insert(id, callback);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut st = self.state.lock().unwrap();
        if !st.ready && method != "initialize" {
            st.backlog.push(message);
        } else {
            drop(st);
            self.send(message);
        }
    }

    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value>> {
        let (tx, rx) = oneshot::channel();
        self.call(method, params, Box::new(move |result| drop(tx.send(result))));
        async move { rx.await.map_err(|_| anyhow!("The agent stopped before responding"))? }.boxed()
    }

    fn reply(&self, id: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn initialize(self: &Arc<Self>, resume: Option<String>, detached: bool) -> BoxFuture<'static, Result<Value>> {
        let (tx, rx) = oneshot::channel();
        let this = self.clone();
        let params = json!({
            "protocolVersion": 1,
            "clientInfo": {"name": "tubruk", "title": "Tubruk", "version": env!("CARGO_PKG_VERSION")},
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false, "elicitation": {"form": {}}},
        });
        self.call(
            "initialize",
            params,
            Box::new(move |result| match result {
                Ok(v) => {
                    let (backlog, opened) = {
                        let mut st = this.state.lock().unwrap();
                        st.agent = v;
                        st.ready = true;
                        std::mem::take(&mut st.waiting).into_iter().for_each(|w| _ = w.send(()));
                        (std::mem::take(&mut st.backlog), st.opens > 0)
                    };
                    backlog.into_iter().for_each(|m| this.send(m));
                    // A session requested before the process was ready replaces the initial one.
                    match detached || opened {
                        true => drop(tx.send(Ok(()))),
                        false => this.open_session(resume, tx),
                    }
                }
                Err(e) => {
                    this.state.lock().unwrap().waiting.clear();
                    let _ = tx.send(Err(e));
                }
            }),
        );
        let shared = self.clone();
        async move {
            let opened = rx.await.map_err(|_| anyhow!("the process stopped before the conversation started"))?;
            let account = match opened {
                Ok(()) => shared.account().await,
                Err(e) if needs_sign_in(&e) => None,
                Err(e) => return Err(e),
            };
            Ok(shared.state.lock().unwrap().init_value(account))
        }
        .boxed()
    }

    /// Account shown in the UI; the agent's own name if it doesn't tell who is signed in. `None` = signed out.
    fn account(&self) -> BoxFuture<'static, Option<String>> {
        let (status, name) = {
            let st = self.state.lock().unwrap();
            let info = &st.agent["agentInfo"];
            let name = info["title"].as_str().or(info["name"].as_str()).unwrap_or("Signed in");
            (!st.agent["agentCapabilities"]["auth"]["status"].is_null(), format!("{name} {}", info["version"].as_str().unwrap_or_default()).trim().to_string())
        };
        if !status {
            return ready(Some(name)).boxed();
        }
        let response = self.request("auth/status", json!({}));
        async move {
            let v = response.await.unwrap_or_default();
            let accounts = v["accounts"].as_array().cloned().unwrap_or_default();
            let active = accounts.iter().find(|a| a["active"] == true).or(accounts.first()).cloned().unwrap_or_default();
            match v["state"].as_str() {
                Some("unauthenticated") => None,
                _ => Some(["email", "name", "label"].iter().find_map(|k| active[k].as_str()).map_or(name, str::to_string)),
            }
        }
        .boxed()
    }

    /// `session/new`, or `session/load` which replays the conversation; then the chosen options, then waiting input.
    fn open_session(self: &Arc<Self>, resume: Option<String>, done: oneshot::Sender<Result<()>>) {
        let seq = {
            let mut st = self.state.lock().unwrap();
            st.opens += 1;
            st.resume = resume.clone();
            // Updates of the loaded session arrive before the answer.
            st.session = resume.clone();
            st.opened.extend(resume.clone());
            st.loading = resume.is_some();
            (st.open, st.blocked, st.prompts, st.failure, st.plans) = (false, None, 0, None, 0);
            (st.user, st.text, st.thinking) = (None, None, None);
            st.tools = Default::default();
            st.opens
        };
        let servers: Vec<Value> = {
            let st = self.state.lock().unwrap();
            let http = st.agent["agentCapabilities"]["mcpCapabilities"]["http"] == true;
            st.tool_server.iter().filter(|_| http).cloned().collect()
        };
        let mut params = json!({"cwd": self.cwd, "mcpServers": servers});
        let method = match &resume {
            Some(id) => {
                params["sessionId"] = json!(id);
                "session/load"
            }
            None => "session/new",
        };
        let this = self.clone();
        self.call(
            method,
            params,
            Box::new(move |result| {
                if this.state.lock().unwrap().opens != seq {
                    return drop(done.send(Ok(())));
                }
                this.flush_user();
                if resume.is_some() {
                    this.state.lock().unwrap().loading = false;
                    this.emit(Event::Other(json!({"type": "history_loaded"})));
                }
                let v = match result {
                    Ok(v) => v,
                    Err(e) => {
                        let reason = if needs_sign_in(&e) { SIGN_IN.to_string() } else { format!("This conversation could not be opened: {e}") };
                        let held = {
                            let mut st = this.state.lock().unwrap();
                            st.session = None;
                            st.blocked = Some(reason.clone());
                            !std::mem::take(&mut st.inputs).is_empty()
                        };
                        if held {
                            this.emit(turn_end(Some(reason), String::new()));
                        }
                        return drop(done.send(Err(e)));
                    }
                };
                let steps = {
                    let mut st = this.state.lock().unwrap();
                    if let Some(id) = v["sessionId"].as_str() {
                        st.session = Some(id.to_string());
                        st.opened.insert(id.to_string());
                    }
                    st.read_options(&v);
                    // The model first: it decides which thinking levels exist.
                    ["model", "thought_level", "mode"].into_iter().filter_map(|k| Some((k, st.wanted.get(k)?.clone()))).collect()
                };
                this.configure(steps, seq, done);
            }),
        );
    }

    /// Apply the chosen options one after another, then open the session for prompts.
    fn configure(self: &Arc<Self>, mut steps: VecDeque<(&'static str, String)>, seq: u64, done: oneshot::Sender<Result<()>>) {
        while let Some((category, value)) = steps.pop_front() {
            let request = {
                let st = self.state.lock().unwrap();
                let offered = st.values(category).iter().any(|(v, ..)| *v == value);
                st.set_request(category, &value).filter(|_| offered && st.current(category).as_ref() != Some(&value))
            };
            let Some((method, params)) = request else { continue };
            let this = self.clone();
            return self.call(
                method,
                params,
                Box::new(move |result| {
                    if this.state.lock().unwrap().opens != seq {
                        return drop(done.send(Ok(())));
                    }
                    match result {
                        Ok(v) => this.option_set(category, &value, &v),
                        Err(e) => this.emit(notice(&format!("Could not set {value}: {e}"), true)),
                    }
                    this.configure(steps, seq, done);
                }),
            );
        }
        let (init, inputs) = {
            let mut st = self.state.lock().unwrap();
            st.open = true;
            (st.init_event(), std::mem::take(&mut st.inputs))
        };
        self.emit(init);
        self.emit_options();
        let _ = done.send(Ok(()));
        inputs.into_iter().for_each(|blocks| self.prompt(blocks));
    }

    /// Option `category` was changed to `value`; `v` = the agent's answer.
    fn option_set(&self, category: &str, value: &str, v: &Value) {
        let mut st = self.state.lock().unwrap();
        st.read_options(v);
        // Without config options the answer is empty.
        match category {
            "mode" if st.modes.is_object() => st.modes["currentModeId"] = value.into(),
            "model" if st.models.is_object() => st.models["currentModelId"] = value.into(),
            _ => {}
        }
    }

    fn set_option(self: &Arc<Self>, category: &'static str, value: &str) -> BoxFuture<'static, Result<Value>> {
        let request = {
            let mut st = self.state.lock().unwrap();
            st.wanted.insert(category, value.to_string());
            if !st.open {
                // Applied when the session opens.
                return ready(Ok(Value::Null)).boxed();
            }
            st.set_request(category, value)
        };
        let Some((method, params)) = request else {
            return ready(Err(anyhow!("this agent does not offer that setting"))).boxed();
        };
        let (tx, rx) = oneshot::channel();
        let (this, value) = (self.clone(), value.to_string());
        self.call(
            method,
            params,
            Box::new(move |result| {
                if let Ok(v) = &result {
                    this.option_set(category, &value, v);
                    this.emit_options();
                }
                let _ = tx.send(result);
            }),
        );
        async move { rx.await.map_err(|_| anyhow!("The agent stopped before responding"))? }.boxed()
    }

    /// Models, thinking levels, and slash commands for the view.
    fn emit_options(&self) {
        let mut options = self.state.lock().unwrap().init_value(None);
        options["type"] = "agent_options".into();
        self.emit(Event::Other(options));
    }

    /// Send a prompt, or hold it until the session is open.
    fn prompt(self: &Arc<Self>, blocks: Vec<Value>) {
        let mut st = self.state.lock().unwrap();
        if let Some(reason) = st.blocked.clone() {
            drop(st);
            return self.emit(turn_end(Some(reason), String::new()));
        }
        let Some(session) = st.session.clone().filter(|_| st.open) else { return st.inputs.push(blocks) };
        st.prompts += 1;
        let seq = st.opens;
        (st.text, st.thinking) = (None, None);
        drop(st);
        self.emit(Event::Status(Some("running".into())));
        let this = self.clone();
        self.call("session/prompt", json!({"sessionId": session, "prompt": blocks}), Box::new(move |result| this.prompt_done(seq, result)));
    }

    /// One prompt was answered; the turn ends when none is left (a steered message has its own answer).
    fn prompt_done(&self, seq: u64, result: Result<Value>) {
        let failure = match &result {
            Ok(v) => match v["stopReason"].as_str() {
                Some("refusal") => Some("The agent declined to continue.".to_string()),
                Some("max_tokens") => Some("The response reached the token limit.".to_string()),
                Some("max_turn_requests") => Some("The turn reached its request limit. Send a message to continue.".to_string()),
                _ => None,
            },
            Err(e) if needs_sign_in(e) => Some(SIGN_IN.to_string()),
            Err(e) => Some(e.to_string()),
        };
        let mut st = self.state.lock().unwrap();
        if st.opens != seq {
            return;
        }
        st.prompts = st.prompts.saturating_sub(1);
        st.failure = st.failure.take().or(failure);
        if st.prompts > 0 {
            return;
        }
        let failure = st.failure.take();
        let interrupted = failure.is_some() || matches!(&result, Ok(v) if v["stopReason"] == "cancelled");
        let mut events = st.tools.finish_all(interrupted);
        (st.text, st.thinking) = (None, None);
        events.push(turn_end(failure, st.session.clone().unwrap_or_default()));
        // Shows a steered message that no tool result has shown yet.
        events.push(st.init_event());
        drop(st);
        self.cancel_requests(|r| !matches!(r, Request::Plan(_)));
        events.into_iter().for_each(|e| self.emit(e));
    }

    /// Give up on questions and permissions that are still open.
    fn cancel_requests(&self, which: impl Fn(&Request) -> bool) {
        let requests: Vec<_> = self.state.lock().unwrap().requests.extract_if(|_, r| which(r)).collect();
        for (request_id, request) in requests {
            match request {
                Request::Permission(id, _) => self.reply(&id, json!({"outcome": {"outcome": "cancelled"}})),
                Request::Form(id, _) => {
                    self.reply(&id, json!({"action": "cancel"}));
                    self.emit(closed(format!("ask-{request_id}")));
                }
                Request::Plan(tool) => self.emit(closed(tool)),
            }
            self.emit(Event::PermissionCancelled { request_id });
        }
    }

    fn handle(self: &Arc<Self>, m: Value) {
        let Some(method) = m["method"].as_str() else {
            // Answer to our request.
            let Some(callback) = m["id"].as_u64().and_then(|id| self.calls.lock().unwrap().remove(&id)) else { return };
            return callback(match m.get("error").filter(|e| !e.is_null()) {
                Some(e) => Err(RpcError { code: e["code"].as_i64().unwrap_or_default(), message: e["message"].as_str().unwrap_or("Request failed").to_string() }.into()),
                None => Ok(m["result"].clone()),
            });
        };
        let params = &m["params"];
        let ours = {
            let st = self.state.lock().unwrap();
            // An update that comes right before the `session/new` answer has no session to compare with yet.
            params["sessionId"].as_str().is_none_or(|id| st.session.as_deref().is_none_or(|mine| mine == id))
        };
        match (method, m.get("id")) {
            ("session/request_permission", Some(id)) if ours => self.permission(id.clone(), params),
            ("session/request_permission", Some(id)) => self.reply(id, json!({"outcome": {"outcome": "cancelled"}})),
            ("elicitation/create", Some(id)) => self.elicitation(id.clone(), params, ours),
            (_, Some(id)) => self.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Tubruk does not support {method}")}})),
            ("session/update", None) if ours => self.update(&params["update"]),
            _ => {}
        }
    }

    fn permission(&self, id: Value, p: &Value) {
        self.flush_user();
        let key = id.to_string();
        let options = p["options"].as_array().cloned().unwrap_or_default();
        let call = &p["toolCall"];
        if tools::mcp_call(call).is_some_and(|(server, _)| server == mcp::NAME) && self.state.lock().unwrap().tool_server.is_some() {
            let allow = Decision::Allow { input: Value::Null, remember: Vec::new() };
            if let Some(option) = choose_option(&options, &allow) {
                return self.reply(&id, json!({"outcome": {"outcome": "selected", "optionId": option}}));
            }
        }
        let always = options.iter().any(|o| o["kind"] == "allow_always");
        let (mut events, tool) = self.state.lock().unwrap().tools.ask(call, &self.cwd);
        let suggestions = if always { vec![json!("allow_always")] } else { Vec::new() };
        self.state.lock().unwrap().requests.insert(key.clone(), Request::Permission(id, options));
        let description = call["title"].as_str().unwrap_or_default().to_string();
        events.push(Event::Permission(PermissionRequest { request_id: key, tool_name: tool.name, tool_use_id: tool.id, input: tool.input, description, suggestions }));
        events.into_iter().for_each(|e| self.emit(e));
    }

    fn elicitation(&self, id: Value, p: &Value, ours: bool) {
        let fields = if ours && p["mode"] == "form" { form_fields(p) } else { None };
        // Only forms are offered in `initialize`; one that cannot be shown is declined.
        let Some(fields) = fields else { return self.reply(&id, json!({"action": "decline"})) };
        let key = id.to_string();
        let questions: Vec<Value> = fields
            .iter()
            .map(|f| {
                let options: Vec<Value> = f.options.iter().map(|(label, _)| json!({"label": label, "description": ""})).collect();
                json!({"question": f.question, "options": options, "multiSelect": f.kind == "array"})
            })
            .collect();
        let description = p["message"].as_str().unwrap_or_default().to_string();
        self.state.lock().unwrap().requests.insert(key.clone(), Request::Form(id, fields));
        self.emit(Event::Permission(PermissionRequest {
            tool_use_id: format!("ask-{key}"),
            request_id: key,
            tool_name: "AskUserQuestion".into(),
            input: json!({"questions": questions}),
            description,
            suggestions: Vec::new(),
        }));
    }

    /// Show the user message replayed so far.
    fn flush_user(&self) {
        let user = self.state.lock().unwrap().user.take();
        if let Some((_, text)) = user {
            let text = without_ide_blocks(&text);
            if !text.is_empty() {
                self.emit(Event::User { text, uuid: String::new() });
            }
        }
    }

    fn update(&self, u: &Value) {
        let kind = u["sessionUpdate"].as_str().unwrap_or_default();
        if kind == "user_message_chunk" {
            let mut st = self.state.lock().unwrap();
            // Outside a replay this echoes a message the view already shows.
            if !st.loading {
                return;
            }
            let (id, text) = (u["messageId"].clone(), u["content"]["text"].as_str().unwrap_or_default());
            (st.text, st.thinking) = (None, None);
            match &mut st.user {
                Some((at, all)) if *at == id => all.push_str(text),
                _ => {
                    drop(st);
                    self.flush_user();
                    self.state.lock().unwrap().user = Some((id, text.to_string()));
                }
            }
            return;
        }
        if matches!(kind, "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update" | "plan") {
            self.flush_user();
        }
        match kind {
            "agent_message_chunk" | "agent_thought_chunk" => {
                let Some(text) = u["content"]["text"].as_str() else { return };
                let thinking = kind == "agent_thought_chunk";
                let mut st = self.state.lock().unwrap();
                let last = if thinking { st.thinking.replace(u["messageId"].clone()) } else { st.text.replace(u["messageId"].clone()) };
                if thinking { st.text = None } else { st.thinking = None }
                drop(st);
                // Another message directly after the previous one starts a new paragraph.
                let text = if last.is_some_and(|id| id != u["messageId"]) { format!("\n\n{text}") } else { text.to_string() };
                self.emit(if thinking { Event::ThinkingDelta { parent: None, text } } else { Event::TextDelta { parent: None, text } });
            }
            "tool_call" | "tool_call_update" => {
                let mut st = self.state.lock().unwrap();
                let live = !st.loading;
                let events = st.tools.update(u, &self.cwd, live);
                if !events.is_empty() {
                    (st.text, st.thinking) = (None, None);
                }
                for e in &events {
                    if let Event::Permission(p) = e {
                        st.requests.insert(p.request_id.clone(), Request::Plan(p.tool_use_id.clone()));
                    }
                }
                drop(st);
                events.into_iter().for_each(|e| self.emit(e));
            }
            "plan" => {
                let mut st = self.state.lock().unwrap();
                st.plans += 1;
                (st.text, st.thinking) = (None, None);
                let id = format!("plan-{}-{}", st.opens, st.plans);
                drop(st);
                let todos: Vec<Value> = u["entries"].as_array().into_iter().flatten().map(|e| json!({"content": e["content"], "status": e["status"]})).collect();
                self.emit(Event::ToolUse { parent: None, id: id.clone(), name: "TodoWrite".into(), input: json!({"todos": todos}) });
                self.emit(Event::ToolResult { parent: None, tool_use_id: id, content: String::new(), is_error: false, original: None });
            }
            "available_commands_update" => {
                self.state.lock().unwrap().commands = u["availableCommands"].as_array().cloned().unwrap_or_default();
                self.emit_options();
            }
            "current_mode_update" | "config_option_update" => {
                let mut st = self.state.lock().unwrap();
                st.read_options(u);
                if let Some(mode) = u["currentModeId"].as_str() {
                    match st.config.iter_mut().find(|o| o["category"] == "mode") {
                        Some(option) => option["currentValue"] = mode.into(),
                        None => st.modes["currentModeId"] = mode.into(),
                    }
                }
                let (mode, open) = (st.current("mode"), st.open);
                drop(st);
                if open {
                    if let Some(mode) = mode {
                        self.emit(Event::PermissionMode(mode));
                    }
                    self.emit_options();
                }
            }
            "usage_update" => {
                let model = self.state.lock().unwrap().current("model").unwrap_or_default();
                if let Some(size) = u["size"].as_u64().filter(|s| *s > 0) {
                    self.emit(Event::ContextWindow { model: model.clone(), size });
                }
                if let Some(tokens) = u["used"].as_u64() {
                    self.emit(Event::Context { parent: None, model, tokens });
                }
            }
            "notice" => {
                let parts = [u["title"].as_str(), u["description"].as_str()];
                let text = parts.into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
                self.emit(notice(&text, u["severity"] == "error"));
            }
            "compaction_update" if u["status"] == "completed" => self.emit(Event::Compacted { pre: None, post: None }),
            _ => {}
        }
    }
}

/// Note for the chat: [`Event::Other`] `{"type": "notice", "text", "error"}`.
fn notice(text: &str, error: bool) -> Event {
    Event::Other(json!({"type": "notice", "text": text, "error": error}))
}

/// End of a card that has no result of its own (question, plan).
fn closed(tool_use_id: String) -> Event {
    Event::ToolResult { parent: None, tool_use_id, content: String::new(), is_error: false, original: None }
}

fn turn_end(failure: Option<String>, session_id: String) -> Event {
    Event::TurnEnd { is_error: failure.is_some(), text: failure.unwrap_or_default(), session_id, cost_usd: 0. }
}

/// The message comes first: agents recognize a slash command only at its start, and name sessions after it. A slash
/// command is sent without editor context.
fn prompt_blocks(text: &str, context: &[String], images: &[(&str, &[u8])]) -> Vec<Value> {
    let block = |t: &str| json!({"type": "text", "text": t});
    let context = if text.starts_with('/') { &[] } else { context };
    let text = Some(text).filter(|t| !t.is_empty()).map(block);
    text.into_iter()
        .chain(context.iter().map(|t| block(t)))
        .chain(images.iter().map(|(mime, data)| json!({"type": "image", "mimeType": mime, "data": base64(data)})))
        .collect()
}

/// Sign-in the agent handles by itself, Google's account sign-in first; methods with a `type` need a terminal or
/// environment variables.
fn login_method(methods: &Value) -> Option<String> {
    let usable: Vec<&str> = methods.as_array().into_iter().flatten().filter(|m| m["type"].as_str().is_none_or(|t| t == "agent")).filter_map(|m| m["id"].as_str()).collect();
    usable.iter().find(|id| **id == "oauth-personal").or(usable.first()).map(|id| id.to_string())
}

/// Mode picked together with a plan approval (`setMode` rule from the view).
fn chosen_mode(decision: &Decision) -> Option<&str> {
    match decision {
        Decision::Allow { remember, .. } => remember.iter().find(|r| r["type"] == "setMode")?["mode"].as_str(),
        Decision::Deny { .. } => None,
    }
}

/// The offered option that matches `decision`. A one-time approval is never widened to a permanent one.
fn choose_option(options: &[Value], decision: &Decision) -> Option<String> {
    let find = |kind: &str| options.iter().find(|o| o["kind"] == kind);
    let option = match decision {
        Decision::Allow { remember, .. } => match chosen_mode(decision) {
            Some(mode) => options.iter().find(|o| o["optionId"] == mode).or(find("allow_once")),
            None if remember.is_empty() => find("allow_once"),
            None => find("allow_always").or(find("allow_once")),
        },
        Decision::Deny { .. } => find("reject_once").or(find("reject_always")),
    };
    option?["optionId"].as_str().map(str::to_string)
}

/// Fields of an elicitation form; `None` if there are none or one has an unknown type.
fn form_fields(p: &Value) -> Option<Vec<Field>> {
    let schema = &p["requestedSchema"];
    let properties = schema["properties"].as_object().filter(|p| !p.is_empty())?;
    let message = p["message"].as_str().unwrap_or_default();
    let choices = |list: &Value| -> Vec<(String, Value)> {
        let label = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
        let titled = ["oneOf", "anyOf"].iter().find_map(|k| list[k].as_array());
        match titled {
            Some(items) => items.iter().map(|i| (i["title"].as_str().map_or_else(|| label(&i["const"]), str::to_string), i["const"].clone())).collect(),
            None => list["enum"].as_array().into_iter().flatten().map(|v| (label(v), v.clone())).collect(),
        }
    };
    let mut fields: Vec<Field> = Vec::new();
    let has_options = |name: &str| properties.get(name).is_some_and(|p| !choices(p).is_empty() || !choices(&p["items"]).is_empty());
    for (name, property) in properties {
        if name.strip_suffix("_other").is_some_and(has_options) {
            continue;
        }
        let other = Some(format!("{name}_other")).filter(|other| has_options(name) && properties.contains_key(other));
        let kind = property["type"].as_str()?;
        let options = match kind {
            "string" | "number" | "integer" => choices(property),
            "boolean" => vec![("Yes".into(), json!(true)), ("No".into(), json!(false))],
            "array" => choices(&property["items"]),
            _ => return None,
        };
        let own = [&property["description"], &property["title"]].into_iter().find_map(Value::as_str);
        // Answers are keyed by the question text, so it has to be unique.
        let alone = Some(message).filter(|m| properties.len() == 1 && !m.is_empty());
        let mut question = alone.or(own).unwrap_or(name).to_string();
        if fields.iter().any(|f| f.question == question) {
            question = format!("{question} ({name})");
        }
        fields.push(Field { question, name: name.clone(), kind: kind.into(), options, other });
    }
    Some(fields)
}

/// Form content from the answers of the view (question → label, several joined with ", "); `None` if an answer doesn't
/// fit its field.
fn form_content(fields: &[Field], answers: &Value) -> Option<Value> {
    let mut content = serde_json::Map::new();
    for f in fields {
        let answer = answers[&f.question].as_str()?.trim();
        let known = |label: &str| f.options.iter().find(|(l, _)| l == label).map(|(_, v)| v.clone());
        if let Some(other) = f.other.as_ref().filter(|_| f.kind != "array" && known(answer).is_none()) {
            content.insert(other.clone(), json!(answer));
            continue;
        }
        let value = match f.kind.as_str() {
            "array" => {
                // Labels may contain ", " themselves: take whole labels off the front, longest first.
                let mut options: Vec<_> = f.options.iter().collect();
                options.sort_by_key(|(l, _)| std::cmp::Reverse(l.len()));
                let (mut rest, mut values) = (answer, Vec::new());
                while !rest.is_empty() {
                    let next = options.iter().find_map(|(l, v)| {
                        let tail = rest.strip_prefix(l.as_str())?;
                        Some((if tail.is_empty() { tail } else { tail.strip_prefix(", ")? }, v.clone()))
                    });
                    let Some((tail, value)) = next else {
                        // The view puts the user's own answer last.
                        content.insert(f.other.clone()?, json!(rest));
                        break;
                    };
                    values.push(value);
                    rest = tail;
                }
                Value::Array(values)
            }
            "string" => known(answer).or_else(|| f.options.is_empty().then(|| json!(answer)))?,
            "integer" => known(answer).or_else(|| answer.parse::<i64>().ok().map(Value::from))?,
            "number" => known(answer).or_else(|| answer.parse::<f64>().ok().map(Value::from))?,
            _ => known(answer)?,
        };
        content.insert(f.name.clone(), value);
    }
    Some(content.into())
}

fn session_info(s: &Value) -> Option<SessionInfo> {
    let title = without_ide_blocks(s["title"].as_str().unwrap_or_default()).lines().next().unwrap_or_default().to_string();
    let seconds = s["updatedAt"].as_str().and_then(parse_iso8601).unwrap_or(0);
    let modified = UNIX_EPOCH + Duration::from_secs(seconds.max(0) as u64);
    let info = SessionInfo::new(s["sessionId"].as_str()?, if title.is_empty() { "Untitled".into() } else { title }, modified.min(SystemTime::now()));
    Some(SessionInfo { cwd: s["cwd"].as_str().map(PathBuf::from), ..info })
}

/// Project-relative path if inside it (drive letter case and separators may differ). `agy` sends the path of a finished
/// edit in the shape of a file URI, `/C:/dir/file`.
fn relative(path: &str, cwd: &Path) -> String {
    let path = path.strip_prefix('/').filter(|p| p.as_bytes().get(1) == Some(&b':') && p.as_bytes()[0].is_ascii_alphabetic()).unwrap_or(path);
    let normalize = |p: &str| p.replace('\\', "/").to_lowercase();
    let root = normalize(&cwd.to_string_lossy());
    // Lowercasing can change the byte length of non-ASCII characters: the slice is checked.
    let rest = normalize(path).strip_prefix(root.trim_end_matches('/')).and_then(|rest| rest.strip_prefix('/')).map(str::len);
    rest.and_then(|len| path.get(path.len().checked_sub(len)?..)).unwrap_or(path).to_string()
}

#[cfg(test)]
mod tests;
