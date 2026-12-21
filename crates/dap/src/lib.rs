//! Debug Adapter Protocol (DAP) client: requests as futures, events over a channel, reverse
//! requests from the adapter answered automatically. Framing (`Content-Length`) is the same as LSP, so
//! it is reused from the `lsp` crate.
//!
//! Usage flow from the UI:
//! ```ignore
//! let configs = dap::load_launch_json(&root)?;                 // .vscode/launch.json
//! let vars = dap::Variables { workspace_folder: root.clone(), file: Some(active_file) };
//! let config = configs[0].resolve(&vars)?;                      // ${file} etc. substituted
//! let adapter = dap::resolve_adapter(&config.type_, &settings.debug_adapters)?;
//! adapter.check().map_err(anyhow::Error::msg)?;                 // install instructions message
//! let (client, mut events) = adapter.start(Some(&root))?;
//! let verified = client.start(&config, &breakpoints, None).await?;
//! while let Some(event) = events.next().await { /* Event::Stopped → threads/stack_trace */ }
//! ```

mod adapter;
mod launch;

pub use adapter::{AdapterCommand, program_exists, resolve_adapter};
pub use launch::{LaunchConfig, Variables, launch_json_path, launch_template, load_launch_json, parse_launch_json};
pub use settings::DebugTransport as Transport;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::channel::oneshot;
use futures::future::{Either, select};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Events from the adapter, received over the channel returned when the client is created.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The adapter is ready to accept breakpoints (also handled by [`Client::start`]).
    Initialized,
    Stopped { reason: String, thread_id: Option<i64>, all_threads_stopped: bool, description: Option<String> },
    Continued { thread_id: Option<i64>, all_threads_continued: bool },
    /// `category`: `console`, `stdout`, `stderr`, ... Output of the adapter process itself is also
    /// sent through here (`stderr`, and `console` for TCP adapter stdout).
    Output { category: String, output: String },
    Thread { reason: String, thread_id: i64 },
    Breakpoint { reason: String, breakpoint: Breakpoint },
    Terminated,
    Exited { exit_code: i64 },
    /// Other events as is (`module`, `process`, `loadedSource`, ...).
    Other { event: String, body: Value },
    /// Connection to the adapter lost (process exited / socket closed). The last event.
    Closed,
}

impl Event {
    pub fn parse(event: &str, body: Value) -> Self {
        let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
        match event {
            "initialized" => Self::Initialized,
            "stopped" => Self::Stopped {
                reason: text("reason"),
                thread_id: body["threadId"].as_i64(),
                all_threads_stopped: body["allThreadsStopped"].as_bool().unwrap_or(false),
                description: body["description"].as_str().or(body["text"].as_str()).map(String::from),
            },
            // Spec: omitted = all threads continue.
            "continued" => Self::Continued {
                thread_id: body["threadId"].as_i64(),
                all_threads_continued: body["allThreadsContinued"].as_bool().unwrap_or(true),
            },
            "output" => Self::Output {
                category: body["category"].as_str().unwrap_or("console").to_string(),
                output: text("output"),
            },
            "thread" => Self::Thread { reason: text("reason"), thread_id: body["threadId"].as_i64().unwrap_or(0) },
            "breakpoint" => match serde_json::from_value(body["breakpoint"].clone()) {
                Ok(breakpoint) => Self::Breakpoint { reason: text("reason"), breakpoint },
                Err(_) => Self::Other { event: event.to_string(), body },
            },
            "terminated" => Self::Terminated,
            "exited" => Self::Exited { exit_code: body["exitCode"].as_i64().unwrap_or(0) },
            _ => Self::Other { event: event.to_string(), body },
        }
    }
}

/// Breakpoint sent to the adapter. Lines start at 1.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceBreakpoint {
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    /// Logpoint: a message is printed instead of stopping.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

/// Breakpoint as reported by the adapter (`setBreakpoints` response or `breakpoint` event).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Breakpoint {
    pub id: Option<i64>,
    pub verified: bool,
    /// Actual line (the adapter may move a breakpoint to a line where it can stop).
    pub line: Option<u32>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub name: Option<String>,
    pub path: Option<String>,
    /// > 0: the source contents must be requested via the `source` request (not on disk).
    pub source_reference: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct StackFrame {
    pub id: i64,
    pub name: String,
    pub source: Option<Source>,
    /// Line/column start at 1 (requested via `linesStartAt1`); 0 = unknown.
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Scope {
    pub name: String,
    pub variables_reference: i64,
    #[serde(default)]
    pub expensive: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(rename = "type")]
    pub type_: Option<String>,
    /// > 0: the variable has children, fetch them with [`Client::variables`].
    #[serde(default)]
    pub variables_reference: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateResult {
    pub result: String,
    #[serde(rename = "type")]
    pub type_: Option<String>,
    #[serde(default)]
    pub variables_reference: i64,
}

pub type Events = UnboundedReceiver<Event>;

type Reply = oneshot::Sender<Result<Value>>;
/// Requests awaiting a response per `seq`; `None` after the connection is lost, so new requests
/// fail immediately instead of waiting forever.
type Pending = Arc<Mutex<Option<HashMap<i64, Reply>>>>;

struct Outgoing {
    message: Value,
    reply: Option<Reply>,
}

/// Connection to one debug adapter. Reading and writing run on their own threads; methods
/// returning `impl Future + use<>` don't borrow `self`, so they're safe to move into a task.
/// On drop, the socket is closed and the adapter process is killed (after a short delay so
/// a just-sent `disconnect` can be processed).
pub struct Client {
    outgoing: mpsc::Sender<Outgoing>,
    capabilities: Mutex<Value>,
    initialized: Mutex<Option<oneshot::Receiver<()>>>,
    child: Option<Child>,
    socket: Option<TcpStream>,
}

impl Client {
    /// Client over any pair of streams (pipe, socket, buffer in tests).
    pub fn new(reader: impl Read + Send + 'static, writer: impl Write + Send + 'static) -> (Self, Events) {
        let (tx, events) = unbounded();
        (Self::with_stream(reader, writer, tx), events)
    }

    /// Run an adapter that speaks DAP over stdin/stdout. Build `command` with
    /// `platform::background_command` so no console window appears.
    pub fn spawn_stdio(mut command: Command) -> io::Result<(Self, Events)> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let (tx, events) = unbounded();
        forward_output(child.stderr.take(), "stderr", tx.clone());
        let (stdout, stdin) = (child.stdout.take().expect("stdout is piped"), child.stdin.take().expect("stdin is piped"));
        let mut client = Self::with_stream(stdout, stdin, tx);
        client.child = Some(child);
        Ok((client, events))
    }

    /// Run an adapter that opens a port (`command` already contains the port), then connect
    /// to `127.0.0.1:port`, retrying until `timeout` as long as the process is alive.
    pub fn spawn_tcp(mut command: Command, port: u16, timeout: Duration) -> Result<(Self, Events)> {
        let program = command.get_program().to_string_lossy().into_owned();
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("Failed to start debug adapter `{program}`"))?;
        let (tx, events) = unbounded();
        forward_output(child.stdout.take(), "console", tx.clone());
        forward_output(child.stderr.take(), "stderr", tx.clone());
        let stream = connect_retry(port, timeout, || match child.try_wait() {
            Ok(Some(status)) => Err(anyhow!("Debug adapter `{program}` exited ({status}) before opening port {port}")),
            _ => Ok(()),
        });
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                let _ = child.kill();
                return Err(e);
            }
        };
        let mut client = Self::from_tcp(stream, tx)?;
        client.child = Some(child);
        Ok((client, events))
    }

    /// Connect to an already running adapter (e.g. `dlv dap --listen` started by the user).
    pub fn connect(addr: impl ToSocketAddrs) -> io::Result<(Self, Events)> {
        let (tx, events) = unbounded();
        Ok((Self::from_tcp(TcpStream::connect(addr)?, tx)?, events))
    }

    fn from_tcp(stream: TcpStream, events: UnboundedSender<Event>) -> io::Result<Self> {
        let _ = stream.set_nodelay(true);
        let (reader, socket) = (stream.try_clone()?, stream.try_clone()?);
        let mut client = Self::with_stream(reader, stream, events);
        client.socket = Some(socket);
        Ok(client)
    }

    fn with_stream(reader: impl Read + Send + 'static, writer: impl Write + Send + 'static, events: UnboundedSender<Event>) -> Self {
        let (tx, rx) = mpsc::channel();
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let (init_tx, init_rx) = oneshot::channel();
        let writer_pending = pending.clone();
        thread::spawn(move || write_loop(writer, rx, writer_pending));
        let state = Reader { outgoing: tx.clone(), pending, events, initialized: Some(init_tx) };
        thread::spawn(move || state.run(reader));
        Self {
            outgoing: tx,
            capabilities: Mutex::new(Value::Null),
            initialized: Mutex::new(Some(init_rx)),
            child: None,
            socket: None,
        }
    }

    /// Send a request; the future completes with the response `body`, or an error with the adapter's message.
    pub fn request(&self, command: &str, arguments: Value) -> impl Future<Output = Result<Value>> + use<> {
        let (tx, rx) = oneshot::channel();
        let message = json!({"type": "request", "command": command, "arguments": arguments});
        let sent = self.outgoing.send(Outgoing { message, reply: Some(tx) }).is_ok();
        let command = command.to_string();
        async move {
            if !sent {
                bail!("Debug adapter has exited");
            }
            rx.await.map_err(|_| anyhow!("Debug adapter exited before responding to `{command}`"))?
        }
    }

    /// A request whose response is `body[field]` of type `T`.
    fn request_field<T: DeserializeOwned>(
        &self,
        command: &'static str,
        arguments: Value,
        field: &'static str,
    ) -> impl Future<Output = Result<T>> + use<T> {
        let response = self.request(command, arguments);
        async move {
            let value = response.await?.get_mut(field).map(Value::take).unwrap_or_default();
            serde_json::from_value(value).with_context(|| format!("Invalid `{command}` response from debug adapter"))
        }
    }

    /// `capabilities` from the `initialize` response (`Null` before that).
    pub fn capabilities(&self) -> Value {
        self.capabilities.lock().unwrap().clone()
    }

    /// The adapter declares `name` (e.g. `supportsTerminateRequest`) as `true`.
    pub fn supports(&self, name: &str) -> bool {
        self.capabilities.lock().unwrap()[name].as_bool() == Some(true)
    }

    /// `initialize` request; the adapter capabilities are stored and returned.
    pub async fn initialize(&self, adapter_id: &str) -> Result<Value> {
        let caps = self
            .request(
                "initialize",
                json!({
                    "clientID": "tubruk",
                    "clientName": "Tubruk",
                    "adapterID": adapter_id,
                    "locale": "en",
                    "linesStartAt1": true,
                    "columnsStartAt1": true,
                    "pathFormat": "path",
                    "supportsVariableType": true,
                    "supportsVariablePaging": false,
                    "supportsRunInTerminalRequest": false,
                    "supportsStartDebuggingRequest": false,
                    "supportsProgressReporting": false,
                    "supportsInvalidatedEvent": false,
                    "supportsMemoryReferences": false,
                }),
            )
            .await?;
        *self.capabilities.lock().unwrap() = caps.clone();
        Ok(caps)
    }

    /// Full session sequence: `initialize` → `launch`/`attach` (per `config.request`) → wait for
    /// the `initialized` event → `setBreakpoints` per file → `setExceptionBreakpoints` (if the
    /// adapter has filters) → `configurationDone` → `launch` response.
    ///
    /// `exception_filters`: `None` = the filters the adapter marks `default: true`.
    /// Breakpoints rejected by the adapter are returned as unverified along with
    /// their message, instead of failing the session. The `launch` response is awaited last because some
    /// adapters (debugpy) only answer it after `configurationDone`.
    pub async fn start(
        &self,
        config: &LaunchConfig,
        breakpoints: &BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
        exception_filters: Option<&[String]>,
    ) -> Result<BTreeMap<PathBuf, Vec<Breakpoint>>> {
        let caps = self.initialize(&config.type_).await?;
        let command = if config.request == "attach" { "attach" } else { "launch" };
        let mut launch = Box::pin(self.request(command, config.to_arguments()));
        let initialized = self.initialized.lock().unwrap().take();
        let initialized = Box::pin(async move {
            initialized.context("Debug session already started")?.await.map_err(|_| anyhow!("Debug adapter exited before it was ready"))
        });
        let mut launched = false;
        match select(initialized, &mut launch).await {
            Either::Left((ready, _)) => ready?,
            // `launch` answered first: failure → stop; success → still wait for `initialized`.
            Either::Right((result, initialized)) => {
                result.with_context(|| format!("{command} failed"))?;
                launched = true;
                initialized.await?;
            }
        }

        let mut verified = BTreeMap::new();
        for (path, list) in breakpoints {
            let result = match self.set_breakpoints(path, list).await {
                Ok(result) => result,
                Err(e) => list
                    .iter()
                    .map(|b| Breakpoint { id: None, verified: false, line: Some(b.line), message: Some(e.to_string()) })
                    .collect(),
            };
            verified.insert(path.clone(), result);
        }

        let filters = caps["exceptionBreakpointFilters"].as_array().filter(|f| !f.is_empty());
        if let Some(available) = filters {
            let chosen = match exception_filters {
                Some(f) => f.to_vec(),
                None => available
                    .iter()
                    .filter(|f| f["default"].as_bool() == Some(true))
                    .filter_map(|f| f["filter"].as_str().map(String::from))
                    .collect(),
            };
            self.set_exception_breakpoints(&chosen).await?;
        }
        if self.supports("supportsConfigurationDoneRequest") {
            self.request("configurationDone", json!({})).await?;
        }
        if !launched {
            launch.await.with_context(|| format!("{command} failed"))?;
        }
        Ok(verified)
    }

    /// Replace all breakpoints in file `path` (DAP always sends the full list per file).
    pub fn set_breakpoints(&self, path: &Path, breakpoints: &[SourceBreakpoint]) -> impl Future<Output = Result<Vec<Breakpoint>>> + use<> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let arguments = json!({"source": {"name": name, "path": path}, "breakpoints": breakpoints, "sourceModified": false});
        self.request_field("setBreakpoints", arguments, "breakpoints")
    }

    pub fn set_exception_breakpoints(&self, filters: &[String]) -> impl Future<Output = Result<Value>> + use<> {
        self.request("setExceptionBreakpoints", json!({"filters": filters}))
    }

    pub fn threads(&self) -> impl Future<Output = Result<Vec<Thread>>> + use<> {
        self.request_field("threads", Value::Null, "threads")
    }

    // ponytail: all frames requested at once (no `startFrame`/`levels`); add paging
    // if deep recursion makes the response too large.
    pub fn stack_trace(&self, thread_id: i64) -> impl Future<Output = Result<Vec<StackFrame>>> + use<> {
        self.request_field("stackTrace", json!({"threadId": thread_id}), "stackFrames")
    }

    pub fn scopes(&self, frame_id: i64) -> impl Future<Output = Result<Vec<Scope>>> + use<> {
        self.request_field("scopes", json!({"frameId": frame_id}), "scopes")
    }

    pub fn variables(&self, variables_reference: i64) -> impl Future<Output = Result<Vec<Variable>>> + use<> {
        self.request_field("variables", json!({"variablesReference": variables_reference}), "variables")
    }

    /// `continue` request (the name `continue` is a Rust keyword).
    pub fn continue_(&self, thread_id: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.request("continue", json!({"threadId": thread_id}))
    }

    pub fn next(&self, thread_id: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.request("next", json!({"threadId": thread_id}))
    }

    pub fn step_in(&self, thread_id: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.request("stepIn", json!({"threadId": thread_id}))
    }

    pub fn step_out(&self, thread_id: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.request("stepOut", json!({"threadId": thread_id}))
    }

    pub fn pause(&self, thread_id: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.request("pause", json!({"threadId": thread_id}))
    }

    /// `context`: `repl` (debug console), `watch`, or `hover`.
    pub fn evaluate(&self, expression: &str, frame_id: Option<i64>, context: &str) -> impl Future<Output = Result<EvaluateResult>> + use<> {
        let response = self.request("evaluate", json!({"expression": expression, "frameId": frame_id, "context": context}));
        async move { serde_json::from_value(response.await?).context("Invalid `evaluate` response from debug adapter") }
    }

    /// End the session; `terminate_debuggee` kills the debugged program (for `launch`).
    pub fn disconnect(&self, terminate_debuggee: bool) -> impl Future<Output = Result<Value>> + use<> {
        self.request("disconnect", json!({"terminateDebuggee": terminate_debuggee}))
    }

    /// Ask the program to stop gracefully; only if `supports("supportsTerminateRequest")`,
    /// otherwise use `disconnect(true)`.
    pub fn terminate(&self) -> impl Future<Output = Result<Value>> + use<> {
        self.request("terminate", json!({}))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown(Shutdown::Both);
        }
        if let Some(child) = self.child.take() {
            platform::reap(child, Duration::from_secs(2));
        }
    }
}

/// Try connecting to `127.0.0.1:port` until it succeeds, `alive` fails, or `timeout` passes.
fn connect_retry(port: u16, timeout: Duration, mut alive: impl FnMut() -> Result<()>) -> Result<TcpStream> {
    let deadline = Instant::now() + timeout;
    loop {
        alive()?;
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => return Ok(stream),
            Err(e) if Instant::now() >= deadline => bail!("Cannot connect to debug adapter on port {port}: {e}"),
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Forward lines from the adapter process's stdout/stderr as `Output` events.
fn forward_output(stream: Option<impl Read + Send + 'static>, category: &'static str, events: UnboundedSender<Event>) {
    let Some(stream) = stream else { return };
    thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let _ = events.unbounded_send(Event::Output { category: category.to_string(), output: line + "\n" });
        }
    });
}

/// Assign sequential `seq` numbers and write messages. Requests are registered in `pending` before
/// being written so their response can't possibly arrive first.
fn write_loop(mut writer: impl Write, rx: mpsc::Receiver<Outgoing>, pending: Pending) {
    let mut seq = 0i64;
    for Outgoing { mut message, reply } in rx {
        seq += 1;
        message["seq"] = seq.into();
        if let Some(reply) = reply {
            match pending.lock().unwrap().as_mut() {
                Some(map) => map.insert(seq, reply),
                None => continue, // connection already lost: reply dropped → request fails
            };
        }
        if writer.write_all(&lsp::encode(&message)).and_then(|_| writer.flush()).is_err() {
            pending.lock().unwrap().take();
            break;
        }
    }
}

struct Reader {
    outgoing: mpsc::Sender<Outgoing>,
    pending: Pending,
    events: UnboundedSender<Event>,
    initialized: Option<oneshot::Sender<()>>,
}

impl Reader {
    fn run(mut self, reader: impl Read) {
        let mut reader = BufReader::with_capacity(64 * 1024, reader);
        while let Ok(Some(m)) = lsp::read_message(&mut reader) {
            self.handle(m);
        }
        // Reply dropped → requests still waiting complete with an error.
        self.pending.lock().unwrap().take();
        let _ = self.events.unbounded_send(Event::Closed);
    }

    fn handle(&mut self, mut m: Value) {
        match m["type"].as_str() {
            Some("response") => {
                let Some(seq) = m["request_seq"].as_i64() else { return };
                let reply = self.pending.lock().unwrap().as_mut().and_then(|p| p.remove(&seq));
                if let Some(reply) = reply {
                    let _ = reply.send(response_result(m));
                }
            }
            Some("event") => {
                let body = m.get_mut("body").map(Value::take).unwrap_or_default();
                let event = Event::parse(m["event"].as_str().unwrap_or_default(), body);
                if event == Event::Initialized
                    && let Some(tx) = self.initialized.take()
                {
                    let _ = tx.send(());
                }
                let _ = self.events.unbounded_send(event);
            }
            // Reverse request: none supported yet, answer with an error so the adapter doesn't
            // wait and its message reaches the user.
            // ponytail: runInTerminal is rejected; run through the integrated terminal if
            // the debugged program needs stdin/TTY.
            Some("request") => {
                let command = m["command"].as_str().unwrap_or_default();
                let reason = match command {
                    "runInTerminal" => {
                        "Running the program in a terminal (runInTerminal) is not supported yet; \
                         use \"console\": \"internalConsole\" in launch.json"
                    }
                    "startDebugging" => "Child debug sessions (startDebugging) are not supported yet",
                    _ => "This request is not recognized by the editor",
                };
                let message = json!({
                    "type": "response",
                    "request_seq": m["seq"],
                    "success": false,
                    "command": command,
                    "message": reason,
                    "body": {"error": {"id": 1, "format": reason, "showUser": true}},
                });
                let _ = self.outgoing.send(Outgoing { message, reply: None });
            }
            _ => {}
        }
    }
}

/// The `body` of a successful response, or an error with the message from `body.error.format` (variables
/// `{name}` filled in) or `message`.
fn response_result(mut m: Value) -> Result<Value> {
    let body = m.get_mut("body").map(Value::take).unwrap_or_default();
    if m["success"].as_bool() == Some(true) {
        return Ok(body);
    }
    let error = &body["error"];
    let mut text = error["format"].as_str().or(m["message"].as_str()).unwrap_or("Request failed").to_string();
    for (name, value) in error["variables"].as_object().into_iter().flatten() {
        text = text.replace(&format!("{{{name}}}"), value.as_str().unwrap_or_default());
    }
    Err(anyhow!(text))
}

#[cfg(test)]
mod tests;
