//! Claude Code client: runs the `claude` CLI (must be installed by the user) in
//! `stream-json` mode, exactly like the VS Code extension. Agent, tools, login, sessions, and MCP are all
//! handled by the CLI; this crate only takes care of the process and its protocol:
//!
//! - stdout: one JSON object per line (`system`, `stream_event`, `assistant`, `user`,
//!   `result`, `rate_limit_event`, plus `control_request`/`control_response`).
//! - stdin: user messages and control requests (`initialize`, `interrupt`, `set_model`, `get_usage`,
//!   `apply_flag_settings`/`get_settings` for effort, `rewind_files`, ...), also tool permission answers
//!   (`can_use_tool`, because of `--permission-prompt-tool=stdio`) and MCP messages for the editor's
//!   tool server ([`MCP_SERVER`], via `mcp_message`).
//!
//! User messages are echoed back by the CLI (`--replay-user-messages`) with their `uuid`: rewind points.
//!
//! This protocol is internal (used by the Agent SDK, not a public specification), so parsing is
//! lenient: missing fields become empty values, new message types become [`Event::Other`].
//! The `live_cli_roundtrip` test (`cargo test -p claude -- --ignored`) checks the real CLI;
//! run it every time the CLI version goes up.

use std::collections::HashMap;
use std::future::Future;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use agent_protocol::{Decision, Event, Limit, McpTool, PermissionRequest, ToolCall, Usage, Window, base64, parse_iso8601};
use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use serde_json::{Value, json};

pub mod cli;
mod history;
mod tasks;
pub use history::{Conversation, archive_session, config_dir, delete_session, list_archived_sessions, list_sessions, load_session, load_subagent, parent_uuid, rename_session, sessions_dir, worktree_of};

/// Name of the editor's MCP server ("SDK MCP server": runs in the editor process, its messages go via
/// the `mcp_message` control request). Its tools appear to Claude as `mcp__tubruk__<name>`.
pub const MCP_SERVER: &str = "tubruk";

/// How to run one session.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Project folder; determines CLAUDE.md, project permissions, and where session history is stored.
    pub cwd: PathBuf,
    /// Alias (`opus`, `sonnet`, `haiku`) or full model id; `None` = user default.
    pub model: Option<String>,
    /// `low`, `medium`, `high`, `xhigh`, `max`.
    pub effort: Option<String>,
    /// `default`, `acceptEdits`, `auto`, `plan`, `bypassPermissions`, ...
    pub permission_mode: Option<String>,
    /// The session may be switched to `bypassPermissions`.
    pub allow_bypass: bool,
    /// Id of the session being resumed.
    pub resume: Option<String>,
    /// With `resume`: continue only up to the transcript entry with this `uuid` (conversation
    /// rewind), as a new session (`--fork-session`) so the original session stays intact in history.
    pub resume_at: Option<String>,
    /// Tools provided by the editor via [`MCP_SERVER`]; empty = no editor MCP server.
    pub tools: Vec<McpTool>,
}

/// CLI arguments for `options`.
pub fn args(options: &Options) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-prompt-tool=stdio",
    ]
    .map(String::from)
    .into();
    let resume_at = options.resume.as_ref().and(options.resume_at.as_ref());
    for (flag, value) in [
        ("--model", options.model.as_ref()),
        ("--effort", options.effort.as_ref()),
        ("--permission-mode", options.permission_mode.as_ref()),
        ("--resume", options.resume.as_ref()),
        ("--resume-session-at", resume_at),
    ] {
        if let Some(value) = value {
            args.extend([flag.to_string(), value.clone()]);
        }
    }
    if resume_at.is_some() {
        args.push("--fork-session".into());
    }
    if options.allow_bypass {
        args.push("--allow-dangerously-skip-permissions".into());
    }
    args
}

/// Permission answer for the CLI, in the SDK's `PermissionResult` shape.
fn decision_json(decision: &Decision) -> Value {
    match decision {
        Decision::Allow { input, remember } => {
            let mut v = json!({"behavior": "allow", "updatedInput": input});
            if !remember.is_empty() {
                v["updatedPermissions"] = remember.clone().into();
            }
            v
        }
        Decision::Deny { message } => json!({"behavior": "deny", "message": message}),
    }
}

/// From the `get_usage` request answer (percent 0..100, ISO 8601 time). The CLI marks this API
/// as experimental, so only the two main windows are read.
pub fn usage_from_get_usage(response: &Value) -> Usage {
    let window = |w: &Value| {
        Some(Window {
            percent: w["utilization_precise"].as_f64().or(w["utilization"].as_f64())?,
            resets_at: parse_iso8601(w["resets_at"].as_str()?)?,
        })
    };
    let limits = &response["rate_limits"];
    Usage { five_hour: window(&limits["five_hour"]), seven_day: window(&limits["seven_day"]) }
}

/// From `rate_limit_info` of a `rate_limit_event` (ratio 0..1, Unix seconds).
fn usage_from_rate_limit(info: &Value) -> Usage {
    let window = |w: &Value| {
        Some(Window { percent: w["utilization"].as_f64()? * 100.0, resets_at: w["resetsAt"].as_i64()? })
    };
    let windows = &info["unifiedWindows"];
    Usage { five_hour: window(&windows["five_hour"]), seven_day: window(&windows["seven_day"]) }
}

/// All limits in the `get_usage` answer; a CLI without the `limits` list only gives
/// the two main windows.
fn limits_from_get_usage(response: &Value) -> Vec<Limit> {
    if let Some(limits) = response["rate_limits"]["limits"].as_array() {
        return limits
            .iter()
            .filter_map(|l| {
                Some(Limit {
                    kind: l["kind"].as_str()?.to_string(),
                    model: l["scope"]["model"]["display_name"].as_str().map(str::to_string),
                    percent: l["percent_precise"].as_f64().or(l["percent"].as_f64())?,
                    resets_at: l["resets_at"].as_str().and_then(parse_iso8601),
                })
            })
            .collect();
    }
    let u = usage_from_get_usage(response);
    [("session", u.five_hour), ("weekly_all", u.seven_day)]
        .into_iter()
        .filter_map(|(kind, w)| {
            let w = w?;
            Some(Limit { kind: kind.into(), model: None, percent: w.percent, resets_at: Some(w.resets_at) })
        })
        .collect()
}

/// Text of a `side_question` response. `synthetic`: a notice of the CLI (an API error, a limit) in place of an answer.
fn side_answer(response: &Value) -> Result<String> {
    match response["response"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
        Some(notice) if response["synthetic"] == true => Err(anyhow!("{notice}")),
        Some(answer) => Ok(answer.to_string()),
        None => Err(anyhow!("Claude gave no answer")),
    }
}

/// User message for the CLI's stdin: context text blocks first, then images (`(MIME type, data)`),
/// then the user's text.
fn user_message(text: &str, context: &[String], images: &[(&str, &[u8])]) -> Value {
    let block = |t: &str| json!({"type": "text", "text": t});
    let content = match context.is_empty() && images.is_empty() {
        true => json!(text),
        false => context
            .iter()
            .map(|t| block(t))
            .chain(images.iter().map(|(media_type, data)| {
                json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": base64(data)}})
            }))
            .chain((!text.is_empty()).then(|| block(text)))
            .collect(),
    };
    json!({
        "type": "user",
        "message": {"role": "user", "content": content},
        "parent_tool_use_id": null,
        "session_id": "",
        "uuid": uuid::Uuid::new_v4().to_string(),
    })
}

/// A user message as written to the CLI: enough to take it back out of the CLI's queue and send it again.
/// The CLI reports its uuid when it starts on it (`command_lifecycle`) and in its echo ([`Event::User`]).
pub struct Sent(Value);

impl Sent {
    pub fn new(text: &str, context: &[String], images: &[(&str, &[u8])]) -> Self {
        Self(user_message(text, context, images))
    }

    pub fn uuid(&self) -> &str {
        self.0["uuid"].as_str().unwrap_or_default()
    }

    /// The same message, but not queued: the CLI moves a running command or subagent to the background, or
    /// interrupts the reply being written. `origin` is what makes it try the background first. A new
    /// uuid, because the CLI ignores a uuid it has seen.
    fn right_away(mut self) -> Self {
        self.0["uuid"] = uuid::Uuid::new_v4().to_string().into();
        self.0["priority"] = "now".into();
        self.0["origin"] = json!({"kind": "human"});
        self
    }
}

/// Turn one stdout message (other than control messages) into events. Messages only useful to
/// the CLI itself (hooks, stream block start/end, `assistant` text copies, ...) produce
/// nothing.
/// Model of `assistant` messages made by the CLI itself, not by Claude.
const SYNTHETIC: &str = "<synthetic>";

pub fn parse(m: &Value) -> Vec<Event> {
    let parent = m["parent_tool_use_id"].as_str().map(str::to_string);
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let blocks = |v: &Value| v.as_array().cloned().unwrap_or_default();
    match m["type"].as_str().unwrap_or_default() {
        "system" => match m["subtype"].as_str() {
            Some("init") => vec![Event::Init {
                session_id: text(&m["session_id"]),
                model: text(&m["model"]),
                permission_mode: text(&m["permissionMode"]),
            }],
            Some("status") => {
                let mode = m["permissionMode"].as_str().map(|mode| Event::PermissionMode(mode.into()));
                [Event::Status(m["status"].as_str().map(str::to_string))].into_iter().chain(mode).collect()
            }
            // Stream uses `compact_metadata.post_tokens`, transcript `compactMetadata.postTokens`.
            Some("compact_boundary") => {
                let meta = m.get("compact_metadata").or(m.get("compactMetadata")).unwrap_or(&Value::Null);
                let tokens = |snake: &str, camel: &str| meta[snake].as_u64().or(meta[camel].as_u64());
                vec![Event::Compacted { pre: tokens("pre_tokens", "preTokens"), post: tokens("post_tokens", "postTokens") }]
            }
            _ => tasks::system_event(m).into_iter().collect(),
        },
        "stream_event" => {
            let delta = &m["event"]["delta"];
            if m["event"]["type"] != "content_block_delta" {
                return vec![];
            }
            match delta["type"].as_str() {
                Some("text_delta") => vec![Event::TextDelta { parent, text: text(&delta["text"]) }],
                Some("thinking_delta") if delta["thinking"].as_str().is_some_and(|t| !t.is_empty()) => {
                    vec![Event::ThinkingDelta { parent, text: text(&delta["thinking"]) }]
                }
                _ => vec![],
            }
        }
        // Text and thinking already arrived via deltas; here are tool_use with complete input, and
        // text of `<synthetic>` messages (output of local commands like `/context`, `/usage`, or CLI
        // errors) that are never streamed.
        "assistant" => {
            let synthetic = m["message"]["model"] == SYNTHETIC;
            let usage = &m["message"]["usage"];
            let tokens: u64 = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]
                .iter()
                .filter_map(|k| usage[k].as_u64())
                .sum();
            let context = (!synthetic && tokens > 0).then(|| Event::Context { parent: parent.clone(), model: text(&m["message"]["model"]), tokens });
            blocks(&m["message"]["content"])
                .into_iter()
                .filter_map(|b| match b["type"].as_str() {
                    Some("tool_use") => Some(Event::ToolUse {
                        parent: parent.clone(),
                        id: text(&b["id"]),
                        name: text(&b["name"]),
                        input: b["input"].clone(),
                    }),
                    Some("text") if synthetic => Some(Event::TextDelta { parent: parent.clone(), text: text(&b["text"]) }),
                    _ => None,
                })
                .chain(context)
                .collect()
        }
        "user" if m["isReplay"] == true => history::user_text(m)
            .map(|t| Event::User { text: t, uuid: text(&m["uuid"]) })
            .into_iter()
            .collect(),
        "user" => {
            // Structured tool result (`toolUseResult` in the transcript), one per message: file contents
            // before Edit/Write for the diff view.
            let structured = m.get("tool_use_result").or(m.get("toolUseResult")).unwrap_or(&Value::Null);
            let original = match &structured["originalFile"] {
                Value::String(s) => Some(s.clone()),
                Value::Null if structured["type"] == "create" => Some(String::new()),
                _ => None,
            };
            // A task the tool started: its result text is a note for the model ("Async agent launched...").
            let launched = structured["status"] == "async_launched" || structured["backgroundTaskId"].is_string();
            blocks(&m["message"]["content"])
                .into_iter()
                .filter(|b| b["type"] == "tool_result")
                .flat_map(|b| {
                    let id = text(&b["tool_use_id"]);
                    let content = match &b["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
                        _ => String::new(),
                    };
                    let content = match launched {
                        true => text(&structured["stdout"]),
                        false => tasks::agent_report(&content).unwrap_or(content),
                    };
                    let task = tasks::from_result(m, structured, &id).map(|t| Event::Task(Box::new(t)));
                    let result = Event::ToolResult {
                        parent: parent.clone(),
                        tool_use_id: id,
                        content,
                        is_error: b["is_error"].as_bool().unwrap_or(false),
                        original: original.clone(),
                    };
                    [Some(result), task].into_iter().flatten()
                })
                .collect()
        }
        "rate_limit_event" => {
            let usage = usage_from_rate_limit(&m["rate_limit_info"]);
            if usage == Usage::default() { vec![] } else { vec![Event::RateLimit(usage)] }
        }
        "result" => {
            let windows = m["modelUsage"].as_object().into_iter().flatten().filter_map(|(model, u)| {
                Some(Event::ContextWindow { model: model.clone(), size: u["contextWindow"].as_u64()? })
            });
            windows
                .chain([Event::TurnEnd {
                    is_error: m["is_error"].as_bool().unwrap_or(false),
                    text: m["result"].as_str().or(m["subtype"].as_str()).unwrap_or_default().to_string(),
                    session_id: text(&m["session_id"]),
                    cost_usd: m["total_cost_usd"].as_f64().unwrap_or(0.0),
                }])
                .collect()
        }
        "keep_alive" => vec![],
        _ => vec![Event::Other(m.clone())],
    }
}

/// Body of the `initialize` request. `promptSuggestions`: after each turn the CLI sends
/// `{"type":"prompt_suggestion","suggestion":..}` (a guess at the next prompt), like in the extension.
fn init_params(editor_tools: bool) -> Value {
    let mut params = json!({"promptSuggestions": true});
    if editor_tools {
        params["sdkMcpServers"] = json!([MCP_SERVER]);
    }
    params
}

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>;

/// One `claude` process. Used from one thread (UI); pipe reads/writes run on their own threads.
/// When dropped, stdin is closed (the CLI stops on its own), then the process is killed if still alive.
pub struct Session {
    /// `None` = close stdin.
    outgoing: mpsc::Sender<Option<Value>>,
    pending: Pending,
    next_id: AtomicU64,
    child: Option<Child>,
}

impl Session {
    /// Run `program` (usually `"claude"`, looked up on PATH) and send `initialize`. The second
    /// future completes with the `initialize` answer: `account` (email, subscription), `models`,
    /// `commands` (slash commands), etc. `on_event` is called from the reader thread.
    pub fn spawn<F: Fn(Event) + Send + 'static>(
        program: &str,
        options: &Options,
        on_event: F,
    ) -> io::Result<(Self, impl Future<Output = Result<Value>> + use<F>)> {
        let mut command = platform::background_command(program);
        // `-p` mode disables TodoWrite and file checkpoints; the task list is shown by the view and
        // checkpoints are used by rewind, like in the extension.
        // The default `-p` entrypoint is `sdk-cli`: the CLI does not make an AI title (`ai-title`) for it
        // and the VS Code extension hides its sessions from history. Our own value is used as is.
        command
            .args(args(options))
            .current_dir(&options.cwd)
            .env("CLAUDE_CODE_ENTRYPOINT", "tubruk")
            .env("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")
            .env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "1");
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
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
        let pending = Pending::default();
        let reader = Reader { tx: tx.clone(), pending: pending.clone(), tools: options.tools.clone() };
        std::thread::spawn(move || {
            for line in BufReader::with_capacity(64 * 1024, stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    reader.handle(m, &on_event);
                }
            }
            // Sender dropped → requests still waiting complete with an error.
            reader.pending.lock().unwrap().clear();
            on_event(Event::Exited { stderr: stderr.join().unwrap_or_default() });
        });
        let session = Self { outgoing: tx, pending, next_id: AtomicU64::new(1), child: Some(child) };
        let init = session.request("initialize", init_params(!options.tools.is_empty()));
        // Prompt suggestions start out paused for the SDK; without this `prompt_suggestion` never arrives.
        // Its answer is not awaited (the request is already sent when the future is created).
        drop(session.request("set_prompt_suggestions_paused", json!({"paused": false})));
        Ok((session, init))
    }

    /// Send a user message, preceded by `context` blocks (e.g. the editor selection) and images
    /// `(MIME type, data)` if any. If Claude is busy, the message is queued by the CLI.
    pub fn send_message(&self, text: &str, context: &[String], images: &[(&str, &[u8])]) -> Sent {
        let sent = Sent::new(text, context, images);
        let _ = self.outgoing.send(Some(sent.0.clone()));
        sent
    }

    /// Take message `uuid` out of the CLI's queue; `false` if the CLI has already started on it.
    pub fn cancel_message(&self, uuid: &str) -> impl Future<Output = Result<bool>> + use<> {
        let response = self.request("cancel_async_message", json!({"message_uuid": uuid}));
        async move { Ok(response.await?["cancelled"] == true) }
    }

    /// Send a message taken back with [`Self::cancel_message`] again, this time without queueing.
    // ponytail: with other messages queued and a command started less than about 3 seconds ago, the CLI
    // (2.1.357) waits for that command instead of moving it to the background.
    pub fn send_now(&self, sent: Sent) -> Sent {
        let sent = sent.right_away();
        let _ = self.outgoing.send(Some(sent.0.clone()));
        sent
    }

    /// Side question (`/btw` in the terminal, which the CLI refuses as a message in this mode): answered from
    /// the conversation so far without tools, next to a running turn and without becoming part of the history.
    /// `before`: earlier side questions and their answers, which the CLI does not remember.
    pub fn side_question(&self, question: &str, before: &[(String, String)]) -> impl Future<Output = Result<String>> + use<> {
        let history: Vec<_> = before.iter().map(|(question, response)| json!({"question": question, "response": response})).collect();
        let response = self.request("side_question", json!({"question": question, "history": history}));
        async move { side_answer(&response.await?) }
    }

    /// Control request `subtype` with extra parameters `params` (object or `null`).
    /// The future completes with the `response` body, or an error from the CLI/a stopped process.
    pub fn request(&self, subtype: &str, mut params: Value) -> impl Future<Output = Result<Value>> + use<> {
        let id = format!("req-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        params["subtype"] = subtype.into();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let sent = self.outgoing.send(Some(json!({"type": "control_request", "request_id": id, "request": params})));
        async move {
            sent.map_err(|_| anyhow!("Claude Code has stopped"))?;
            rx.await.map_err(|_| anyhow!("Claude Code stopped before responding"))?
        }
    }

    /// Stop the running turn.
    pub fn interrupt(&self) -> impl Future<Output = Result<Value>> + use<> {
        self.request("interrupt", Value::Null)
    }

    /// Change the model for the next turn; completes with the model id the alias resolved to.
    pub fn set_model(&self, model: &str) -> impl Future<Output = Result<String>> + use<> {
        let response = self.request("set_model", json!({"model": model}));
        async move { Ok(response.await?["model"].as_str().unwrap_or_default().to_string()) }
    }

    /// Change effort (`low` .. `max`) starting from the next turn.
    pub fn set_effort(&self, level: &str) -> impl Future<Output = Result<Value>> + use<> {
        self.request("apply_flag_settings", json!({"settings": {"effortLevel": level}}))
    }

    /// The effort actually used (after defaults, env, and model limits); `None` if the model
    /// does not use effort.
    pub fn effort(&self) -> impl Future<Output = Result<Option<String>>> + use<> {
        let response = self.request("get_settings", Value::Null);
        async move { Ok(response.await?["applied"]["effort"].as_str().map(str::to_string)) }
    }

    /// Turn extended thinking on (CLI default budget) or off starting from the next turn.
    pub fn set_thinking(&self, on: bool) -> impl Future<Output = Result<Value>> + use<> {
        let tokens = if on { Value::Null } else { json!(0) };
        self.request("set_max_thinking_tokens", json!({"max_thinking_tokens": tokens}))
    }

    pub fn set_permission_mode(&self, mode: &str) -> impl Future<Output = Result<Value>> + use<> {
        self.request("set_permission_mode", json!({"mode": mode}))
    }

    /// Subscription quota usage ("Account & Usage" panel).
    pub fn usage(&self) -> impl Future<Output = Result<Usage>> + use<> {
        let response = self.request("get_usage", Value::Null);
        async move { Ok(usage_from_get_usage(&response.await?)) }
    }

    /// All usage limits, including per-model limits (Sessions view).
    pub fn limits(&self) -> impl Future<Output = Result<Vec<Limit>>> + use<> {
        let response = self.request("get_usage", Value::Null);
        async move { Ok(limits_from_get_usage(&response.await?)) }
    }

    /// Answer an [`Event::Permission`].
    pub fn respond(&self, request_id: &str, decision: &Decision) {
        let _ = self.outgoing.send(Some(success(request_id, decision_json(decision))));
    }

    /// Restore files changed by Claude to their state when user message `uuid` was sent. Completes
    /// with an error if its checkpoint does not exist.
    pub fn rewind_files(&self, uuid: &str) -> impl Future<Output = Result<Value>> + use<> {
        self.request("rewind_files", json!({"user_message_id": uuid}))
    }

    /// Answer an [`Event::ToolCall`]: result text, or an error message.
    pub fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        let (text, is_error) = match result {
            Ok(text) => (text, false),
            Err(text) => (text, true),
        };
        let result = json!({"content": [{"type": "text", "text": text}], "isError": is_error});
        let _ = self.outgoing.send(Some(mcp_reply(&call.request_id, &call.rpc_id, Ok(result))));
    }
}

/// Answer to the `mcp_message` control request: a JSON-RPC response (result or error).
fn mcp_reply(request_id: &str, rpc_id: &Value, result: Result<Value, String>) -> Value {
    let mut rpc = json!({"jsonrpc": "2.0", "id": rpc_id});
    match result {
        Ok(result) => rpc["result"] = result,
        Err(message) => rpc["error"] = json!({"code": -32601, "message": message}),
    }
    success(request_id, json!({"mcp_response": rpc}))
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.outgoing.send(None);
        if let Some(child) = self.child.take() {
            platform::reap(child, Duration::from_secs(3));
        }
    }
}

fn success(request_id: &str, response: Value) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": response}})
}

fn write_loop(mut stdin: ChildStdin, rx: mpsc::Receiver<Option<Value>>) {
    // Stop at `None` (not when all senders are gone): the reader also holds a sender to
    // answer CLI requests, and the reader only finishes after the CLI exits because stdin was closed.
    while let Ok(Some(m)) = rx.recv() {
        if writeln!(stdin, "{m}").and_then(|_| stdin.flush()).is_err() {
            break;
        }
    }
}

struct Reader {
    tx: mpsc::Sender<Option<Value>>,
    pending: Pending,
    tools: Vec<McpTool>,
}

impl Reader {
    /// One JSON-RPC message for [`MCP_SERVER`]. Everything is answered here except `tools/call`, which
    /// is forwarded to the view as an [`Event::ToolCall`].
    fn mcp(&self, request_id: String, message: &Value, on_event: &impl Fn(Event)) {
        let rpc_id = message["id"].clone();
        let result = match message["method"].as_str().unwrap_or_default() {
            // Notifications (no id) just need acknowledging, like the SDK.
            _ if rpc_id.is_null() => return drop(self.tx.send(Some(mcp_reply(&request_id, &json!(0), Ok(json!({})))))),
            "initialize" => Ok(json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": MCP_SERVER, "version": env!("CARGO_PKG_VERSION")},
            })),
            "tools/list" => Ok(json!({"tools": self.tools.iter().map(|t| json!({
                "name": t.name, "description": t.description, "inputSchema": t.input_schema,
            })).collect::<Vec<_>>()})),
            "tools/call" => {
                let params = &message["params"];
                let name = params["name"].as_str().unwrap_or_default().to_string();
                let arguments = params["arguments"].clone();
                return on_event(Event::ToolCall(ToolCall { request_id, rpc_id, name, arguments }));
            }
            method => Err(format!("Method not found: {method}")),
        };
        let _ = self.tx.send(Some(mcp_reply(&request_id, &rpc_id, result)));
    }

    fn handle(&self, m: Value, on_event: &impl Fn(Event)) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        match m["type"].as_str() {
            Some("control_response") => {
                let r = &m["response"];
                let Some(id) = r["request_id"].as_str() else { return };
                if let Some(tx) = self.pending.lock().unwrap().remove(id) {
                    let _ = tx.send(match r["subtype"].as_str() {
                        Some("success") => Ok(r["response"].clone()),
                        _ => Err(anyhow!("{}", r["error"].as_str().unwrap_or("Claude Code request failed"))),
                    });
                }
            }
            Some("control_request") => {
                let r = &m["request"];
                let id = text(&m["request_id"]);
                let tool_name = text(&r["tool_name"]);
                if r["subtype"] == "mcp_message" && r["server_name"] == MCP_SERVER {
                    self.mcp(id, &r["message"], on_event);
                } else if r["subtype"] == "can_use_tool" && tool_name.starts_with(&format!("mcp__{MCP_SERVER}__")) {
                    // Editor tools only read: no permission card needed.
                    let _ = self.tx.send(Some(success(&id, decision_json(&Decision::Allow { input: r["input"].clone(), remember: vec![] }))));
                } else if r["subtype"] == "can_use_tool" {
                    on_event(Event::Permission(PermissionRequest {
                        request_id: id,
                        tool_name,
                        tool_use_id: text(&r["tool_use_id"]),
                        input: r["input"].clone(),
                        description: text(&r["description"]),
                        suggestions: r["permission_suggestions"].as_array().cloned().unwrap_or_default(),
                    }));
                } else {
                    // ponytail: other requests (hook_callback, other servers' mcp_message, dialogs) are refused so the CLI
                    // doesn't wait; handle them one by one if the feature is needed.
                    let error = format!("unsupported control request: {}", r["subtype"]);
                    let _ = self.tx.send(Some(json!({
                        "type": "control_response",
                        "response": {"subtype": "error", "request_id": id, "error": error},
                    })));
                }
            }
            Some("control_cancel_request") => {
                on_event(Event::PermissionCancelled { request_id: text(&m["request_id"]) });
            }
            _ => parse(&m).into_iter().for_each(on_event),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_asks_for_prompt_suggestions() {
        assert_eq!(init_params(false), json!({"promptSuggestions": true}));
        assert_eq!(init_params(true)["sdkMcpServers"], json!([MCP_SERVER]));
        assert_eq!(init_params(true)["promptSuggestions"], true);
    }

    #[test]
    fn args_include_protocol_and_options() {
        let base = args(&Options::default());
        assert!(base.starts_with(&["-p".to_string()]));
        assert!(base.contains(&"--permission-prompt-tool=stdio".to_string()));
        assert!(base.contains(&"--replay-user-messages".to_string()), "user message uuid for rewind");
        assert!(!base.contains(&"--model".to_string()));
        let o = Options { model: Some("opus".into()), resume: Some("abc".into()), ..Default::default() };
        let full = args(&o);
        assert_eq!(full[full.len() - 4..], ["--model", "opus", "--resume", "abc"]);
        let at = Options { resume: Some("abc".into()), resume_at: Some("u1".into()), ..Default::default() };
        let rewound = args(&at);
        assert_eq!(rewound[rewound.len() - 5..], ["--resume", "abc", "--resume-session-at", "u1", "--fork-session"]);
        let fresh = Options { resume_at: Some("u1".into()), ..Default::default() };
        assert!(!args(&fresh).contains(&"--fork-session".to_string()), "without resume, resume_at is ignored");
    }

    #[test]
    fn decisions_serialize_like_the_sdk() {
        let allow = Decision::Allow { input: json!({"a": 1}), remember: vec![] };
        assert_eq!(decision_json(&allow), json!({"behavior": "allow", "updatedInput": {"a": 1}}));
        let rule = json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"});
        let always = Decision::Allow { input: json!({}), remember: vec![rule.clone()] };
        assert_eq!(decision_json(&always)["updatedPermissions"], json!([rule]));
        let deny = Decision::Deny { message: "no".into() };
        assert_eq!(decision_json(&deny), json!({"behavior": "deny", "message": "no"}));
    }

    #[test]
    fn context_blocks_precede_the_prompt() {
        assert_eq!(user_message("hi", &[], &[])["message"]["content"], json!("hi"));
        let m = user_message("hi", &["<ide_selection>x</ide_selection>".into()], &[]);
        assert_eq!(
            m["message"]["content"],
            json!([{"type": "text", "text": "<ide_selection>x</ide_selection>"}, {"type": "text", "text": "hi"}])
        );
        // Images between context and text; a message without text contains only images.
        let png: &[u8] = b"foo";
        let image = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "Zm9v"}});
        assert_eq!(user_message("", &[], &[("image/png", png)])["message"]["content"], json!([image]));
        assert_eq!(user_message("hi", &[], &[("image/png", png)])["message"]["content"], json!([image, {"type": "text", "text": "hi"}]));
    }

    #[test]
    fn a_message_sent_right_away_is_the_same_message_with_a_new_uuid() {
        let message = user_message("hi", &["<ctx/>".into()], &[]);
        let queued = Sent(message.clone());
        assert!(!queued.uuid().is_empty());
        assert!(message["priority"].is_null(), "queued by default");
        let now = Sent(message.clone()).right_away();
        assert_ne!(now.uuid(), queued.uuid(), "the CLI ignores a uuid it has seen");
        assert_eq!(now.0["message"], message["message"]);
        assert_eq!((&now.0["priority"], &now.0["origin"]["kind"]), (&json!("now"), &json!("human")));
    }

    #[test]
    fn usage_from_both_sources() {
        let get_usage = json!({"rate_limits": {
            "five_hour": {"utilization": 5, "utilization_precise": 4.7, "resets_at": "2026-12-05T12:10:00+00:00"},
            "seven_day": {"utilization": 49, "resets_at": "2026-12-09T13:59:59Z"},
            "tangelo": null
        }});
        let u = usage_from_get_usage(&get_usage);
        assert_eq!(u.five_hour, Some(Window { percent: 4.7, resets_at: 1_796_472_600 }));
        assert_eq!(u.seven_day.unwrap().percent, 49.0);
        assert_eq!(usage_from_get_usage(&json!({})), Usage::default(), "shape changed: empty, no panic");

        // Old CLI without `limits`: the two main windows.
        let kinds: Vec<_> = limits_from_get_usage(&get_usage).into_iter().map(|l| l.kind).collect();
        assert_eq!(kinds, ["session", "weekly_all"]);
        // Real shape from CLI 2.1.336, including per-model limits.
        let limits = limits_from_get_usage(&json!({"rate_limits": {"limits": [
            {"kind": "session", "percent": 1, "percent_precise": 0.1, "resets_at": "2026-12-05T12:10:00+00:00", "scope": null},
            {"kind": "weekly_scoped", "percent": 22, "resets_at": null, "scope": {"model": {"id": null, "display_name": "Fable"}}}
        ]}}));
        assert_eq!(limits[0], Limit { kind: "session".into(), model: None, percent: 0.1, resets_at: Some(1_796_472_600) });
        assert_eq!((limits[1].model.as_deref(), limits[1].percent, limits[1].resets_at), (Some("Fable"), 22.0, None));

        let event = json!({"unifiedWindows": {"five_hour": {"utilization": 0.06, "resetsAt": 1_796_472_600}}});
        let u = usage_from_rate_limit(&event);
        assert!((u.five_hour.unwrap().percent - 6.0).abs() < 1e-9);
        assert_eq!(u.seven_day, None);
    }

    #[test]
    fn local_command_output_is_text() {
        let message = |model: &str| json!({"type": "assistant", "message": {"model": model, "content": [{"type": "text", "text": "## Context Usage"}]}});
        assert_eq!(parse(&message("<synthetic>")), vec![Event::TextDelta { parent: None, text: "## Context Usage".into() }]);
        assert_eq!(parse(&message("claude-haiku-5-5")), vec![], "model text already arrived via deltas");
    }

    #[test]
    fn context_usage_from_assistant_and_result() {
        // Real shape from CLI 2.1.336 (trimmed).
        let usage = json!({"input_tokens": 2, "cache_creation_input_tokens": 20440, "cache_read_input_tokens": 15199, "output_tokens": 4});
        let assistant = |parent: Value| json!({"type": "assistant", "parent_tool_use_id": parent, "message": {"model": "claude-haiku-5-5", "content": [], "usage": usage}});
        assert_eq!(parse(&assistant(Value::Null)), vec![Event::Context { parent: None, model: "claude-haiku-5-5".into(), tokens: 35_645 }]);
        assert_eq!(parse(&assistant(json!("toolu_task"))), vec![Event::Context { parent: Some("toolu_task".into()), model: "claude-haiku-5-5".into(), tokens: 35_645 }], "subagent has its own context");
        let result = json!({"type": "result", "result": "hi", "modelUsage": {"claude-haiku-5-5": {"contextWindow": 1_000_000}}});
        assert_eq!(parse(&result)[0], Event::ContextWindow { model: "claude-haiku-5-5".into(), size: 1_000_000 });
        assert!(matches!(parse(&result)[1], Event::TurnEnd { .. }));
    }

    #[test]
    fn compact_boundary_is_an_event() {
        // Real shape from CLI 2.1.341 after `/compact` (trimmed).
        let m = json!({"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "manual", "pre_tokens": 36140, "post_tokens": 13401}});
        assert_eq!(parse(&m), vec![Event::Compacted { pre: Some(36140), post: Some(13401) }]);
        let m = json!({"type": "system", "subtype": "compact_boundary", "compactMetadata": {"preTokens": 9}});
        assert_eq!(parse(&m), vec![Event::Compacted { pre: Some(9), post: None }], "transcript shape");
    }

    #[test]
    fn status_carries_permission_mode() {
        // Sent by CLI 2.1.336 after a plan is approved with `setMode acceptEdits`.
        let m = json!({"type": "system", "subtype": "background_tasks_changed", "tasks": [{"task_id": "b1", "description": "Sleep", "start_time": 5}, {"task_id": "x", "ambient": true}]});
        let Event::TasksRunning(tasks) = &parse(&m)[0] else { panic!() };
        assert_eq!((tasks.len(), tasks[0].id.as_str(), tasks[0].description.as_deref(), tasks[0].started_at), (1, "b1", Some("Sleep"), Some(5)));
        let m = json!({"type": "system", "subtype": "status", "status": null, "permissionMode": "acceptEdits"});
        assert_eq!(parse(&m), vec![Event::Status(None), Event::PermissionMode("acceptEdits".into())]);
    }

    /// Real transcript from CLI 2.1.336 (trimmed): one turn that writes a file via the Write tool
    /// with permission, plus made-up messages for rarely seen cases.
    #[test]
    fn transcript_becomes_events_and_answers() {
        let (tx, rx) = mpsc::channel();
        let schema = json!({"type": "object", "properties": {"uri": {"type": "string"}}});
        let tool = McpTool { name: "getDiagnostics".into(), description: "Diagnostics".into(), input_schema: schema.clone() };
        let reader = Reader { tx, pending: Pending::default(), tools: vec![tool] };
        let (otx, mut orx) = oneshot::channel();
        reader.pending.lock().unwrap().insert("init".into(), otx);
        let events = Mutex::new(Vec::new());
        for line in include_str!("testdata/turn.jsonl").lines().filter(|l| !l.trim().is_empty()) {
            reader.handle(serde_json::from_str(line).unwrap(), &|e| events.lock().unwrap().push(e));
        }
        let events = events.into_inner().unwrap();
        let init = orx.try_recv().unwrap().unwrap().unwrap();
        assert_eq!(init["account"]["subscriptionType"], "Claude Pro");

        let session_id = "8f747d6d-0639-43c3-a496-2a7ace52d750".to_string();
        let write_input = json!({"file_path": "C:\\tmp\\proj\\hello.txt", "content": "hi"});
        let expected = vec![
            Event::Init { session_id: session_id.clone(), model: "claude-haiku-5-5".into(), permission_mode: "default".into() },
            Event::Status(Some("requesting".into())),
            Event::RateLimit(Usage {
                five_hour: Some(Window { percent: 6.0, resets_at: 1_796_472_600 }),
                seven_day: Some(Window { percent: 49.0, resets_at: 1_796_824_800 }),
            }),
            Event::ThinkingDelta { parent: None, text: "Write the file.".into() },
            Event::ToolUse { parent: None, id: "toolu_01".into(), name: "Write".into(), input: write_input.clone() },
            Event::Permission(PermissionRequest {
                request_id: "perm-1".into(),
                tool_name: "Write".into(),
                tool_use_id: "toolu_01".into(),
                input: write_input,
                description: "hello.txt".into(),
                suggestions: vec![json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"})],
            }),
            Event::ToolResult {
                parent: None,
                tool_use_id: "toolu_01".into(),
                content: "File created successfully at: C:\\tmp\\proj\\hello.txt".into(),
                is_error: false,
                original: Some(String::new()),
            },
            Event::Status(None),
            Event::TextDelta { parent: None, text: "do".into() },
            Event::TextDelta { parent: None, text: "ne".into() },
            Event::ToolResult { parent: Some("toolu_task".into()), tool_use_id: "toolu_02".into(), content: "a\nb".into(), is_error: true, original: None },
            Event::Other(json!({"type": "future_thing", "x": 1})),
            Event::PermissionCancelled { request_id: "perm-2".into() },
            Event::TurnEnd { is_error: false, text: "done".into(), session_id, cost_usd: 0.00897536 },
            // User message echo: context blocks dropped, uuid becomes a rewind point.
            Event::User { text: "Check diagnostics".into(), uuid: "ed9aeccf-3d1e-4d01-8468-4a8b14b5e304".into() },
            Event::ToolCall(ToolCall {
                request_id: "mcp-4".into(),
                rpc_id: json!(2),
                name: "getDiagnostics".into(),
                arguments: json!({"uri": "file:///C:/a.rs"}),
            }),
        ];
        assert_eq!(events.len(), expected.len(), "{events:#?}");
        for (got, want) in events.iter().zip(&expected) {
            assert_eq!(got, want);
        }

        // Unsupported control requests are answered with an error so the CLI doesn't hang.
        let reply = rx.try_recv().unwrap().unwrap();
        assert_eq!(reply["response"]["subtype"], "error");
        assert_eq!(reply["response"]["request_id"], "hook-1");
        // Editor MCP server: initialize, notification, tool list, then its tools' permission is automatic.
        let mut mcp = || rx.try_recv().unwrap().unwrap()["response"]["response"].clone();
        assert_eq!(mcp()["mcp_response"]["result"]["serverInfo"]["name"], MCP_SERVER);
        assert_eq!(mcp()["mcp_response"], json!({"jsonrpc": "2.0", "id": 0, "result": {}}));
        assert_eq!(
            mcp()["mcp_response"]["result"]["tools"],
            json!([{"name": "getDiagnostics", "description": "Diagnostics", "inputSchema": schema}])
        );
        assert_eq!(mcp(), json!({"behavior": "allow", "updatedInput": {}}));
        assert!(rx.try_recv().is_err(), "tools/call is answered by the view, not the reader");
    }

    #[test]
    fn tool_answers_are_mcp_results() {
        let call = ToolCall { request_id: "r".into(), rpc_id: json!(7), name: "x".into(), arguments: json!({}) };
        let ok = mcp_reply(&call.request_id, &call.rpc_id, Ok(json!({"content": []})));
        assert_eq!(ok["response"]["response"]["mcp_response"], json!({"jsonrpc": "2.0", "id": 7, "result": {"content": []}}));
        let err = mcp_reply("r", &json!(8), Err("Method not found: x".into()));
        assert_eq!(err["response"]["response"]["mcp_response"]["error"]["code"], -32601);
    }

    #[test]
    fn spawn_missing_program_fails() {
        let o = Options { cwd: std::env::temp_dir(), ..Default::default() };
        assert!(Session::spawn("nonexistent-claude", &o, |_| {}).is_err());
    }

    #[test]
    fn side_answers_tell_notices_from_answers() {
        assert_eq!(side_answer(&json!({"response": " yes\n", "synthetic": false})).unwrap(), "yes");
        assert_eq!(side_answer(&json!({"response": "Overloaded", "synthetic": true})).unwrap_err().to_string(), "Overloaded");
        assert_eq!(side_answer(&json!({"response": null})).unwrap_err().to_string(), "Claude gave no answer");
    }

    /// A queued message taken back and sent right away interrupts the reply; the other queued ones follow,
    /// each reported by uuid when the CLI starts on it (`ui` moves them out of the queue on that).
    #[test]
    #[ignore = "needs a logged-in `claude` CLI (uses quota); run when the CLI version goes up"]
    fn live_send_now_and_side_question() {
        use futures::FutureExt;
        let cwd = std::env::temp_dir().join("tubruk-claude-live-now");
        std::fs::create_dir_all(&cwd).unwrap();
        let o = Options { cwd, model: Some("haiku".into()), effort: Some("low".into()), ..Default::default() };
        let (tx, rx) = mpsc::channel();
        let (session, init) = Session::spawn("claude", &o, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        futures::executor::block_on(init).unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(60)).expect("no event within a minute");
        // Works before the first message too.
        assert!(futures::executor::block_on(session.side_question("What is 2 + 3? Digits only.", &[])).unwrap().contains('5'));
        let first = session.send_message("The secret word is PAPAYA. Write a 900 word story about a lighthouse. No tools.", &[], &[]);
        while !matches!(next(), Event::TextDelta { .. }) {}
        // Answered next to the running turn, from its conversation.
        // Two at the same time, one of them a follow-up.
        let before = [("The code is 4711. Say OK.".to_string(), "OK".to_string())];
        let answers = [session.side_question("What is the secret word? One word.", &[]).boxed(), session.side_question("What was the code? Digits only.", &before).boxed()];
        let answers = futures::executor::block_on(futures::future::join_all(answers));
        assert!(answers[0].as_ref().unwrap().contains("PAPAYA") && answers[1].as_ref().unwrap().contains("4711"), "{answers:?}");
        // A slash command is reported the same way.
        let command = session.send_message("/usage", &[], &[]);
        let word = session.send_message("Reply with the single word MANGO.", &[], &[]);
        let old = word.uuid().to_string();
        assert!(futures::executor::block_on(session.cancel_message(&old)).unwrap(), "still queued");
        assert!(!futures::executor::block_on(session.cancel_message(first.uuid())).unwrap(), "already started");
        let word = session.send_now(word);
        let (mut started, mut replies) = (Vec::new(), Vec::new());
        while started.len() < 2 || replies.len() < 3 {
            match next() {
                Event::Other(v) if v["type"] == "command_lifecycle" && v["state"] == "started" => started.push(v["command_uuid"].as_str().unwrap().to_string()),
                Event::TurnEnd { is_error, text, .. } => {
                    assert!(!is_error, "an interrupted reply is not an error: {text}");
                    replies.push(text);
                }
                Event::Exited { stderr } => panic!("CLI exited: {stderr}"),
                _ => {}
            }
        }
        assert_eq!(started, [word.uuid(), command.uuid()], "sent right away first; never the message taken back");
        assert!(replies[1].contains("MANGO"), "{replies:?}");
    }

    #[test]
    #[ignore = "needs a logged-in `claude` CLI (uses quota); run when the CLI version goes up"]
    fn live_cli_roundtrip() {
        let cwd = std::env::temp_dir().join("tubruk-claude-live");
        std::fs::create_dir_all(&cwd).unwrap();
        let o = Options { cwd, model: Some("haiku".into()), effort: Some("low".into()), ..Default::default() };
        let (tx, rx) = mpsc::channel();
        let (session, init) = Session::spawn("claude", &o, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        let init = futures::executor::block_on(init).unwrap();
        assert!(init["account"].is_object(), "{init}");
        let usage = futures::executor::block_on(session.usage()).unwrap();
        assert!(usage.five_hour.is_some() || usage.seven_day.is_some(), "{usage:?}");

        // The answer exists only in the context block: proves the CLI reads array-shaped content.
        let selection = "<ide_selection>The user selected the lines 1 to 1 from notes.txt:\npong\n\nThis may or may not be related to the current task.</ide_selection>";
        session.send_message("Reply with exactly the word I selected, nothing else.", &[selection.into()], &[]);
        let mut streamed = String::new();
        let mut uuid = None;
        loop {
            match rx.recv_timeout(Duration::from_secs(120)).expect("no turn end within 2 minutes") {
                Event::TextDelta { parent: None, text } => streamed.push_str(&text),
                Event::User { text, uuid: id } => {
                    assert_eq!(text, "Reply with exactly the word I selected, nothing else.", "context block not included");
                    uuid = Some(id);
                }
                Event::TurnEnd { is_error, text, .. } => {
                    assert!(!is_error, "{text}");
                    assert!(text.to_lowercase().contains("pong"), "{text}");
                    assert_eq!(streamed.trim(), text.trim());
                    break;
                }
                Event::Exited { stderr } => panic!("CLI exited: {stderr}"),
                _ => {}
            }
        }
        let uuid = uuid.expect("user message echoed with uuid");
        futures::executor::block_on(session.rewind_files(&uuid)).expect("file checkpointing active");
        drop(session);
        assert!(
            std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(10)).ok())
                .any(|e| matches!(e, Event::Exited { .. })),
            "stdin closed → CLI exits"
        );
    }
}
