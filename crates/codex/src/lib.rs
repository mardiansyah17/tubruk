//! Codex client: runs `codex app-server` (the `codex` CLI installed by the user), the
//! JSON-RPC protocol with one message per line over stdio also used by the Codex VS Code extension. Threads
//! (`thread/start`/`thread/resume`), turns (`turn/start`, `turn/steer`, `turn/interrupt`), permissions
//! (`item/*/requestApproval`), questions (`item/tool/requestUserInput`), and editor tools
//! (`dynamicTools` + `item/tool/call`) are translated into [`agent_protocol::Event`], so the same chat
//! tab (`ui::agent_view`) shows both Claude Code and Codex:
//!
//! - shell commands → tool `Shell`, file changes → `Edit`/`MultiEdit`/`Write`/`Delete` (diff
//!   hunks turned into old/new text pairs, file contents before the change read when the item starts,
//!   for the diff tab), several files at once → `Patch` with each file as its child;
//! - plan `turn/plan/updated` → `TodoWrite`, plan mode result → `ExitPlanMode` awaiting
//!   approval, `requestUserInput` → `AskUserQuestion`.
//!
//! The protocol is still marked experimental by Codex, so parsing is lenient: missing fields
//! become empty values, unknown notifications are ignored. Full schema:
//! `codex app-server generate-ts --experimental --out <dir>`. The `live_app_server` test
//! (`cargo test -p codex -- --ignored`) checks the real CLI; run it every time the CLI version goes up.

mod agents;

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_protocol::{Decision, Event, McpTool, PermissionRequest, SessionInfo, ToolCall, Usage, Window, base64, without_ide_blocks};
use anyhow::{Result, anyhow};
use futures::FutureExt;
use futures::channel::oneshot;
use futures::future::{BoxFuture, ready};
use serde_json::{Value, json};

/// Editor tool names on tool cards, same as Claude's editor MCP server.
const EDITOR_TOOL_PREFIX: &str = "mcp__tubruk__";
/// Message sent when a plan mode plan is approved (like the Codex CLI).
const IMPLEMENT_PLAN: &str = "Implement the plan.";

/// Work mode: value of the UI mode chip. Each mode = Codex permission policy + sandbox.
pub const MODE_READ_ONLY: &str = "read-only";
pub const MODE_AUTO: &str = "auto";
pub const MODE_FULL_ACCESS: &str = "full-access";
pub const MODE_PLAN: &str = "plan";

/// Entries per page of a list, the most Codex gives.
const PAGE: usize = 100;

/// Which threads [`Session::list_threads`] gives, and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadList {
    pub archived: bool,
    /// Also of these folders, the same one in other worktrees.
    pub folders: Vec<PathBuf>,
    /// Of every folder, not only of this project.
    pub everywhere: bool,
    /// By the time they were created, not used last.
    pub by_creation: bool,
}

fn approval_policy(mode: &str) -> &'static str {
    match mode {
        MODE_FULL_ACCESS => "never",
        _ => "on-request",
    }
}

fn sandbox_mode(mode: &str) -> &'static str {
    match mode {
        MODE_READ_ONLY | MODE_PLAN => "read-only",
        MODE_FULL_ACCESS => "danger-full-access",
        _ => "workspace-write",
    }
}

/// Built-in permission profile of a mode. A thread started with one gets the same permissions back when it is resumed, here
/// or in the CLI; with a plain `sandbox` it falls back to the defaults of its folder.
fn permission_profile(mode: &str) -> String {
    match sandbox_mode(mode) {
        "workspace-write" => ":workspace".into(),
        other => format!(":{other}"),
    }
}

/// `SandboxPolicy` for the override in `turn/start` of a Codex without permission profiles.
fn sandbox_policy(mode: &str) -> Value {
    match sandbox_mode(mode) {
        "read-only" => json!({"type": "readOnly", "networkAccess": false}),
        "danger-full-access" => json!({"type": "dangerFullAccess"}),
        _ => json!({"type": "workspaceWrite", "writableRoots": [], "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false}),
    }
}

/// The `MODE_*` closest to the settings of a thread in a `thread/resume` answer.
fn mode_of(thread: &Value) -> &'static str {
    match thread["sandbox"]["type"].as_str() {
        _ if thread["collaborationMode"]["mode"] == "plan" => MODE_PLAN,
        Some("readOnly") => MODE_READ_ONLY,
        Some("dangerFullAccess") => MODE_FULL_ACCESS,
        _ => MODE_AUTO,
    }
}

/// How to run one session.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Project folder; determines AGENTS.md, sandbox, and thread history.
    pub cwd: PathBuf,
    /// Model id (`gpt-6.1-sol`); `None` = default from the Codex config.
    pub model: Option<String>,
    /// Reasoning level (`low` .. `max`); `None` = model default.
    pub effort: Option<String>,
    /// One of `MODE_*`; empty = [`MODE_AUTO`], or with `resume` the one of that thread.
    pub mode: String,
    /// Service tier `priority` ("Fast") for the next turn.
    pub fast: bool,
    /// Id of the thread being resumed; its content is sent again as events before the first turn.
    pub resume: Option<String>,
    /// Editor tools (Codex dynamic tools); empty = no editor tools.
    pub tools: Vec<McpTool>,
    /// Connection without a thread (list, archive, and account for the sessions side bar): no
    /// `thread/start`, and the `spawn` future finishes after `initialize`.
    pub detached: bool,
}

type Callback = Box<dyn FnOnce(Result<Value>, &dyn Fn(Event)) + Send>;

/// Server requests awaiting a user answer, keyed by `request_id` in [`PermissionRequest`].
enum Request {
    /// Permission for a command or file change: answered with `{"decision": ...}`.
    Approval(Value),
    /// Extra permissions (network/folders) with the requested profile.
    Permissions(Value, Value),
    /// Questions: (question text, question id) to map the answers.
    Input(Value, Vec<(String, String)>),
    /// Editor tool call.
    Tool(Value),
    /// Plan mode plan; not a server request, approved by starting a new turn.
    Plan,
}

/// `fileChange` item already/about to be shown as a card.
#[derive(Default)]
struct FileItem {
    changes: Vec<Value>,
    /// Content of each file before the change (read when the item starts), for the diff tab.
    originals: Vec<Option<String>>,
    shown: bool,
}

/// Settings already applied to the thread; overrides are only sent when they differ.
#[derive(Default)]
struct Applied {
    mode: String,
    model: String,
    effort: Option<String>,
}

#[derive(Default)]
struct State {
    /// `initialize` has been answered; before that other requests are held in `backlog`.
    ready: bool,
    backlog: Vec<Value>,
    thread: Option<String>,
    /// Old threads in this process ([`Session::open_thread`]): their events are ignored.
    ignored: HashSet<String>,
    /// Turn currently running; `Some("")` = `turn/start` sent, its id hasn't arrived yet.
    turn: Option<String>,
    model: String,
    effort: Option<String>,
    mode: String,
    fast: bool,
    applied: Applied,
    /// This Codex knows permission profiles ([`permission_profile`]).
    profiles: bool,
    /// User input that can't be sent yet (thread not ready or a turn is starting).
    inputs: Vec<Value>,
    requests: HashMap<String, Request>,
    files: HashMap<String, FileItem>,
    /// Tool ids already sent as `ToolUse` (or created by the view from their permission request).
    shown: HashSet<String>,
    /// Text/reasoning items whose content arrives via deltas (full content in `item/completed` is skipped).
    streamed: HashSet<String>,
    /// Last item whose text/reasoning was shown: the next item is separated by a paragraph.
    text_item: Option<String>,
    thinking_item: Option<String>,
    plan_updates: u64,
    /// Last error from an `error` notification, for a turn that fails without a message.
    last_error: Option<String>,
    /// Codex skills by name → `SKILL.md` path, for the `skill` input when a message starts with `/name`.
    skills: HashMap<String, String>,
    /// `!...` commands waiting for their shell item (the item holds the shell-wrapped command).
    shell: Vec<String>,
    /// Warnings already shown; Codex repeats them on every new thread.
    warned: HashSet<String>,
    /// Number of the last open-thread request: answers to older requests are dropped (an old
    /// session opened before the initial thread is ready → `thread/start` and `thread/resume` race).
    opens: u64,
    /// The running turn is a compact/review: new messages are held until it finishes, not
    /// steered in (`turn/steer` into that task gets swallowed).
    task: bool,
    /// Subagents of this conversation per thread id.
    agents: HashMap<String, agents::SubAgent>,
    /// Running commands of the main conversation per item id.
    commands: HashMap<String, agents::Command>,
}

struct Shared {
    tx: mpsc::Sender<Option<Value>>,
    next_id: AtomicU64,
    calls: Mutex<HashMap<u64, Callback>>,
    state: Mutex<State>,
    cwd: PathBuf,
    tools: Vec<McpTool>,
}

/// One `codex app-server` process with one thread. Used from one thread (UI); pipe reads/writes
/// run on their own threads. On drop, stdin is closed then the process is killed if still alive.
pub struct Session {
    shared: Arc<Shared>,
    child: Option<Child>,
}

impl Session {
    /// Run `program app-server` (usually `"codex"`, looked up on PATH), then `initialize` and
    /// `thread/start` (or `thread/resume`). The second future finishes once the thread is ready, with
    /// an object shaped like Claude Code's `initialize` answer: `account.email`, `models`
    /// ([`agent_protocol::ModelInfo::list`]), `commands` (empty). `on_event` is called from the reader thread.
    pub fn spawn<F: Fn(Event) + Send + 'static>(program: &str, options: &Options, on_event: F) -> io::Result<(Self, BoxFuture<'static, Result<Value>>)> {
        let mut child = platform::background_command(program)
            .arg("app-server")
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
        let shared = Shared::new(tx, options);
        let reader = shared.clone();
        std::thread::spawn(move || {
            for line in BufReader::with_capacity(64 * 1024, stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    reader.handle(m, &on_event);
                }
            }
            // Callback dropped → requests still waiting finish with an error.
            reader.calls.lock().unwrap().clear();
            on_event(Event::Exited { stderr: stderr.join().unwrap_or_default() });
        });
        let (thread_tx, thread_rx) = oneshot::channel();
        let starter = shared.clone();
        let resume = options.resume.clone();
        let detached = options.detached;
        let client = json!({"name": "tubruk", "title": "Tubruk", "version": env!("CARGO_PKG_VERSION")});
        let params = json!({"clientInfo": client, "capabilities": {"experimentalApi": true, "requestAttestation": false}});
        shared.call(
            "initialize",
            params,
            Box::new(move |result, _| match result {
                Ok(_) => {
                    starter.send(json!({"method": "initialized"}));
                    let (backlog, opened) = {
                        let mut st = starter.state.lock().unwrap();
                        st.ready = true;
                        (std::mem::take(&mut st.backlog), st.opens > 0)
                    };
                    backlog.into_iter().for_each(|m| starter.send(m));
                    // Another session was already requested ([`Session::open_thread`]) before the process was ready:
                    // the initial thread isn't opened, so that request is the one used.
                    match detached || opened {
                        true => drop(thread_tx.send(Ok(()))),
                        false => starter.open_thread(resume, thread_tx),
                    }
                }
                Err(e) => drop(thread_tx.send(Err(e))),
            }),
        );
        let s = shared.clone();
        let init = async move {
            thread_rx.await.map_err(|_| anyhow!("Codex stopped before the conversation started"))??;
            let account = s.request("account/read", json!({}));
            let models = s.request("model/list", json!({}));
            let skills = s.request("skills/list", json!({"cwds": [s.cwd]}));
            let (account, models) = (account.await?, models.await?);
            let mut init = init_value(&account, &models);
            // Failing to read skills (old CLI) doesn't fail the start.
            let skills = skill_list(&skills.await.unwrap_or_default());
            init["commands"] = json!(skills.iter().map(|s| json!({"name": s.0, "description": s.1})).collect::<Vec<_>>());
            s.state.lock().unwrap().skills = skills.into_iter().map(|(name, _, path)| (name, path)).collect();
            Ok(init)
        };
        Ok((Self { shared, child: Some(child) }, init.boxed()))
    }

    /// Thread id (`None` until `thread/start` is answered).
    pub fn thread_id(&self) -> Option<String> {
        self.shared.state.lock().unwrap().thread.clone()
    }

    /// Switch to a new thread (or `resume` one) in the same process, like starting a new
    /// session without restarting `codex app-server` (a new process started right as the old
    /// one closes can fail to open the Codex state database). The old thread's turn is stopped and
    /// its events are no longer forwarded.
    ///
    /// `mode`, `model` and `effort` = the user's choice; empty = the resumed thread goes on with its own. A new thread needs
    /// a mode, the others are the defaults of Codex.
    pub fn open_thread(&self, resume: Option<String>, mode: &str, model: Option<String>, effort: Option<String>) -> BoxFuture<'static, Result<()>> {
        let (old, turn) = {
            let mut st = self.shared.state.lock().unwrap();
            (st.model, st.effort) = (model.unwrap_or_default(), effort);
            st.mode = mode.to_string();
            let old = (st.thread.take(), st.turn.take());
            if let Some(thread) = &old.0 {
                st.ignored.insert(thread.clone());
            }
            let agents: Vec<_> = st.agents.drain().map(|(thread, _)| thread).collect();
            st.ignored.extend(agents);
            st.commands.clear();
            (st.inputs, st.text_item, st.thinking_item, st.last_error) = (Vec::new(), None, None, None);
            st.requests.clear();
            st.files.clear();
            st.shown.clear();
            st.streamed.clear();
            old
        };
        if let Some(thread) = old {
            let ignore = |_: Result<Value>, _: &dyn Fn(Event)| {};
            if let Some(turn) = turn.filter(|t| !t.is_empty()) {
                self.shared.call("turn/interrupt", json!({"threadId": thread, "turnId": turn}), Box::new(ignore));
            }
            self.shared.call("thread/unsubscribe", json!({"threadId": thread}), Box::new(ignore));
        }
        let (tx, rx) = oneshot::channel();
        self.shared.open_thread(resume, tx);
        async move { rx.await.map_err(|_| anyhow!("Codex stopped before the conversation started"))? }.boxed()
    }

    /// Send a user message, preceded by `context` blocks and `(MIME type, content)` images. If Codex
    /// is working, the message is steered into the running turn (`turn/steer`).
    /// `!command` (without images, while idle) runs directly in the shell via
    /// `thread/shellCommand`; `/skill ...` includes its Codex skill.
    pub fn send_message(&self, text: &str, context: &[String], images: &[(&str, &[u8])]) {
        let mut st = self.shared.state.lock().unwrap();
        let command = text.strip_prefix('!').map(str::trim).filter(|c| !c.is_empty());
        if let (Some(command), Some(thread), None, true) = (command, st.thread.clone(), &st.turn, images.is_empty()) {
            st.shell.push(command.to_string());
            drop(st);
            let (shared, command) = (self.shared.clone(), command.to_string());
            return self.shared.call(
                "thread/shellCommand",
                json!({"threadId": thread, "command": command}),
                Box::new(move |result, on_event| {
                    if let Err(e) = result {
                        shared.state.lock().unwrap().shell.retain(|c| *c != command);
                        on_event(notice(&format!("Could not run the command: {e:#}"), true));
                    }
                }),
            );
        }
        let skill = skill_input(text, &st.skills);
        drop(st);
        self.shared.send_input(skill.into_iter().chain(user_input(text, context, images)).collect());
    }

    /// MCP server status in the shape of Claude Code's `mcp_status` answer (`/mcp` dialog).
    pub fn mcp_status(&self) -> BoxFuture<'static, Result<Value>> {
        let response = self.shared.request("mcpServerStatus/list", json!({"limit": 100, "detail": "toolsAndAuthOnly"}));
        async move { Ok(mcp_status(&response.await?)) }.boxed()
    }

    /// Codex skills in the shape of Claude Code's `get_skills_dialog` answer (`/skills` dialog).
    pub fn skills_dialog(&self) -> BoxFuture<'static, Result<Value>> {
        let response = self.shared.request("skills/list", json!({"cwds": [self.shared.cwd]}));
        async move {
            let response = response.await?;
            let skills = response["data"].as_array().into_iter().flatten().flat_map(|e| e["skills"].as_array().into_iter().flatten());
            Ok(json!({"skills": skills.map(|s| json!({"display_name": s["name"], "source": s["scope"], "enabled": s["enabled"]})).collect::<Vec<_>>()}))
        }
        .boxed()
    }

    /// Stop the running turn.
    pub fn interrupt(&self) -> BoxFuture<'static, Result<Value>> {
        let (thread, turn) = {
            let st = self.shared.state.lock().unwrap();
            (st.thread.clone(), st.turn.clone())
        };
        match (thread, turn) {
            (Some(thread), Some(turn)) if !turn.is_empty() => self.shared.request("turn/interrupt", json!({"threadId": thread, "turnId": turn})),
            _ => ready(Ok(Value::Null)).boxed(),
        }
    }

    /// Use model `model` from the next turn on; finishes with that model's id.
    pub fn set_model(&self, model: &str) -> BoxFuture<'static, Result<String>> {
        self.shared.state.lock().unwrap().model = model.to_string();
        ready(Ok(model.to_string())).boxed()
    }

    /// Reasoning level that will be used (the user's choice, if not the thread default).
    pub fn effort(&self) -> BoxFuture<'static, Result<Option<String>>> {
        ready(Ok(self.shared.state.lock().unwrap().effort.clone())).boxed()
    }

    pub fn set_effort(&self, level: &str) -> BoxFuture<'static, Result<Value>> {
        self.shared.state.lock().unwrap().effort = Some(level.to_string());
        ready(Ok(Value::Null)).boxed()
    }

    /// Change the mode (`MODE_*`) from the next turn on.
    pub fn set_mode(&self, mode: &str) -> BoxFuture<'static, Result<Value>> {
        self.shared.state.lock().unwrap().mode = mode.to_string();
        ready(Ok(Value::Null)).boxed()
    }

    /// Fast mode (service tier `priority`) for the next turn.
    pub fn set_fast(&self, on: bool) {
        self.shared.state.lock().unwrap().fast = on;
    }

    /// ChatGPT subscription quota usage (5-hour and weekly windows).
    pub fn usage(&self) -> BoxFuture<'static, Result<Usage>> {
        let response = self.shared.request("account/rateLimits/read", Value::Null);
        async move { Ok(usage_from(&response.await?["rateLimits"])) }.boxed()
    }

    /// Answer [`Event::Permission`].
    pub fn respond(&self, request_id: &str, decision: &Decision) {
        let Some(request) = self.shared.state.lock().unwrap().requests.remove(request_id) else { return };
        let allow = matches!(decision, Decision::Allow { .. });
        let remember = matches!(decision, Decision::Allow { remember, .. } if !remember.is_empty());
        match request {
            Request::Approval(id) => {
                let decision = match (allow, remember) {
                    (true, true) => "acceptForSession",
                    (true, false) => "accept",
                    (false, _) => "decline",
                };
                self.shared.reply(&id, json!({"decision": decision}));
            }
            Request::Permissions(id, requested) => {
                let granted = if allow { requested } else { json!({}) };
                let scope = if remember { "session" } else { "turn" };
                self.shared.reply(&id, json!({"permissions": granted, "scope": scope}));
            }
            Request::Input(id, questions) => {
                let input = match decision {
                    Decision::Allow { input, .. } => input.clone(),
                    Decision::Deny { .. } => Value::Null,
                };
                self.shared.reply(&id, json!({"answers": input_answers(&input, &questions)}));
            }
            Request::Tool(id) => self.shared.reply(&id, tool_reply("The user declined this tool call.", false)),
            Request::Plan => {
                let Decision::Allow { remember, .. } = decision else { return };
                if let Some(mode) = remember.iter().find(|s| s["type"] == "setMode").and_then(|s| s["mode"].as_str()) {
                    self.shared.state.lock().unwrap().mode = mode.to_string();
                }
                self.shared.send_input(vec![text_input(IMPLEMENT_PLAN)]);
            }
        }
    }

    /// Answer [`Event::ToolCall`]: result text, or an error message.
    pub fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        let Some(Request::Tool(id)) = self.shared.state.lock().unwrap().requests.remove(&call.request_id) else { return };
        let reply = match &result {
            Ok(text) => tool_reply(text, true),
            Err(text) => tool_reply(text, false),
        };
        self.shared.reply(&id, reply);
    }

    /// Drop turn `turn_id` and everything after it from the conversation (files are not changed).
    pub fn revert(&self, turn_id: &str) -> BoxFuture<'static, Result<Value>> {
        self.on_thread("thread/revert", |thread| json!({"threadId": thread, "beforeTurnId": turn_id}))
    }

    /// Compact the conversation so the context window has room again.
    pub fn compact(&self) -> BoxFuture<'static, Result<Value>> {
        self.shared.state.lock().unwrap().task = true;
        self.on_thread("thread/compact/start", |thread| json!({"threadId": thread}))
    }

    /// Review uncommitted changes; the result arrives as an answer in this conversation.
    pub fn review(&self) -> BoxFuture<'static, Result<Value>> {
        self.shared.state.lock().unwrap().task = true;
        self.on_thread("review/start", |thread| json!({"threadId": thread, "target": {"type": "uncommittedChanges"}, "delivery": "inline"}))
    }

    /// Threads of this project (same working folder), newest first.
    pub fn list_sessions(&self) -> BoxFuture<'static, Result<Vec<SessionInfo>>> {
        self.list_threads(ThreadList::default())
    }

    /// The threads in `list`, newest first.
    pub fn list_threads(&self, list: ThreadList) -> BoxFuture<'static, Result<Vec<SessionInfo>>> {
        let shared = self.shared.clone();
        let (archived, by_creation) = (list.archived, list.by_creation);
        // Without `useStateDbOnly` Codex rereads its saved threads (tens of MB) on every call, to repair its index.
        let page = move |indexed: bool, cursor: Value| {
            let sort = if list.by_creation { "created_at" } else { "updated_at" };
            // Like `codex resume`: threads of another ChatGPT account can't go on with this one.
            let mut params = json!({"limit": PAGE, "currentAccountOnly": true, "sortKey": sort, "archived": list.archived, "useStateDbOnly": indexed, "cursor": cursor});
            if !list.everywhere {
                params["cwd"] = list.folders.iter().chain([&shared.cwd]).flat_map(|f| cwd_variants(f)).collect();
            }
            shared.request("thread/list", params)
        };
        // The first request is made now, like every other request.
        let first = page(true, Value::Null);
        async move {
            let (mut indexed, mut response) = (true, first.await?);
            // No history at all: the index may not have been built yet. An empty archive is normal.
            if response["data"].as_array().is_none_or(Vec::is_empty) && !archived {
                (indexed, response) = (false, page(false, Value::Null).await?);
            }
            let mut threads = Vec::new();
            loop {
                let unread = response["readStates"].take();
                threads.extend(response["data"].as_array().into_iter().flatten().filter_map(|t| {
                    let info = session_info(t, by_creation)?;
                    Some(SessionInfo { unread: !unread[&info.id]["firstUnread"].is_null(), ..info })
                }));
                match response["nextCursor"].take() {
                    Value::Null => return Ok(threads),
                    cursor => response = page(indexed, cursor).await?,
                }
            }
        }
        .boxed()
    }

    /// Name `thread`, like `/rename`.
    pub fn rename(&self, thread: &str, name: &str) -> BoxFuture<'static, Result<Value>> {
        self.shared.request("thread/name/set", json!({"threadId": thread, "name": name}))
    }

    /// Mark `thread` as read, for the marks in `codex resume` and the VS Code extension. Older versions of Codex have none.
    pub fn mark_read(&self, thread: &str) {
        let (shared, id) = (self.shared.clone(), thread.to_string());
        let read = move |result: Result<Value>, _: &dyn Fn(Event)| {
            let state = result.map(|mut v| v["readState"].take()).unwrap_or_default();
            if !state["firstUnread"].is_null() {
                let params = json!({"threadId": id, "expectedRevision": state["revision"], "operation": {"type": "read"}});
                shared.call("thread/readState/update", params, Box::new(|_, _| {}));
            }
        };
        self.shared.call("thread/read", json!({"threadId": thread, "includeTurns": false}), Box::new(read));
    }

    /// Send the contents of `thread` as events without resuming it.
    pub fn preview(&self, thread: &str) {
        self.shared.load_history(thread, Value::Null);
    }

    /// Start ChatGPT login; finishes with the URL to open in the browser. The new account arrives
    /// as [`Event::Other`] `{"type": "account", "email": ...}` once login finishes.
    pub fn login(&self) -> BoxFuture<'static, Result<String>> {
        let response = self.shared.request("account/login/start", json!({"type": "chatgpt"}));
        async move { response.await?["authUrl"].as_str().map(str::to_string).ok_or_else(|| anyhow!("Codex did not return a sign-in link")) }.boxed()
    }

    pub fn logout(&self) -> BoxFuture<'static, Result<Value>> {
        self.shared.request("account/logout", Value::Null)
    }

    /// Email of the ChatGPT account (or other account kind); `None` if not logged in.
    pub fn account(&self) -> BoxFuture<'static, Result<Option<String>>> {
        let response = self.shared.request("account/read", json!({}));
        async move { Ok(account_email(&response.await?).as_str().map(str::to_string)) }.boxed()
    }

    /// Archive thread `id` (`archive`) or restore it to the history.
    pub fn archive(&self, id: &str, archive: bool) -> BoxFuture<'static, Result<Value>> {
        let method = if archive { "thread/archive" } else { "thread/unarchive" };
        self.shared.request(method, json!({"threadId": id}))
    }

    /// Delete thread `id` from the Codex history.
    pub fn delete(&self, id: &str) -> BoxFuture<'static, Result<Value>> {
        self.shared.request("thread/delete", json!({"threadId": id}))
    }

    /// Request that needs a thread; error if the thread isn't ready.
    fn on_thread(&self, method: &str, params: impl FnOnce(&str) -> Value) -> BoxFuture<'static, Result<Value>> {
        let thread = self.shared.state.lock().unwrap().thread.clone();
        match thread {
            Some(thread) => self.shared.request(method, params(&thread)),
            None => ready(Err(anyhow!("Codex is still starting"))).boxed(),
        }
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
    // Stops at `None`: the reader also holds a sender to answer server requests.
    while let Ok(Some(m)) = rx.recv() {
        if writeln!(stdin, "{m}").and_then(|_| stdin.flush()).is_err() {
            break;
        }
    }
}

impl Shared {
    fn new(tx: mpsc::Sender<Option<Value>>, options: &Options) -> Arc<Self> {
        let mode = if options.mode.is_empty() && options.resume.is_none() { MODE_AUTO.to_string() } else { options.mode.clone() };
        let state = State { model: options.model.clone().unwrap_or_default(), effort: options.effort.clone(), mode, fast: options.fast, ..Default::default() };
        Arc::new(Self { tx, next_id: AtomicU64::new(1), calls: Mutex::default(), state: Mutex::new(state), cwd: options.cwd.clone(), tools: options.tools.clone() })
    }

    fn send(&self, message: Value) {
        let _ = self.tx.send(Some(message));
    }

    /// Send request `method`; `callback` is called from the reader thread with its answer.
    fn call(&self, method: &str, params: Value, callback: Callback) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.calls.lock().unwrap().insert(id, callback);
        let mut message = json!({"id": id, "method": method});
        if !params.is_null() {
            message["params"] = params;
        }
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
        self.call(method, params, Box::new(move |result, _| drop(tx.send(result))));
        async move { rx.await.map_err(|_| anyhow!("Codex stopped before responding"))? }.boxed()
    }

    fn reply(&self, id: &Value, result: Value) {
        self.send(json!({"id": id, "result": result}));
    }

    fn reply_error(&self, id: &Value, message: &str) {
        self.send(json!({"id": id, "error": {"code": -32601, "message": message}}));
    }

    /// `thread/start` (or `thread/resume` + its old turns), then send the waiting input.
    fn open_thread(self: &Arc<Self>, resume: Option<String>, done: oneshot::Sender<Result<()>>) {
        let mut st = self.state.lock().unwrap();
        st.opens += 1;
        let seq = st.opens;
        let mode = st.mode.clone();
        let mut params = json!({"cwd": self.cwd});
        // Left out, a resumed thread goes on with its own, like in the CLI.
        if !mode.is_empty() {
            params["approvalPolicy"] = approval_policy(&mode).into();
            params["permissions"] = permission_profile(&mode).into();
        }
        if !st.model.is_empty() {
            params["model"] = json!(st.model);
        }
        drop(st);
        let method = match &resume {
            Some(id) => {
                params["threadId"] = json!(id);
                "thread/resume"
            }
            None => {
                if !self.tools.is_empty() {
                    let tools: Vec<Value> = self.tools.iter().map(|t| json!({"type": "function", "name": t.name, "description": t.description, "inputSchema": t.input_schema})).collect();
                    params["dynamicTools"] = tools.into();
                }
                "thread/start"
            }
        };
        let this = self.clone();
        self.call(
            method,
            params,
            Box::new(move |result, on_event| {
                let v = match result {
                    Ok(v) => v,
                    Err(e) => return drop(done.send(Err(e))),
                };
                let id = v["thread"]["id"].as_str().unwrap_or_default().to_string();
                let (model, mode) = {
                    let mut st = this.state.lock().unwrap();
                    if st.opens != seq {
                        // There is already a newer open-thread request: this thread is abandoned.
                        st.ignored.insert(id.clone());
                        drop(st);
                        this.call("thread/unsubscribe", json!({"threadId": id}), Box::new(|_, _| {}));
                        return drop(done.send(Ok(())));
                    }
                    st.thread = Some(id.clone());
                    if let Some(model) = v["model"].as_str() {
                        st.model = model.to_string();
                    }
                    let effort = v["reasoningEffort"].as_str().map(str::to_string);
                    st.profiles = v["activePermissionProfile"].is_object();
                    let own = mode_of(&v);
                    let mode = match mode.is_empty() {
                        true => own.to_string(),
                        false if st.profiles && sandbox_mode(own) == sandbox_mode(&mode) => mode,
                        // An older Codex ignored the profile: the next turn sets the mode.
                        false => String::new(),
                    };
                    // Empty unless the user has already chosen another one.
                    if st.mode.is_empty() {
                        st.mode = mode.clone();
                    }
                    st.applied = Applied { mode, model: st.model.clone(), effort: effort.clone() };
                    st.effort = st.effort.take().or(effort);
                    (st.model.clone(), st.mode.clone())
                };
                on_event(Event::Init { session_id: id.clone(), model, permission_mode: mode });
                let _ = done.send(Ok(()));
                match resume {
                    Some(_) => this.load_history(&id, Value::Null),
                    None => this.flush_inputs(),
                }
            }),
        );
    }

    /// Content of the resumed thread from page `cursor` on as events, then send the waiting input.
    fn load_history(self: &Arc<Self>, thread: &str, cursor: Value) {
        let params = json!({"threadId": thread, "itemsView": "full", "sortDirection": "asc", "limit": PAGE, "cursor": cursor});
        let (this, id) = (self.clone(), thread.to_string());
        self.call(
            "thread/turns/list",
            params,
            Box::new(move |result, on_event| {
                // Another thread was opened in the meantime.
                if this.state.lock().unwrap().ignored.contains(&id) {
                    return;
                }
                match result {
                    Ok(v) => {
                        for turn in v["data"].as_array().into_iter().flatten() {
                            let turn_id = turn["id"].as_str().unwrap_or_default();
                            for item in turn["items"].as_array().into_iter().flatten() {
                                this.item_started(item, turn_id, false, on_event);
                                this.item_completed(item, false, on_event);
                            }
                        }
                        if !v["nextCursor"].is_null() {
                            return this.load_history(&id, v["nextCursor"].clone());
                        }
                    }
                    Err(e) => on_event(Event::TurnEnd { is_error: true, text: format!("Could not load this conversation: {e}"), session_id: String::new(), cost_usd: 0. }),
                }
                on_event(Event::Other(json!({"type": "history_loaded"})));
                this.flush_inputs();
            }),
        );
    }

    /// User input: a new turn, steered into the running turn, or held until possible.
    fn send_input(self: &Arc<Self>, input: Vec<Value>) {
        let mut st = self.state.lock().unwrap();
        match (st.thread.clone(), st.turn.clone()) {
            (Some(thread), Some(turn)) if !turn.is_empty() && !st.task => {
                drop(st);
                let params = json!({"threadId": thread, "input": input.clone(), "expectedTurnId": turn});
                let this = self.clone();
                // A turn just finished: send as a new turn.
                self.call("turn/steer", params, Box::new(move |result, _| if result.is_err() { this.start_turn(input) }));
            }
            (Some(_), None) => {
                drop(st);
                self.start_turn(input);
            }
            _ => st.inputs.extend(input),
        }
    }

    fn flush_inputs(self: &Arc<Self>) {
        let inputs = std::mem::take(&mut self.state.lock().unwrap().inputs);
        if !inputs.is_empty() {
            self.send_input(inputs);
        }
    }

    fn start_turn(self: &Arc<Self>, input: Vec<Value>) {
        let mut st = self.state.lock().unwrap();
        let Some(thread) = st.thread.clone() else { return st.inputs.extend(input) };
        if st.turn.is_some() {
            return st.inputs.extend(input);
        }
        let mut params = json!({"threadId": thread, "input": input});
        if st.applied.mode != st.mode {
            params["approvalPolicy"] = approval_policy(&st.mode).into();
            match st.profiles {
                true => params["permissions"] = permission_profile(&st.mode).into(),
                false => params["sandboxPolicy"] = sandbox_policy(&st.mode),
            }
        }
        if !st.model.is_empty() && st.applied.model != st.model {
            params["model"] = json!(st.model);
        }
        if st.effort.is_some() && st.applied.effort != st.effort {
            params["effort"] = json!(st.effort);
        }
        if st.fast {
            params["serviceTierForTurn"] = "priority".into();
        }
        // Plan mode = Codex collaboration mode; also sent when leaving plan.
        if (st.mode == MODE_PLAN || st.applied.mode == MODE_PLAN) && !st.model.is_empty() {
            let kind = if st.mode == MODE_PLAN { "plan" } else { "default" };
            params["collaborationMode"] = json!({"mode": kind, "settings": {"model": st.model, "reasoning_effort": st.effort, "developer_instructions": null}});
        }
        st.applied = Applied { mode: st.mode.clone(), model: st.model.clone(), effort: st.effort.clone() };
        st.turn = Some(String::new());
        drop(st);
        let this = self.clone();
        self.call(
            "turn/start",
            params,
            Box::new(move |result, on_event| match result {
                Ok(v) => this.turn_known(v["turn"]["id"].as_str().unwrap_or_default()),
                Err(e) => {
                    let mut st = this.state.lock().unwrap();
                    if st.turn.as_deref() == Some("") {
                        st.turn = None;
                    }
                    drop(st);
                    on_event(Event::TurnEnd { is_error: true, text: format!("Codex could not start: {e}"), session_id: String::new(), cost_usd: 0. });
                }
            }),
        );
    }

    /// The id of the just-started turn is known; input held meanwhile is steered in.
    fn turn_known(self: &Arc<Self>, id: &str) {
        let mut st = self.state.lock().unwrap();
        if id.is_empty() || st.turn.as_deref().is_some_and(|t| !t.is_empty()) {
            return;
        }
        st.turn = Some(id.to_string());
        let inputs = std::mem::take(&mut st.inputs);
        drop(st);
        if !inputs.is_empty() {
            self.send_input(inputs);
        }
    }

    fn handle(self: &Arc<Self>, m: Value, on_event: &dyn Fn(Event)) {
        let Some(method) = m["method"].as_str() else {
            // Answer to our request.
            let Some(callback) = m["id"].as_u64().and_then(|id| self.calls.lock().unwrap().remove(&id)) else { return };
            let result = match m.get("error") {
                Some(e) => Err(anyhow!("{}", e["message"].as_str().unwrap_or("Codex request failed"))),
                None => Ok(m["result"].clone()),
            };
            return callback(result, on_event);
        };
        let params = &m["params"];
        // Subagent of this conversation: shown under the tool call that started it.
        if let Some((thread, tool)) = params["threadId"].as_str().and_then(|t| Some((t, self.agent_tool(t)?))) {
            return self.in_agent(thread, &tool, on_event, |on_event| match m.get("id") {
                Some(id) => self.server_request(method, id.clone(), params, on_event),
                None => self.agent_notification(thread, method, params, on_event),
            });
        }
        // Other threads (separate review thread, thread before a new session) are not shown.
        let st = self.state.lock().unwrap();
        let other_thread = params["threadId"].as_str().is_some_and(|t| st.ignored.contains(t) || st.thread.as_deref().is_some_and(|mine| mine != t));
        drop(st);
        match m.get("id") {
            Some(id) if other_thread => self.reply_error(id, "This thread is not shown in Tubruk"),
            Some(id) => self.server_request(method, id.clone(), params, on_event),
            None if other_thread => {}
            None => self.notification(method, params, on_event),
        }
    }

    fn server_request(self: &Arc<Self>, method: &str, id: Value, p: &Value, on_event: &dyn Fn(Event)) {
        let key = request_key(&id);
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let item = text(&p["itemId"]);
        let permission = |tool_name: &str, tool_use_id: String, input: Value, suggestions: Vec<Value>| {
            Event::Permission(PermissionRequest { request_id: key.clone(), tool_name: tool_name.into(), tool_use_id, input, description: text(&p["reason"]), suggestions })
        };
        match method {
            "item/commandExecution/requestApproval" => {
                let mut st = self.state.lock().unwrap();
                st.requests.insert(key.clone(), Request::Approval(id));
                // Its card is created by the view from this request if the item isn't shown yet.
                st.shown.insert(item.clone());
                drop(st);
                on_event(permission("Shell", item, json!({"command": text(&p["command"])}), vec![json!("acceptForSession")]));
            }
            "item/fileChange/requestApproval" => {
                self.show_file_item(&item, on_event);
                let mut st = self.state.lock().unwrap();
                let changes = st.files.get(&item).map(|f| f.changes.clone()).unwrap_or_default();
                st.requests.insert(key.clone(), Request::Approval(id));
                st.shown.insert(item.clone());
                drop(st);
                let (name, input) = match changes.as_slice() {
                    [change] => change_tool(change, &self.cwd),
                    _ => ("Patch", json!({"description": files_label(changes.len())})),
                };
                on_event(permission(name, item, input, vec![json!("acceptForSession")]));
            }
            "item/permissions/requestApproval" => {
                let requested = p["permissions"].clone();
                self.state.lock().unwrap().requests.insert(key.clone(), Request::Permissions(id, requested.clone()));
                on_event(permission("Permissions", format!("permissions-{key}"), json!({"description": text(&p["reason"]), "permissions": requested}), vec![json!("session")]));
            }
            "item/tool/requestUserInput" => {
                let questions: Vec<&Value> = p["questions"].as_array().into_iter().flatten().collect();
                let ids = questions.iter().map(|q| (text(&q["question"]), text(&q["id"]))).collect();
                let input = json!({"questions": questions.iter().map(|q| json!({
                    "question": q["question"],
                    "header": q["header"],
                    "options": q["options"].as_array().cloned().unwrap_or_default(),
                    "multiSelect": false,
                })).collect::<Vec<_>>()});
                self.state.lock().unwrap().requests.insert(key.clone(), Request::Input(id, ids));
                on_event(permission("AskUserQuestion", format!("ask-{key}"), input, Vec::new()));
            }
            "item/tool/call" => {
                self.state.lock().unwrap().requests.insert(key.clone(), Request::Tool(id));
                on_event(Event::ToolCall(ToolCall { request_id: key, rpc_id: Value::Null, name: text(&p["tool"]), arguments: p["arguments"].clone() }));
            }
            "mcpServer/elicitation/request" => self.reply(&id, json!({"action": "decline", "content": null, "_meta": null})),
            // ponytail: other requests (ChatGPT token refresh from outside, attestation, API v1) are rejected;
            // handle them one by one if Codex starts sending them to clients like this.
            _ => self.reply_error(&id, &format!("Tubruk does not support {method}")),
        }
    }

    fn notification(self: &Arc<Self>, method: &str, p: &Value, on_event: &dyn Fn(Event)) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        match method {
            "turn/started" => {
                self.turn_known(p["turn"]["id"].as_str().unwrap_or_default());
                let mut st = self.state.lock().unwrap();
                st.last_error = None;
                let init = Event::Init { session_id: st.thread.clone().unwrap_or_default(), model: st.model.clone(), permission_mode: st.mode.clone() };
                drop(st);
                on_event(init);
                on_event(Event::Status(Some("running".into())));
            }
            "turn/completed" => {
                let turn = &p["turn"];
                let mut st = self.state.lock().unwrap();
                st.turn = None;
                st.task = false;
                let error = turn["error"]["message"].as_str().map(str::to_string).or(st.last_error.take());
                let session_id = st.thread.clone().unwrap_or_default();
                drop(st);
                let failed = turn["status"] == "failed";
                self.commands_left(on_event);
                on_event(Event::TurnEnd { is_error: failed, text: if failed { error.unwrap_or_else(|| "Codex stopped with an error.".into()) } else { String::new() }, session_id, cost_usd: 0. });
                self.flush_inputs();
            }
            "item/started" => {
                self.command_changed(&p["item"], true, on_event);
                self.item_started(&p["item"], p["turnId"].as_str().unwrap_or_default(), true, on_event);
            }
            "item/completed" => {
                self.item_completed(&p["item"], true, on_event);
                self.command_changed(&p["item"], false, on_event);
            }
            "item/agentMessage/delta" => {
                let id = text(&p["itemId"]);
                self.state.lock().unwrap().streamed.insert(id.clone());
                self.emit_text(&id, &text(&p["delta"]), on_event);
            }
            "item/reasoning/summaryTextDelta" => {
                let id = text(&p["itemId"]);
                self.state.lock().unwrap().streamed.insert(id.clone());
                self.emit_thinking(&id, &text(&p["delta"]), on_event);
            }
            "item/reasoning/summaryPartAdded" if p["summaryIndex"].as_u64().is_some_and(|i| i > 0) => {
                on_event(Event::ThinkingDelta { parent: None, text: "\n\n".into() });
            }
            "item/fileChange/patchUpdated" => {
                let mut st = self.state.lock().unwrap();
                let file = st.files.entry(text(&p["itemId"])).or_default();
                if !file.shown {
                    file.changes = p["changes"].as_array().cloned().unwrap_or_default();
                }
            }
            // The end of a turn, or another program looked at it.
            "thread/readState/changed" if !p["readState"]["firstUnread"].is_null() && self.state.lock().unwrap().thread.as_deref() == p["threadId"].as_str() => on_event(Event::Other(json!({"type": "unread"}))),
            "turn/plan/updated" => {
                let mut st = self.state.lock().unwrap();
                st.plan_updates += 1;
                st.text_item = None;
                let id = format!("plan-{}-{}", text(&p["turnId"]), st.plan_updates);
                drop(st);
                let todos: Vec<Value> = p["plan"].as_array().into_iter().flatten().map(|s| json!({"content": s["step"], "status": plan_status(&s["status"])})).collect();
                on_event(Event::ToolUse { parent: None, id: id.clone(), name: "TodoWrite".into(), input: json!({"todos": todos}) });
                on_event(Event::ToolResult { parent: None, tool_use_id: id, content: String::new(), is_error: false, original: None });
            }
            "thread/tokenUsage/updated" => {
                let usage = &p["tokenUsage"];
                let model = self.state.lock().unwrap().model.clone();
                if let Some(size) = usage["modelContextWindow"].as_u64() {
                    on_event(Event::ContextWindow { model: model.clone(), size });
                }
                if let Some(tokens) = usage["last"]["totalTokens"].as_u64() {
                    on_event(Event::Context { parent: None, model, tokens });
                }
            }
            "account/rateLimits/updated" => {
                let usage = usage_from(&p["rateLimits"]);
                if usage != Usage::default() {
                    on_event(Event::RateLimit(usage));
                }
            }
            "error" => {
                let message = text(&p["error"]["message"]);
                match p["willRetry"] == true {
                    true => on_event(Event::Status(Some(message))),
                    false => {
                        let details = p["error"]["additionalDetails"].as_str().filter(|d| !d.is_empty());
                        self.state.lock().unwrap().last_error = Some(details.map_or(message.clone(), |d| format!("{message}\n{d}")));
                    }
                }
            }
            "serverRequest/resolved" => {
                let key = request_key(&p["requestId"]);
                if self.state.lock().unwrap().requests.remove(&key).is_some() {
                    on_event(Event::PermissionCancelled { request_id: key });
                }
            }
            "item/commandExecution/outputDelta" => {
                on_event(Event::Other(json!({"type": "tool_output", "id": p["itemId"], "text": p["delta"]})));
            }
            "warning" | "guardianWarning" => self.warn(&text(&p["message"]), on_event),
            "model/rerouted" => on_event(notice(&format!("Codex switched from {} to {}.", text(&p["fromModel"]), text(&p["toModel"])), false)),
            "account/login/completed" if p["success"] != true => {
                let error = p["error"].as_str().unwrap_or("sign-in was cancelled");
                on_event(notice(&format!("Could not sign in to Codex: {error}"), true));
            }
            // Available models change along with the account (e.g. free vs team plan).
            "account/login/completed" => {
                let me = self.clone();
                self.call(
                    "account/read",
                    json!({}),
                    Box::new(move |result, _| {
                        let Ok(account) = result else { return };
                        me.call(
                            "model/list",
                            json!({}),
                            Box::new(move |models, on_event| {
                                let init = init_value(&account, &models.unwrap_or_default());
                                on_event(Event::Other(json!({"type": "account", "email": account_email(&account), "models": init["models"]})));
                            }),
                        );
                    }),
                )
            }
            _ => {}
        }
    }

    /// Item started (`live`) or item from the thread history (`live == false`, directly followed by
    /// [`Self::item_completed`]).
    fn item_started(self: &Arc<Self>, item: &Value, turn: &str, live: bool, on_event: &dyn Fn(Event)) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let id = text(&item["id"]);
        let tool = |name: &str, input: Value| self.show_tool(&id, None, name, input, on_event);
        match item["type"].as_str().unwrap_or_default() {
            "userMessage" => {
                let mut st = self.state.lock().unwrap();
                (st.text_item, st.thinking_item) = (None, None);
                drop(st);
                on_event(Event::User { text: user_text(&item["content"]), uuid: turn.to_string() });
            }
            "commandExecution" => {
                let typed = match item["source"] == "userShell" {
                    true => self.state.lock().unwrap().shell.pop(),
                    false => None,
                };
                tool("Shell", json!({"command": typed.map_or(item["command"].clone(), Value::from)}))
            }
            "imageGeneration" => tool("ImageGeneration", json!({"prompt": item["revisedPrompt"]})),
            "fileChange" => {
                let changes = item["changes"].as_array().cloned().unwrap_or_default();
                // File contents before the patch is applied, for the diff tab afterwards.
                let originals = match live {
                    true => changes.iter().map(original_text).collect(),
                    false => Vec::new(),
                };
                let mut st = self.state.lock().unwrap();
                let file = st.files.entry(id.clone()).or_default();
                if !changes.is_empty() {
                    file.changes = changes;
                }
                file.originals = originals;
                drop(st);
                self.show_file_item(&id, on_event);
            }
            "mcpToolCall" => tool(&format!("mcp__{}__{}", text(&item["server"]), text(&item["tool"])), item["arguments"].clone()),
            "dynamicToolCall" => tool(&format!("{EDITOR_TOOL_PREFIX}{}", text(&item["tool"])), item["arguments"].clone()),
            "webSearch" => tool("WebSearch", json!({"query": item["query"]})),
            "collabAgentToolCall" => {
                let (name, input) = agents::collab_tool(item);
                tool(name, input);
            }
            "subAgentActivity" => self.agent_activity(item, on_event),
            "imageView" => tool("ViewImage", json!({"file_path": relative(&text(&item["path"]), &self.cwd)})),
            "contextCompaction" if live => on_event(Event::Status(Some("compacting".into()))),
            "enteredReviewMode" if live => on_event(Event::Status(Some("reviewing".into()))),
            _ => {}
        }
    }

    fn item_completed(self: &Arc<Self>, item: &Value, live: bool, on_event: &dyn Fn(Event)) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let id = text(&item["id"]);
        let status = item["status"].as_str().unwrap_or("completed");
        let result = |content: String, is_error: bool| Event::ToolResult { parent: None, tool_use_id: id.clone(), content, is_error, original: None };
        let streamed = self.state.lock().unwrap().streamed.remove(&id);
        match item["type"].as_str().unwrap_or_default() {
            "agentMessage" if !streamed => self.emit_text(&id, &text(&item["text"]), on_event),
            "reasoning" if !streamed => {
                let summary: Vec<&str> = item["summary"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                if !summary.is_empty() {
                    self.emit_thinking(&id, &summary.join("\n\n"), on_event);
                }
            }
            "commandExecution" => {
                let output = text(&item["aggregatedOutput"]);
                let exit = item["exitCode"].as_i64();
                let content = match status {
                    "declined" => "The user declined this command.".to_string(),
                    _ => output,
                };
                on_event(result(content, status != "completed" || exit.is_some_and(|c| c != 0)));
            }
            "fileChange" => {
                let changes = item["changes"].as_array().cloned().unwrap_or_default();
                let mut st = self.state.lock().unwrap();
                let file = st.files.entry(id.clone()).or_default();
                if !file.shown && !changes.is_empty() {
                    file.changes = changes;
                }
                drop(st);
                self.show_file_item(&id, on_event);
                let file = self.state.lock().unwrap().files.remove(&id).unwrap_or_default();
                let failed = status != "completed";
                let original = |i: usize| file.originals.get(i).cloned().flatten().filter(|_| !failed);
                let content = match status {
                    "declined" => "The user declined these changes.",
                    "failed" => "Codex could not apply these changes.",
                    _ => "Applied.",
                };
                if file.changes.len() > 1 {
                    for i in 0..file.changes.len() {
                        on_event(Event::ToolResult { parent: Some(id.clone()), tool_use_id: format!("{id}/{i}"), content: content.into(), is_error: failed, original: original(i) });
                    }
                }
                let single = if file.changes.len() == 1 { original(0) } else { None };
                on_event(Event::ToolResult { parent: None, tool_use_id: id.clone(), content: content.into(), is_error: failed, original: single });
            }
            "mcpToolCall" => {
                let error = item["error"]["message"].as_str();
                let content = error.map(str::to_string).unwrap_or_else(|| content_text(&item["result"]["content"], "text"));
                on_event(result(content, error.is_some() || status == "failed"));
            }
            "dynamicToolCall" => on_event(result(content_text(&item["contentItems"], "text"), item["success"] == false)),
            "collabAgentToolCall" => {
                on_event(result(String::new(), status == "failed"));
                if item["tool"] == "spawnAgent" {
                    let name = agents::collab_tool(item).1["description"].as_str().unwrap_or_default().to_string();
                    item["receiverThreadIds"].as_array().into_iter().flatten().filter_map(Value::as_str).for_each(|t| self.agent_spawned(t, item, name.clone(), on_event));
                }
            }
            // The call is done as soon as the agent runs; its state arrives as task updates.
            "subAgentActivity" if item["kind"] == "started" => on_event(result(String::new(), false)),
            "webSearch" | "imageView" => on_event(result(String::new(), status == "failed")),
            "imageGeneration" => {
                let failure = item["failure"]["message"].as_str().or(item["failure"].as_str());
                let content = failure.map_or_else(|| relative(&text(&item["savedPath"]), &self.cwd), str::to_string);
                on_event(result(content, failure.is_some() || status == "failed"));
            }
            "contextCompaction" => on_event(Event::Compacted { pre: None, post: None }),
            "exitedReviewMode" => self.emit_text(&id, &text(&item["review"]), on_event),
            "plan" => {
                let input = json!({"plan": item["text"]});
                self.state.lock().unwrap().text_item = None;
                on_event(Event::ToolUse { parent: None, id: id.clone(), name: "ExitPlanMode".into(), input: input.clone() });
                let ask = live && self.state.lock().unwrap().mode == MODE_PLAN;
                match ask {
                    true => {
                        let key = format!("plan-{id}");
                        self.state.lock().unwrap().requests.insert(key.clone(), Request::Plan);
                        on_event(Event::Permission(PermissionRequest { request_id: key, tool_name: "ExitPlanMode".into(), tool_use_id: id, input, description: String::new(), suggestions: Vec::new() }));
                    }
                    false => on_event(result(String::new(), false)),
                }
            }
            _ => {}
        }
    }

    /// Codex warnings (guardian, ...) once per message content, only while a turn is running:
    /// warnings when a thread is opened (outdated config) repeat every session and are unrelated
    /// to the conversation, so they don't cover the welcome screen.
    fn warn(&self, message: &str, on_event: &dyn Fn(Event)) {
        let mut st = self.state.lock().unwrap();
        if !message.is_empty() && st.turn.is_some() && st.warned.insert(message.to_string()) {
            drop(st);
            on_event(notice(message, false));
        }
    }

    /// `ToolUse` once per id (cards created by the view from a permission request are not resent).
    fn show_tool(&self, id: &str, parent: Option<String>, name: &str, input: Value, on_event: &dyn Fn(Event)) {
        let mut st = self.state.lock().unwrap();
        st.text_item = None;
        st.thinking_item = None;
        if !st.shown.insert(id.to_string()) {
            return;
        }
        drop(st);
        on_event(Event::ToolUse { parent, id: id.to_string(), name: name.into(), input });
    }

    /// File change card `id`: one file = tool `Edit`/`Write`/..., several = `Patch` with children.
    fn show_file_item(&self, id: &str, on_event: &dyn Fn(Event)) {
        let mut st = self.state.lock().unwrap();
        let Some(file) = st.files.get_mut(id).filter(|f| !f.shown && !f.changes.is_empty()) else { return };
        file.shown = true;
        let changes = file.changes.clone();
        drop(st);
        match changes.as_slice() {
            [change] => {
                let (name, input) = change_tool(change, &self.cwd);
                self.show_tool(id, None, name, input, on_event);
            }
            _ => {
                self.show_tool(id, None, "Patch", json!({"description": files_label(changes.len())}), on_event);
                for (i, change) in changes.iter().enumerate() {
                    let (name, input) = change_tool(change, &self.cwd);
                    self.show_tool(&format!("{id}/{i}"), Some(id.to_string()), name, input, on_event);
                }
            }
        }
    }

    /// Answer text of item `id`; answers from other items are separated by a paragraph.
    fn emit_text(&self, id: &str, text: &str, on_event: &dyn Fn(Event)) {
        if text.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap();
        let gap = st.text_item.as_deref().is_some_and(|t| t != id);
        st.text_item = Some(id.to_string());
        drop(st);
        let text = if gap { format!("\n\n{text}") } else { text.to_string() };
        on_event(Event::TextDelta { parent: None, text });
    }

    fn emit_thinking(&self, id: &str, text: &str, on_event: &dyn Fn(Event)) {
        let mut st = self.state.lock().unwrap();
        let gap = st.thinking_item.as_deref().is_some_and(|t| t != id);
        st.thinking_item = Some(id.to_string());
        st.text_item = None;
        drop(st);
        let text = if gap { format!("\n\n{text}") } else { text.to_string() };
        on_event(Event::ThinkingDelta { parent: None, text });
    }
}

/// Server request key for the view: the JSON-RPC id as text.
fn request_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn text_input(text: &str) -> Value {
    json!({"type": "text", "text": text, "text_elements": []})
}

/// `turn/start` input: user text first (Codex uses the first text as the thread title),
/// then images (data URLs), then editor context blocks (`<ide_...>`).
fn user_input(text: &str, context: &[String], images: &[(&str, &[u8])]) -> Vec<Value> {
    let images = images.iter().map(|(mime, data)| json!({"type": "image", "url": format!("data:{mime};base64,{}", base64(data))}));
    (!text.is_empty()).then(|| text_input(text)).into_iter().chain(images).chain(context.iter().map(|c| text_input(c))).collect()
}

/// Note for the chat: [`Event::Other`] `{"type": "notice", "text", "error"}`.
fn notice(text: &str, error: bool) -> Event {
    Event::Other(json!({"type": "notice", "text": text, "error": error}))
}

/// Enabled skills from the `skills/list` answer: (name, short description, path).
fn skill_list(response: &Value) -> Vec<(String, String, String)> {
    let skills = response["data"].as_array().into_iter().flatten().flat_map(|e| e["skills"].as_array().into_iter().flatten());
    skills
        .filter(|s| s["enabled"] != false)
        .filter_map(|s| {
            let description = s["shortDescription"].as_str().or(s["description"].as_str()).unwrap_or_default();
            Some((s["name"].as_str()?.to_string(), description.lines().next().unwrap_or_default().to_string(), s["path"].as_str()?.to_string()))
        })
        .collect()
}

/// `skill` input for a message starting with `/skill-name`.
fn skill_input(text: &str, skills: &HashMap<String, String>) -> Option<Value> {
    let name = text.strip_prefix('/')?.split_whitespace().next()?;
    skills.get(name).map(|path| json!({"type": "skill", "name": name, "path": path}))
}

/// `mcpServerStatus/list` answer in the shape of Claude Code's `mcp_status`.
fn mcp_status(response: &Value) -> Value {
    let servers = response["data"].as_array().into_iter().flatten().map(|s| {
        let tools: Vec<Value> = s["tools"].as_object().map(|t| t.keys().map(|k| json!({"name": k})).collect()).unwrap_or_default();
        let status = match (s["runtimeStatus"].as_str(), s["authStatus"].as_str()) {
            (_, Some("notLoggedIn")) => "needs-auth",
            (Some("authenticationRequired"), _) => "needs-auth",
            (Some(status), _) => status,
            (None, _) if !tools.is_empty() => "connected",
            (None, _) => "not connected",
        };
        json!({"name": s["name"], "status": status, "tools": tools})
    });
    json!({"mcpServers": servers.collect::<Vec<_>>()})
}

/// User message text for the chat: the first text block that isn't editor context. Messages from
/// the Codex VS Code extension combine the context and the request in one text.
fn user_text(content: &Value) -> String {
    let texts: Vec<&str> = content.as_array().into_iter().flatten().filter(|c| c["type"] == "text").filter_map(|c| c["text"].as_str()).collect();
    let text = texts.iter().find(|t| !t.starts_with("<ide_")).or(texts.last()).copied().unwrap_or_default();
    text.rsplit_once("## My request for Codex:").map_or(text, |(_, request)| request).trim().to_string()
}

/// File contents before change `change` (empty for new files); `None` if unreadable.
fn original_text(change: &Value) -> Option<String> {
    match change["kind"]["type"].as_str() {
        Some("add") => Some(String::new()),
        _ => std::fs::read_to_string(change["path"].as_str()?).ok(),
    }
}

/// Project-relative path if inside it (the drive letter case may differ between Codex and the editor).
fn relative(path: &str, cwd: &Path) -> String {
    let normalize = |p: &str| p.replace('\\', "/").to_lowercase();
    let root = normalize(&cwd.to_string_lossy());
    let root = root.trim_end_matches('/');
    // Lowercasing can change the byte length of non-ASCII characters: the slice is checked.
    let rest = normalize(path).strip_prefix(root).and_then(|rest| rest.strip_prefix('/')).map(str::len);
    rest.and_then(|len| path.get(path.len().checked_sub(len)?..)).unwrap_or(path).to_string()
}

/// Working folder for the `thread/list` filter: Codex matches exactly, including the drive letter.
fn cwd_variants(cwd: &Path) -> Vec<String> {
    let path = cwd.to_string_lossy().to_string();
    let mut chars = path.chars();
    let flipped = match (chars.next(), chars.next()) {
        (Some(d), Some(':')) if d.is_ascii_alphabetic() => {
            let d = if d.is_ascii_lowercase() { d.to_ascii_uppercase() } else { d.to_ascii_lowercase() };
            Some(format!("{d}{}", &path[1..]))
        }
        _ => None,
    };
    std::iter::once(path).chain(flipped).collect()
}

fn files_label(n: usize) -> String {
    format!("{n} files")
}

/// One file change as a tool the view knows: `Write` (new file), `Delete`, `Edit`
/// (one hunk), or `MultiEdit`.
fn change_tool(change: &Value, cwd: &Path) -> (&'static str, Value) {
    let path = relative(change["path"].as_str().unwrap_or_default(), cwd);
    let diff = change["diff"].as_str().unwrap_or_default();
    match change["kind"]["type"].as_str() {
        Some("add") => ("Write", json!({"file_path": path, "content": diff})),
        Some("delete") => ("Delete", json!({"file_path": path})),
        _ => {
            let edits = hunks(diff);
            match edits.as_slice() {
                [(old, new)] => ("Edit", json!({"file_path": path, "old_string": old, "new_string": new})),
                _ => ("MultiEdit", json!({"file_path": path, "edits": edits.iter().map(|(o, n)| json!({"old_string": o, "new_string": n})).collect::<Vec<_>>()})),
            }
        }
    }
}

/// Unified diff hunks (`@@ -a,b +c,d @@` then ` `/`-`/`+` lines) into (old text, new text)
/// pairs: context goes into both. Lines before the first hunk (file header) are skipped.
fn hunks(diff: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut current: Option<(Vec<&str>, Vec<&str>)> = None;
    let finish = |current: Option<(Vec<&str>, Vec<&str>)>, out: &mut Vec<(String, String)>| {
        if let Some((old, new)) = current {
            out.push((old.join("\n"), new.join("\n")));
        }
    };
    for line in diff.lines() {
        if line.starts_with("@@") {
            finish(current.take(), &mut out);
            current = Some(Default::default());
            continue;
        }
        let Some((old, new)) = current.as_mut() else { continue };
        match line.split_at_checked(1) {
            Some(("-", rest)) => old.push(rest),
            Some(("+", rest)) => new.push(rest),
            Some(("\\", _)) => {}
            Some((_, rest)) => {
                old.push(rest);
                new.push(rest);
            }
            // Empty context lines whose leading space was stripped.
            None => {
                old.push("");
                new.push("");
            }
        }
    }
    finish(current, &mut out);
    out
}

/// Codex plan step status → `TodoWrite` status.
fn plan_status(status: &Value) -> &'static str {
    match status.as_str() {
        Some("completed") => "completed",
        Some("inProgress") => "in_progress",
        _ => "pending",
    }
}

/// Text from a tool result's content list (`[{type, text}]`).
fn content_text(content: &Value, key: &str) -> String {
    content.as_array().into_iter().flatten().filter_map(|c| c[key].as_str()).collect::<Vec<_>>().join("\n")
}

fn tool_reply(text: &str, success: bool) -> Value {
    json!({"contentItems": [{"type": "inputText", "text": text}], "success": success})
}

/// `requestUserInput` answer from an `AskUserQuestion` input answered by the view
/// (`answers`: question text → chosen label).
fn input_answers(input: &Value, questions: &[(String, String)]) -> Value {
    let answers: serde_json::Map<String, Value> = questions
        .iter()
        .filter_map(|(question, id)| Some((id.clone(), json!({"answers": [input["answers"][question].as_str()?]}))))
        .collect();
    answers.into()
}

/// Quota windows from `RateLimitSnapshot`: windows up to a day are treated as the session (5 hours), longer
/// ones as weekly; without a duration, `primary` = session and `secondary` = weekly.
pub fn usage_from(snapshot: &Value) -> Usage {
    let mut usage = Usage::default();
    for (key, weekly) in [("primary", false), ("secondary", true)] {
        let w = &snapshot[key];
        let (Some(percent), Some(resets_at)) = (w["usedPercent"].as_f64(), w["resetsAt"].as_i64()) else { continue };
        let window = Some(Window { percent, resets_at });
        match w["windowDurationMins"].as_u64().map_or(weekly, |m| m > 24 * 60) {
            true => usage.seven_day = window,
            false => usage.five_hour = window,
        }
    }
    usage
}

fn account_email(response: &Value) -> Value {
    let account = &response["account"];
    match account["type"].as_str() {
        Some("chatgpt") => account["email"].clone(),
        Some("apiKey") => json!("API key"),
        Some(other) => json!(other),
        None => Value::Null,
    }
}

/// `account/read` + `model/list` answers in the shape of Claude Code's `initialize` answer.
fn init_value(account: &Value, models: &Value) -> Value {
    let email = account_email(account);
    let models: Vec<Value> = models["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["hidden"] != true)
        .map(|m| {
            let efforts: Vec<&Value> = m["supportedReasoningEfforts"].as_array().into_iter().flatten().map(|e| &e["reasoningEffort"]).collect();
            json!({"value": m["model"], "resolvedModel": m["model"], "displayName": m["displayName"], "description": m["description"], "supportedEffortLevels": efforts})
        })
        .collect();
    let account = if email.is_null() { Value::Null } else { json!({"email": email}) };
    json!({"account": account, "models": models, "commands": []})
}

/// One thread from `thread/list` as a history entry, with the time it was created or (not `by_creation`) used last.
fn session_info(thread: &Value, by_creation: bool) -> Option<SessionInfo> {
    let id = thread["id"].as_str()?.to_string();
    // The preview concatenates all input text, including editor context blocks (`<ide_...>`).
    let preview = without_ide_blocks(&user_text(&json!([{"type": "text", "text": thread["preview"]}])));
    let title = thread["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| preview.split_whitespace().take(50).collect::<Vec<_>>().join(" ").chars().take(200).collect());
    let modified = UNIX_EPOCH + Duration::from_secs(thread[if by_creation { "createdAt" } else { "updatedAt" }].as_u64().unwrap_or(0));
    Some(SessionInfo {
        cwd: thread["cwd"].as_str().map(PathBuf::from),
        branch: thread["gitInfo"]["branch"].as_str().map(str::to_string),
        first_message: Some(preview.to_lowercase().into()),
        ..SessionInfo::new(id, if title.is_empty() { "Untitled".into() } else { title }, modified.min(SystemTime::now()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared without a process: outgoing messages are collected in `rx`.
    fn shared(mode: &str) -> (Arc<Shared>, mpsc::Receiver<Option<Value>>) {
        let (tx, rx) = mpsc::channel();
        let shared = Shared::new(tx, &Options { cwd: PathBuf::from("D:/proj"), mode: mode.into(), ..Default::default() });
        {
            let mut st = shared.state.lock().unwrap();
            st.ready = true;
            st.thread = Some("t1".into());
            st.model = "gpt".into();
            st.applied = Applied { mode: mode.into(), model: "gpt".into(), effort: None };
        }
        (shared, rx)
    }

    fn feed(shared: &Arc<Shared>, messages: &[Value]) -> Vec<Event> {
        let events = Mutex::new(Vec::new());
        for m in messages {
            shared.handle(m.clone(), &|e| events.lock().unwrap().push(e));
        }
        events.into_inner().unwrap()
    }

    fn sent(rx: &mpsc::Receiver<Option<Value>>) -> Vec<Value> {
        rx.try_iter().flatten().collect()
    }

    fn session(shared: Arc<Shared>) -> Session {
        Session { shared, child: None }
    }

    #[test]
    fn unified_hunks_become_text_pairs() {
        let diff = "@@ -4,3 +4,3 @@\n // keep\n-old line\n+new line\n \n@@ -20,2 +20,3 @@\n a\n+b\n\\ No newline at end of file\n";
        assert_eq!(hunks(diff), vec![("// keep\nold line\n".to_string(), "// keep\nnew line\n".to_string()), ("a".to_string(), "a\nb".to_string())]);
        assert_eq!(hunks("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-x\n+y"), vec![("x".to_string(), "y".to_string())], "file header skipped");
        let cwd = Path::new("D:\\proj");
        let one = json!({"path": "d:\\proj\\src\\a.rs", "kind": {"type": "update", "move_path": null}, "diff": "@@ -1 +1 @@\n-a\n+b"});
        assert_eq!(change_tool(&one, cwd), ("Edit", json!({"file_path": "src\\a.rs", "old_string": "a", "new_string": "b"})));
        let add = json!({"path": "D:\\other\\n.rs", "kind": {"type": "add"}, "diff": "fn main() {}\n"});
        assert_eq!(change_tool(&add, cwd), ("Write", json!({"file_path": "D:\\other\\n.rs", "content": "fn main() {}\n"})), "outside the project stays absolute");
        assert_eq!(change_tool(&json!({"path": "D:\\proj\\a", "kind": {"type": "delete"}, "diff": "x"}), cwd).0, "Delete");
        assert_eq!(change_tool(&json!({"path": "D:\\proj\\a", "kind": {"type": "update"}, "diff": diff}), cwd).0, "MultiEdit");
    }

    #[test]
    fn threads_are_listed_from_the_index() {
        // The answers to the list requests in turn; returns how many threads came back and `useStateDbOnly` of every request.
        let list = |archived: bool, answers: &[Value]| {
            let (shared, rx) = shared("default");
            let result = session(shared.clone()).list_threads(ThreadList { archived, ..Default::default() });
            let mut indexed = Vec::new();
            let mut answers = answers.iter();
            let mut result = std::pin::pin!(result);
            loop {
                for request in sent(&rx) {
                    indexed.push(request["params"]["useStateDbOnly"].clone());
                    let answer = answers.next().expect("one more request");
                    let result = if answer.is_array() { json!({"data": answer}) } else { answer.clone() };
                    feed(&shared, &[json!({"id": request["id"], "result": result})]);
                }
                if let Some(threads) = (&mut result).now_or_never() {
                    return (threads.unwrap().len(), indexed);
                }
            }
        };
        let thread = json!([{"id": "t", "preview": "hi"}]);
        assert_eq!(list(false, std::slice::from_ref(&thread)), (1, vec![json!(true)]));
        assert_eq!(list(false, &[json!([]), thread]), (1, vec![json!(true), json!(false)]), "index not built yet");
        assert_eq!(list(true, &[json!([])]), (0, vec![json!(true)]), "an empty archive is not searched for");
        let pages = [json!({"data": [{"id": "a"}], "nextCursor": "2"}), json!({"data": [{"id": "b"}, {"id": "c"}], "nextCursor": null})];
        assert_eq!(list(false, &pages), (3, vec![json!(true), json!(true)]), "every page");

        let params = |list: ThreadList| {
            let (shared, rx) = shared("default");
            drop(session(shared).list_threads(list));
            sent(&rx).remove(0)["params"].take()
        };
        let worktree = params(ThreadList { folders: vec!["/wt".into()], ..Default::default() });
        assert_eq!((&worktree["currentAccountOnly"], &worktree["cwd"]), (&json!(true), &json!(["/wt", "D:/proj", "d:/proj"])));
        assert_eq!(params(ThreadList { everywhere: true, ..Default::default() })["cwd"], Value::Null);
    }

    #[test]
    fn resumed_threads_keep_their_own_permissions() {
        // Resume with `mode`, the user picks `then` meanwhile. Returns the resume request, the mode shown and the next turn.
        let resume = |mode: &str, then: Option<&str>, answer: Value| {
            let (shared, rx) = shared(MODE_AUTO);
            let s = session(shared.clone());
            let _ = s.open_thread(Some("old".into()), mode, None, None);
            let request = sent(&rx).pop().unwrap();
            if let Some(mode) = then {
                let _ = s.set_mode(mode);
            }
            let events = feed(&shared, &[json!({"id": request["id"], "result": answer})]);
            let shown = events.iter().find_map(|e| if let Event::Init { permission_mode, .. } = e { Some(permission_mode.clone()) } else { None }).unwrap();
            s.send_message("hi", &[], &[]);
            let turn = sent(&rx).into_iter().find(|m| m["method"] == "turn/start").unwrap();
            (request["params"].clone(), shown, turn["params"].clone())
        };
        let answer = |sandbox: &str| json!({"thread": {"id": "old"}, "model": "m", "sandbox": {"type": sandbox}, "activePermissionProfile": {"id": ":x"}});
        let (request, shown, turn) = resume("", None, answer("dangerFullAccess"));
        assert_eq!((&request["permissions"], &request["approvalPolicy"], shown.as_str()), (&Value::Null, &Value::Null, MODE_FULL_ACCESS));
        assert_eq!((&turn["permissions"], &turn["approvalPolicy"]), (&Value::Null, &Value::Null), "nothing changed");
        assert_eq!(resume("", None, answer("readOnly")).1, MODE_READ_ONLY);
        let (_, shown, turn) = resume("", Some(MODE_READ_ONLY), answer("dangerFullAccess"));
        assert_eq!((shown.as_str(), &turn["permissions"]), (MODE_READ_ONLY, &json!(":read-only")), "the user's choice wins");
        let (request, shown, turn) = resume(MODE_AUTO, None, answer("workspaceWrite"));
        assert_eq!((&request["permissions"], shown.as_str(), &turn["permissions"]), (&json!(":workspace"), MODE_AUTO, &Value::Null));
        // A Codex that doesn't know the profile started it with something else.
        let (_, shown, turn) = resume(MODE_READ_ONLY, None, json!({"thread": {"id": "old"}, "sandbox": {"type": "workspaceWrite"}}));
        assert_eq!((shown.as_str(), &turn["sandboxPolicy"]["type"]), (MODE_READ_ONLY, &json!("readOnly")));
    }

    #[test]
    fn threads_are_marked_read_once_seen() {
        let (shared, rx) = shared(MODE_AUTO);
        let changed = |thread: &str, first: Value| json!({"method": "thread/readState/changed", "params": {"threadId": thread, "readState": {"firstUnread": first, "revision": "7"}}});
        let turn = json!({"type": "turn", "turnId": "x"});
        assert_eq!(feed(&shared, &[changed("t1", Value::Null), changed("other", turn.clone())]), []);
        assert_eq!(feed(&shared, &[changed("t1", turn.clone())]), [Event::Other(json!({"type": "unread"}))]);

        let mark = |first: Value| {
            session(shared.clone()).mark_read("t1");
            let read = sent(&rx).remove(0);
            feed(&shared, &[json!({"id": read["id"], "result": {"thread": {"id": "t1"}, "readState": {"firstUnread": first, "revision": "7"}}})]);
            sent(&rx)
        };
        assert_eq!(mark(turn)[0]["params"], json!({"threadId": "t1", "expectedRevision": "7", "operation": {"type": "read"}}));
        assert!(mark(Value::Null).is_empty(), "already read");
    }

    #[test]
    fn rate_limit_windows_by_duration() {
        let snapshot = json!({"primary": {"usedPercent": 12.5, "windowDurationMins": 300, "resetsAt": 100}, "secondary": {"usedPercent": 40.0, "windowDurationMins": 10080, "resetsAt": 200}});
        let usage = usage_from(&snapshot);
        assert_eq!(usage.five_hour, Some(Window { percent: 12.5, resets_at: 100 }));
        assert_eq!(usage.seven_day, Some(Window { percent: 40.0, resets_at: 200 }));
        assert_eq!(usage_from(&json!({"primary": null, "secondary": null})), Usage::default());
    }

    #[test]
    fn init_value_matches_claude_shape() {
        let models = json!({"data": [
            {"model": "gpt-a", "displayName": "GPT A", "description": "d", "hidden": false, "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "high"}]},
            {"model": "hidden", "hidden": true},
        ]});
        let init = init_value(&json!({"account": {"type": "chatgpt", "email": "a@b.c"}}), &models);
        let list = agent_protocol::ModelInfo::list(&init);
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].value.as_str(), list[0].display_name.as_str()), ("gpt-a", "GPT A"));
        assert_eq!(list[0].effort_levels, ["low", "high"]);
        assert_eq!(init["account"]["email"], "a@b.c");
        assert!(init_value(&json!({"account": null}), &models)["account"].is_null(), "not logged in");
    }

    #[test]
    fn user_text_and_session_titles() {
        let content = json!([{"type": "text", "text": "<ide_selection>x</ide_selection>"}, {"type": "image", "url": "data:"}, {"type": "text", "text": "fix it"}]);
        assert_eq!(user_text(&content), "fix it");
        assert_eq!(user_text(&json!([{"type": "text", "text": "fix it"}, {"type": "text", "text": "<ide_opened_file>a</ide_opened_file>"}])), "fix it");
        let vscode = json!([{"type": "text", "text": "# Context from my IDE setup:\n\n## Open tabs:\n- a\n\n## My request for Codex:\nexplain\n"}]);
        assert_eq!(user_text(&vscode), "explain");
        let info = session_info(&json!({"id": "t", "name": null, "preview": "first line\nsecond", "updatedAt": 10}), false).unwrap();
        assert_eq!((info.title.as_str(), info.modified), ("first line second", UNIX_EPOCH + Duration::from_secs(10)));
        assert_eq!(cwd_variants(Path::new("d:\\x")), ["d:\\x", "D:\\x"]);
        let title = |preview: &str| session_info(&json!({"id": "t", "preview": preview}), false).unwrap().title;
        assert_eq!(title("Reply OK<ide_opened_file>The user opened a.rs</ide_opened_file>"), "Reply OK");
        assert_eq!(title("<ide_opened_file>x</ide_opened_file>hi"), "hi");
        assert_eq!(title("<ide_selection>cut off befo"), "Untitled");
    }

    #[test]
    fn subagents_show_under_the_tool_that_started_them() {
        let (shared, rx) = shared(MODE_AUTO);
        let events = feed(&shared, &[
            json!({"method": "item/started", "params": {"threadId": "t1", "item": {"type": "subAgentActivity", "id": "a", "kind": "started", "agentThreadId": "s1", "agentPath": "/root/read_calc", "model": "luna", "startedAtMs": 5}}}),
            json!({"method": "item/completed", "params": {"threadId": "t1", "item": {"type": "subAgentActivity", "id": "a", "kind": "started", "agentThreadId": "s1", "agentPath": "/root/read_calc", "model": "luna", "startedAtMs": 5}}}),
        ]);
        let task = |e: &Event| if let Event::Task(t) = e { (**t).clone() } else { panic!("{e:?}") };
        let tools: Vec<_> = events.iter().filter(|e| matches!(e, Event::ToolUse { .. } | Event::ToolResult { .. })).collect();
        assert!(matches!(&tools[..], [Event::ToolUse { id, name, .. }, Event::ToolResult { tool_use_id, .. }] if id == "a" && name == "Agent" && tool_use_id == "a"), "{events:?}");
        let started = task(events.iter().find(|e| matches!(e, Event::Task(_))).unwrap());
        assert_eq!((started.id.as_str(), started.tool_use_id.as_deref(), started.description.as_deref(), started.started_at), ("s1", Some("a"), Some("Read calc"), Some(5)));

        let events = feed(&shared, &[
            json!({"method": "turn/started", "params": {"threadId": "s1", "turn": {"id": "st"}}}),
            json!({"method": "item/started", "params": {"threadId": "s1", "item": {"type": "commandExecution", "id": "c", "command": "ls"}}}),
            json!({"id": 9, "method": "item/commandExecution/requestApproval", "params": {"threadId": "s1", "itemId": "c", "command": "ls"}}),
            json!({"method": "item/started", "params": {"threadId": "other", "item": {"type": "commandExecution", "id": "x", "command": "rm"}}}),
        ]);
        assert!(events.iter().any(|e| matches!(e, Event::ToolUse { parent: Some(p), id, .. } if p == "a" && id == "c")), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, Event::Permission(r) if r.tool_use_id == "c")), "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::ToolUse { id, .. } if id == "x")));
        assert_eq!(sent(&rx), Vec::<Value>::new(), "the approval waits for the user");

        let events = feed(&shared, &[
            json!({"method": "item/completed", "params": {"threadId": "s1", "item": {"type": "agentMessage", "id": "m", "text": "All good"}}}),
            json!({"method": "turn/completed", "params": {"threadId": "s1", "turn": {"id": "st", "status": "completed"}}}),
        ]);
        let done = task(events.last().unwrap());
        assert_eq!((done.state, done.report.as_deref()), (Some(agent_protocol::TaskState::Finished), Some("All good")));
        assert!(!events.iter().any(|e| matches!(e, Event::TurnEnd { .. } | Event::TextDelta { .. })), "{events:?}");
    }

    #[test]
    fn commands_that_outlive_the_turn_are_tasks() {
        let (shared, rx) = shared(MODE_AUTO);
        let item = |method: &str, id: &str, rest: Value| {
            let mut item = json!({"type": "commandExecution", "id": id, "command": "ping", "processId": format!("p-{id}")});
            item.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
            json!({"method": method, "params": {"threadId": "t1", "item": item}})
        };
        let ended = json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "turn1", "status": "completed"}}});
        let exit = |code: i64| json!({"status": if code == 0 { "completed" } else { "failed" }, "exitCode": code});
        let events = feed(&shared, &[item("item/started", "quick", json!({})), item("item/completed", "quick", exit(0)), item("item/started", "a", json!({})), item("item/started", "b", json!({})), ended]);
        let mut left: Vec<_> = events.iter().filter_map(|e| if let Event::Task(t) = e { Some((t.id.as_str(), t.background)) } else { None }).collect();
        left.sort();
        assert_eq!(left, [("a", Some(true)), ("b", Some(true))], "not the one that finished in its turn");
        let _ = session(shared.clone()).stop_task("a");
        assert_eq!(sent(&rx)[0]["params"], json!({"threadId": "t1", "processId": "p-a"}));
        let events = feed(&shared, &[item("item/completed", "a", exit(-1)), item("item/completed", "b", exit(2))]);
        let states: Vec<_> = events.iter().filter_map(|e| if let Event::Task(t) = e { t.state } else { None }).collect();
        assert_eq!(states, [agent_protocol::TaskState::Stopped, agent_protocol::TaskState::Failed]);
    }

    #[test]
    fn command_turn_maps_to_claude_events() {
        let (shared, rx) = shared(MODE_AUTO);
        let events = feed(&shared, &[
            json!({"method": "turn/started", "params": {"threadId": "t1", "turn": {"id": "turn1"}}}),
            json!({"method": "item/started", "params": {"threadId": "t1", "turnId": "turn1", "item": {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "hi"}]}}}),
            json!({"method": "item/agentMessage/delta", "params": {"threadId": "t1", "itemId": "m1", "delta": "Run"}}),
            json!({"method": "item/completed", "params": {"threadId": "t1", "item": {"type": "agentMessage", "id": "m1", "text": "Run"}}}),
            json!({"method": "item/started", "params": {"threadId": "t1", "item": {"type": "commandExecution", "id": "c1", "command": "ls"}}}),
            json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"threadId": "t1", "itemId": "c1", "command": "ls", "reason": "list"}}),
            json!({"method": "item/started", "params": {"threadId": "other", "item": {"type": "commandExecution", "id": "x", "command": "rm"}}}),
        ]);
        assert_eq!(events[0], Event::Init { session_id: "t1".into(), model: "gpt".into(), permission_mode: MODE_AUTO.into() });
        assert_eq!(events[2], Event::User { text: "hi".into(), uuid: "turn1".into() });
        assert_eq!(events[3], Event::TextDelta { parent: None, text: "Run".into() });
        assert_eq!(events[4], Event::ToolUse { parent: None, id: "c1".into(), name: "Shell".into(), input: json!({"command": "ls"}) });
        let Event::Permission(request) = &events[5] else { panic!("{:?}", events[5]) };
        assert_eq!((request.tool_use_id.as_str(), request.description.as_str()), ("c1", "list"));
        assert_eq!(events.len(), 6, "other threads and already streamed full text are not sent again");
        session(shared.clone()).respond(&request.request_id, &Decision::Allow { input: json!({}), remember: request.suggestions.clone() });
        assert_eq!(sent(&rx), [json!({"id": 7, "result": {"decision": "acceptForSession"}})]);
        let events = feed(&shared, &[
            json!({"method": "item/completed", "params": {"threadId": "t1", "item": {"type": "commandExecution", "id": "c1", "status": "completed", "aggregatedOutput": "a\n", "exitCode": 0}}}),
            json!({"method": "item/agentMessage/delta", "params": {"threadId": "t1", "itemId": "m2", "delta": "Done"}}),
            json!({"method": "error", "params": {"threadId": "t1", "willRetry": false, "error": {"message": "402", "additionalDetails": ""}}}),
            json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "turn1", "status": "failed", "error": null}}}),
        ]);
        assert_eq!(events[0], Event::ToolResult { parent: None, tool_use_id: "c1".into(), content: "a\n".into(), is_error: false, original: None });
        assert_eq!(events[1], Event::TextDelta { parent: None, text: "Done".into() }, "tool in between: no separator");
        assert_eq!(events[2], Event::TurnEnd { is_error: true, text: "402".into(), session_id: "t1".into(), cost_usd: 0. });
        assert_eq!(shared.state.lock().unwrap().turn, None);
    }

    #[test]
    fn sending_starts_steers_or_waits() {
        let (shared, rx) = shared(MODE_AUTO);
        let s = session(shared.clone());
        s.send_message("one", &["<ctx/>".into()], &[]);
        let start = sent(&rx);
        assert_eq!(start[0]["method"], "turn/start");
        assert_eq!(start[0]["params"]["input"], json!([text_input("one"), text_input("<ctx/>")]));
        assert!(start[0]["params"].get("sandboxPolicy").is_none(), "mode unchanged: no override");
        // Turn id hasn't arrived yet: the second message is held, then steered in once known.
        s.send_message("two", &[], &[]);
        assert!(sent(&rx).is_empty());
        feed(&shared, &[json!({"id": start[0]["id"], "result": {"turn": {"id": "turn1"}}})]);
        let steer = sent(&rx);
        assert_eq!((steer[0]["method"].as_str(), steer[0]["params"]["expectedTurnId"].as_str()), (Some("turn/steer"), Some("turn1")));
        // Mode changes after the turn finishes: the next turn carries the new policy.
        feed(&shared, &[json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "turn1", "status": "completed"}}})]);
        let _ = s.set_mode(MODE_FULL_ACCESS);
        s.send_message("three", &[], &[]);
        let next = sent(&rx).into_iter().find(|m| m["method"] == "turn/start").unwrap();
        assert_eq!((next["params"]["approvalPolicy"].as_str(), next["params"]["sandboxPolicy"]["type"].as_str()), (Some("never"), Some("dangerFullAccess")));
    }

    #[test]
    fn shell_commands_skills_warnings_and_mcp() {
        let (shared, rx) = shared(MODE_AUTO);
        let s = session(shared.clone());
        // `!command` while idle: runs directly; its card uses the text the user typed.
        s.send_message("!echo hi", &[], &[]);
        let call = sent(&rx);
        assert_eq!((call[0]["method"].as_str(), call[0]["params"]["command"].as_str()), (Some("thread/shellCommand"), Some("echo hi")));
        let events = feed(&shared, &[
            json!({"method": "item/started", "params": {"threadId": "t1", "item": {"type": "commandExecution", "id": "c", "source": "userShell", "command": "powershell -Command 'echo hi'"}}}),
            json!({"method": "item/commandExecution/outputDelta", "params": {"threadId": "t1", "itemId": "c", "delta": "hi"}}),
            json!({"method": "warning", "params": {"threadId": "t1", "message": "at start"}}),
            json!({"method": "turn/started", "params": {"threadId": "t1", "turn": {"id": "turn1"}}}),
            json!({"method": "warning", "params": {"threadId": "t1", "message": "old config"}}),
            json!({"method": "warning", "params": {"threadId": "t1", "message": "old config"}}),
            json!({"method": "account/login/completed", "params": {"success": false, "error": "denied"}}),
        ]);
        assert_eq!(events[0], Event::ToolUse { parent: None, id: "c".into(), name: "Shell".into(), input: json!({"command": "echo hi"}) });
        assert_eq!(events[1], Event::Other(json!({"type": "tool_output", "id": "c", "text": "hi"})));
        let notices: Vec<&Event> = events.iter().filter(|e| matches!(e, Event::Other(v) if v["type"] == "notice")).collect();
        assert_eq!(notices, [&notice("old config", false), &notice("Could not sign in to Codex: denied", true)], "skipped before the turn, duplicates only once");
        feed(&shared, &[json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "turn1", "status": "completed"}}})]);
        sent(&rx);
        // `/skill ...` carries the skill input in front of its text.
        shared.state.lock().unwrap().skills.insert("review-pr".into(), "C:/s/SKILL.md".into());
        s.send_message("/review-pr 12", &[], &[]);
        let start = sent(&rx).into_iter().find(|m| m["method"] == "turn/start").unwrap();
        assert_eq!(start["params"]["input"][0], json!({"type": "skill", "name": "review-pr", "path": "C:/s/SKILL.md"}));
        assert_eq!(start["params"]["input"][1], text_input("/review-pr 12"));
        // While working, `!...` is sent as a regular message (steered into the turn).
        s.send_message("!ls", &[], &[]);
        assert!(sent(&rx).iter().all(|m| m["method"] != "thread/shellCommand"));
        let listed = skill_list(&json!({"data": [{"skills": [
            {"name": "a", "description": "Long\nmore", "path": "p", "enabled": true},
            {"name": "off", "description": "", "path": "q", "enabled": false},
        ]}]}));
        assert_eq!(listed, [("a".to_string(), "Long".to_string(), "p".to_string())]);
        let mcp = mcp_status(&json!({"data": [
            {"name": "mem", "runtimeStatus": null, "authStatus": "unsupported", "tools": {"a": {}, "b": {}}},
            {"name": "web", "runtimeStatus": null, "authStatus": "notLoggedIn", "tools": {}},
        ]}));
        assert_eq!(mcp["mcpServers"][0]["status"], "connected");
        assert_eq!(mcp["mcpServers"][0]["tools"].as_array().map(Vec::len), Some(2));
        assert_eq!(mcp["mcpServers"][1]["status"], "needs-auth");
    }

    #[test]
    fn newest_thread_request_wins_and_tasks_are_not_steered() {
        let (shared, rx) = shared(MODE_AUTO);
        shared.state.lock().unwrap().thread = None;
        let s = session(shared.clone());
        let _ = s.open_thread(Some("old".into()), "", None, None);
        let _ = s.open_thread(None, MODE_AUTO, Some("gpt-x".into()), None);
        let opens = sent(&rx);
        assert_eq!((&opens[0]["params"]["model"], &opens[1]["params"]["model"]), (&Value::Null, &json!("gpt-x")), "a resumed thread keeps its own model");
        assert_eq!((opens[0]["method"].as_str(), opens[1]["method"].as_str()), (Some("thread/resume"), Some("thread/start")));
        // Resume answer arrives after a new thread was requested: dropped.
        feed(&shared, &[json!({"id": opens[1]["id"], "result": {"thread": {"id": "new"}}}), json!({"id": opens[0]["id"], "result": {"thread": {"id": "old"}}})]);
        assert_eq!(s.thread_id().as_deref(), Some("new"));
        assert!(sent(&rx).iter().any(|m| m["method"] == "thread/unsubscribe" && m["params"]["threadId"] == "old"));
        // Messages while compact runs are held, then sent as a new turn afterwards.
        let _ = s.compact();
        feed(&shared, &[json!({"method": "turn/started", "params": {"threadId": "new", "turn": {"id": "c"}}})]);
        sent(&rx);
        s.send_message("hello", &[], &[]);
        assert!(sent(&rx).is_empty(), "not steered into compact");
        feed(&shared, &[json!({"method": "turn/completed", "params": {"threadId": "new", "turn": {"id": "c", "status": "completed"}}})]);
        assert!(sent(&rx).iter().any(|m| m["method"] == "turn/start" && m["params"]["input"][0] == text_input("hello")));
        // The resumed thread's history ends with a done marker (the view stops showing the skeleton).
        shared.load_history("new", Value::Null);
        let list = sent(&rx).into_iter().find(|m| m["method"] == "thread/turns/list").unwrap();
        let turn = |text: &str| json!([{"id": text, "items": [{"type": "agentMessage", "id": text, "text": text}]}]);
        let mut events = feed(&shared, &[json!({"id": list["id"], "result": {"data": turn("one"), "nextCursor": "2"}})]);
        assert!(!events.is_empty() && !events.contains(&Event::Other(json!({"type": "history_loaded"}))), "{events:?}");
        let next = sent(&rx).into_iter().find(|m| m["method"] == "thread/turns/list").unwrap();
        assert_eq!(next["params"]["cursor"], "2");
        events = feed(&shared, &[json!({"id": next["id"], "result": {"data": turn("two"), "nextCursor": null}})]);
        assert!(format!("{events:?}").contains("two"));
        assert_eq!(events.last(), Some(&Event::Other(json!({"type": "history_loaded"}))));
    }

    #[test]
    fn file_changes_questions_and_plans() {
        let (shared, rx) = shared(MODE_PLAN);
        let change = |p: &str| json!({"path": p, "kind": {"type": "add"}, "diff": "x"});
        let events = feed(&shared, &[
            json!({"method": "item/started", "params": {"threadId": "t1", "item": {"type": "fileChange", "id": "f1", "changes": [change("D:/proj/a"), change("D:/proj/b")]}}}),
            json!({"id": "r1", "method": "item/fileChange/requestApproval", "params": {"threadId": "t1", "itemId": "f1"}}),
            json!({"method": "item/completed", "params": {"threadId": "t1", "item": {"type": "fileChange", "id": "f1", "status": "completed", "changes": []}}}),
        ]);
        let names: Vec<_> = events.iter().map(|e| match e {
            Event::ToolUse { name, parent, .. } => format!("use {name} {parent:?}"),
            Event::Permission(p) => format!("ask {}", p.tool_name),
            Event::ToolResult { tool_use_id, original, .. } => format!("result {tool_use_id} {original:?}"),
            e => format!("{e:?}"),
        }).collect();
        assert_eq!(names, [
            "use Patch None", "use Write Some(\"f1\")", "use Write Some(\"f1\")", "ask Patch",
            "result f1/0 Some(\"\")", "result f1/1 Some(\"\")", "result f1 None",
        ]);
        let events = feed(&shared, &[
            json!({"id": 9, "method": "item/tool/requestUserInput", "params": {"threadId": "t1", "itemId": "q", "questions": [{"id": "lang", "header": "Lang", "question": "Which?", "options": [{"label": "Rust", "description": ""}]}]}}),
            json!({"method": "item/completed", "params": {"threadId": "t1", "item": {"type": "plan", "id": "p1", "text": "1. do"}}}),
        ]);
        let Event::Permission(ask) = &events[0] else { panic!() };
        assert_eq!(ask.tool_name, "AskUserQuestion");
        let s = session(shared.clone());
        let mut answered = ask.input.clone();
        answered["answers"] = json!({"Which?": "Rust"});
        s.respond(&ask.request_id, &Decision::Allow { input: answered, remember: Vec::new() });
        assert_eq!(sent(&rx).last().unwrap(), &json!({"id": 9, "result": {"answers": {"lang": {"answers": ["Rust"]}}}}));
        // Plan approved: the mode changes and the turn "Implement the plan." starts.
        let Event::Permission(plan) = &events[2] else { panic!("{:?}", events) };
        s.respond(&plan.request_id, &Decision::Allow { input: plan.input.clone(), remember: vec![json!({"type": "setMode", "mode": MODE_AUTO})] });
        let turn = sent(&rx).into_iter().find(|m| m["method"] == "turn/start").unwrap();
        assert_eq!(turn["params"]["input"], json!([text_input(IMPLEMENT_PLAN)]));
        assert_eq!(turn["params"]["collaborationMode"]["mode"], "default", "leaving plan");
    }

    #[test]
    fn new_thread_reuses_the_process_and_drops_the_old_one() {
        let (shared, rx) = shared(MODE_AUTO);
        feed(&shared, &[json!({"method": "turn/started", "params": {"threadId": "t1", "turn": {"id": "turn1"}}})]);
        let _ = session(shared.clone()).open_thread(None, MODE_AUTO, None, None);
        let methods: Vec<String> = sent(&rx).iter().map(|m| m["method"].as_str().unwrap_or_default().to_string()).collect();
        assert_eq!(methods, ["turn/interrupt", "thread/unsubscribe", "thread/start"]);
        let late = json!({"method": "item/agentMessage/delta", "params": {"threadId": "t1", "itemId": "m", "delta": "old"}});
        assert!(feed(&shared, &[late]).is_empty(), "old thread events ignored");
        let fresh = json!({"method": "item/agentMessage/delta", "params": {"threadId": "t2", "itemId": "m", "delta": "new"}});
        assert_eq!(feed(&shared, &[fresh]).len(), 1, "new thread (before its id is known) forwarded");
    }

    #[test]
    fn editor_tool_calls_are_answered() {
        let (shared, rx) = shared(MODE_AUTO);
        let events = feed(&shared, &[json!({"id": 3, "method": "item/tool/call", "params": {"threadId": "t1", "callId": "c", "tool": "getDiagnostics", "arguments": {}}})]);
        let Event::ToolCall(call) = &events[0] else { panic!() };
        assert_eq!(call.name, "getDiagnostics");
        session(shared).answer(call, Ok("none".into()));
        assert_eq!(sent(&rx), [json!({"id": 3, "result": tool_reply("none", true)})]);
    }

    /// Real CLI: `initialize`, an ephemeral thread, the model list. Doesn't run turns
    /// (needs quota). `cargo test -p codex -- --ignored`.
    #[test]
    #[ignore]
    fn live_app_server() {
        let dir = std::env::temp_dir();
        // Cheapest model so the turn test doesn't eat quota.
        let options = Options { cwd: dir.clone(), model: Some("gpt-6-luna".into()), effort: Some("low".into()), ..Default::default() };
        let (tx, rx) = mpsc::channel();
        let (session, init) = Session::spawn("codex", &options, move |e| drop(tx.send(e))).expect("codex on PATH");
        let init = futures::executor::block_on(init).expect("initialize");
        assert!(!agent_protocol::ModelInfo::list(&init).is_empty(), "{init}");
        assert!(session.thread_id().is_some());
        let mcp = futures::executor::block_on(session.mcp_status()).expect("mcpServerStatus/list");
        assert!(mcp["mcpServers"].is_array(), "{mcp}");
        let skills = futures::executor::block_on(session.skills_dialog()).expect("skills/list");
        assert!(skills["skills"].is_array(), "{skills}");
        // Wait until the turn finishes; return all its events.
        let turn = || {
            let mut events = Vec::new();
            while let Ok(e) = rx.recv_timeout(Duration::from_secs(90)) {
                let done = matches!(e, Event::TurnEnd { .. });
                events.push(e);
                if done {
                    break;
                }
            }
            events
        };
        session.send_message("!echo tubruk-live", &[], &[]);
        let events = turn();
        assert!(events.iter().any(|e| matches!(e, Event::ToolUse { input, .. } if input["command"] == "echo tubruk-live")), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, Event::Other(v) if v["type"] == "tool_output" && v["text"].as_str().is_some_and(|t| t.contains("tubruk-live")))), "{events:?}");
        session.send_message("Reply with exactly: OK", &[], &[]);
        let events = turn();
        let reply: String = events.iter().filter_map(|e| if let Event::TextDelta { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert!(matches!(events.last(), Some(Event::TurnEnd { is_error: false, .. })), "{events:?}");
        assert!(reply.contains("OK"), "{reply:?}");
        // This session is opened again right after the new process started (before its initial thread is ready).
        let id = session.thread_id().expect("thread");
        let unread = |s: &Session| futures::executor::block_on(s.list_sessions()).unwrap().into_iter().find(|t| t.id == id).unwrap().unread;
        assert!(unread(&session), "nobody saw the answer");
        session.mark_read(&id);
        let read = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !unread(&session)
        });
        assert!(read, "marked as read");
        // A thread may only be held by one process.
        drop(session);
        let (again, init) = Session::spawn("codex", &Options { cwd: dir.clone(), ..Default::default() }, |_| {}).expect("codex on PATH");
        let resumed = again.open_thread(Some(id.clone()), "", None, None);
        futures::executor::block_on(init).expect("initialize");
        futures::executor::block_on(resumed).expect("thread/resume");
        assert_eq!(again.thread_id(), Some(id.clone()), "the requested session wins over the initial thread");
        // `again` was started without a model or effort.
        assert_eq!(again.shared.state.lock().unwrap().model, "gpt-6-luna", "goes on with its own model");
        assert_eq!(futures::executor::block_on(again.effort()).unwrap().as_deref(), Some("low"));
        assert_eq!(again.shared.state.lock().unwrap().mode, MODE_AUTO, "and permissions");
        drop(again);
        // Connection without a thread for the sessions side bar.
        let options = Options { cwd: dir, detached: true, ..Default::default() };
        let (tx, preview) = mpsc::channel();
        let (client, init) = Session::spawn("codex", &options, move |e| drop(tx.send(e))).expect("codex on PATH");
        futures::executor::block_on(init).expect("initialize");
        assert!(client.thread_id().is_none());
        futures::executor::block_on(client.list_threads(ThreadList { archived: true, ..Default::default() })).expect("thread/list archived");
        // Read without resuming it.
        client.preview(&id);
        let loaded = Event::Other(json!({"type": "history_loaded"}));
        let events: Vec<_> = std::iter::from_fn(|| preview.recv_timeout(Duration::from_secs(20)).ok()).take_while(|e| *e != loaded).collect();
        assert!(events.iter().any(|e| matches!(e, Event::User { text, .. } if text.contains("Reply with exactly"))), "{events:?}");
        futures::executor::block_on(client.rename(&id, "Tubruk live test")).expect("thread/name/set");
        let list = |all: bool| futures::executor::block_on(client.list_threads(ThreadList { everywhere: all, by_creation: all, ..Default::default() })).unwrap();
        assert!(list(false).iter().any(|t| t.id == id && t.title == "Tubruk live test"));
        assert!(list(true).len() > list(false).len());
        futures::executor::block_on(client.delete(&id)).expect("thread/delete");
    }
}
