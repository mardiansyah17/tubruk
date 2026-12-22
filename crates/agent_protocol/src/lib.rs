//! Shared language between agent clients (crates `claude`, `codex`) and the chat tab (`ui::agent_view`).
//! Each client translates its own process protocol into [`Event`] and the types here, so the UI
//! does not need to know which agent is running. The shapes follow Claude Code because the chat tab
//! was built for Claude first; the `initialize` answer (read by [`ModelInfo::list`] and
//! [`SlashCommand::list`]) is also shaped like the Claude CLI answer.

use std::time::SystemTime;

use serde_json::Value;

/// Tools the editor provides to agents. They all only read editor state, so their permission
/// is answered automatically.
#[derive(Clone, Debug, PartialEq)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub input_schema: Value,
}

/// A call of an [`McpTool`] by an agent; answered via the agent session that sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    /// Request id in the agent protocol.
    pub request_id: String,
    /// JSON-RPC id of the MCP message (Claude); `Null` for agents that don't use it.
    pub rpc_id: Value,
    pub name: String,
    pub arguments: Value,
}

/// Events from a session, in order of arrival. `parent` = id of the `Task` tool if the event
/// belongs to a subagent, `None` for the main conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Init { session_id: String, model: String, permission_mode: String },
    /// User message: echo of a sent message or contents of an old session's history. `text` without context blocks;
    /// `uuid` = rewind point (Claude).
    User { text: String, uuid: String },
    /// The agent calls an [`McpTool`] tool.
    ToolCall(ToolCall),
    /// Agent status (`requesting`, `compacting`, ...); `None` when idle again.
    Status(Option<String>),
    /// Permission mode changed on the agent side (e.g. after a plan is approved).
    PermissionMode(String),
    TextDelta { parent: Option<String>, text: String },
    ThinkingDelta { parent: Option<String>, text: String },
    /// A tool call with complete input (arrives after its block finished streaming).
    ToolUse { parent: Option<String>, id: String, name: String, input: Value },
    /// `original` = file contents before being changed by Edit/Write (`""` for new files), for the diff.
    ToolResult { parent: Option<String>, tool_use_id: String, content: String, is_error: bool, original: Option<String> },
    /// The agent is waiting for a permission decision.
    Permission(PermissionRequest),
    /// Permission request cancelled by the agent (e.g. after an interrupt); close its dialog.
    PermissionCancelled { request_id: String },
    RateLimit(Usage),
    /// Main conversation context window fill after the last response (input + cache +
    /// output tokens) and the model that answered. Shrinks again after compact.
    Context { model: String, tokens: u64 },
    /// Conversation compacted; `pre`/`post` = context fill before and after (tokens), if known.
    Compacted { pre: Option<u64>, post: Option<u64> },
    /// Model context window size, for the [`Event::Context`] percentage.
    ContextWindow { model: String, size: u64 },
    /// One turn finished; `text` = final answer or error message.
    TurnEnd { is_error: bool, text: String, session_id: String, cost_usd: f64 },
    /// News about one task (subagent, background command, workflow), merged into what is known.
    Task(Box<TaskUpdate>),
    /// All tasks running in the background right now; background tasks not listed have ended.
    TasksRunning(Vec<TaskUpdate>),
    /// Other messages: an unknown type (newer CLI version), or extra events tagged with
    /// `type` (`notice`, `tool_output`, `history_loaded`, `account` from the `codex` crate).
    Other(Value),
    /// Process stopped; `stderr` = tail of its error output (reason for failing to start, etc.).
    Exited { stderr: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskKind {
    Agent,
    Shell,
    Workflow,
    /// Anything else the agent runs in the background (monitors, ...).
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Working,
    Finished,
    Failed,
    Stopped,
}

/// A task run next to the main conversation, or news about it: `None` = not mentioned. Updates of the
/// same `id` are combined with [`TaskUpdate::merge`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskUpdate {
    pub id: String,
    /// The tool call that started it; `parent` = id of the task (agent) that made that call.
    pub tool_use_id: Option<String>,
    pub parent: Option<String>,
    pub kind: Option<TaskKind>,
    pub description: Option<String>,
    /// Subagent type (`general-purpose`, `Explore`).
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub background: Option<bool>,
    pub state: Option<TaskState>,
    /// Unix ms.
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// What it is doing now (`Reading calc.py`).
    pub activity: Option<String>,
    pub tokens: Option<u64>,
    pub tool_uses: Option<u64>,
    pub duration_ms: Option<u64>,
    /// Final answer of an agent (markdown).
    pub report: Option<String>,
    pub error: Option<String>,
    /// File with the output of a background command.
    pub output_file: Option<String>,
    /// Agents of a workflow, in order.
    pub steps: Option<Vec<WorkflowStep>>,
}

/// One agent of a workflow.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowStep {
    /// Agent id for its transcript; `None` while queued.
    pub id: Option<String>,
    pub label: String,
    /// Title of the phase it belongs to.
    pub phase: String,
    /// `None` = queued.
    pub state: Option<TaskState>,
    pub tokens: Option<u64>,
    pub tool_uses: Option<u64>,
    pub duration_ms: Option<u64>,
}

impl TaskUpdate {
    pub fn is_working(&self) -> bool {
        matches!(self.state, None | Some(TaskState::Working))
    }

    /// Take over everything `new` mentions. The first tool call stays the owner; an agent that ended and
    /// starts working again (woken by a message) loses its old result.
    pub fn merge(&mut self, new: TaskUpdate) {
        if new.state == Some(TaskState::Working) && !self.is_working() {
            (self.ended_at, self.duration_ms, self.report, self.error, self.activity) = (None, None, None, None, None);
        }
        macro_rules! take {
            ($($field:ident),*) => { $(if new.$field.is_some() { self.$field = new.$field; })* };
        }
        macro_rules! keep {
            ($($field:ident),*) => { $(if self.$field.is_none() { self.$field = new.$field; })* };
        }
        take!(model, background, state, ended_at, activity, tokens, tool_uses, duration_ms, report, error, output_file, steps);
        keep!(tool_use_id, parent, kind, description, agent_type, prompt, started_at);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub tool_use_id: String,
    pub input: Value,
    /// Summary from the agent (e.g. file name or command).
    pub description: String,
    /// Raw rule for "don't ask again"; sent back via [`Decision::Allow::remember`].
    pub suggestions: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// `input` is usually the original input; may be changed (e.g. the user edits the edit contents).
    Allow { input: Value, remember: Vec<Value> },
    /// `message` is forwarded to the agent as the reason for denial.
    Deny { message: String },
}

/// Subscription quota usage.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// 0..=100.
    pub percent: f64,
    /// Unix seconds (UTC).
    pub resets_at: i64,
}

/// Percent used at Unix second `now`: 0 if its reset time has passed (old data
/// not re-read yet, but the window is surely empty by now).
fn percent_at(percent: f64, resets_at: Option<i64>, now: i64) -> f64 {
    if resets_at.is_some_and(|at| at <= now) { 0.0 } else { percent }
}

impl Window {
    pub fn percent_at(&self, now: i64) -> f64 {
        percent_at(self.percent, Some(self.resets_at), now)
    }
}

/// One usage limit: 5-hour session, weekly, or weekly for one model.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    /// `session`, `weekly_all`, `weekly_scoped`, ...
    pub kind: String,
    /// Model name for per-model limits (`Fable`).
    pub model: Option<String>,
    /// 0..=100.
    pub percent: f64,
    /// Unix seconds (UTC).
    pub resets_at: Option<i64>,
}

impl Limit {
    /// Percent used at `now` (0 if already reset).
    pub fn percent_at(&self, now: i64) -> f64 {
        percent_at(self.percent, self.resets_at, now)
    }

    /// Reset time has passed: the data is stale and needs re-reading.
    pub fn is_stale(&self, now: i64) -> bool {
        self.resets_at.is_some_and(|at| at <= now)
    }
}

/// Selectable model, from the `initialize` answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    /// Value for switching models: alias (`default`, `opus`) or full id.
    pub value: String,
    /// Actual model id (`claude-opus-5-5`).
    pub resolved: String,
    pub display_name: String,
    pub description: String,
    /// Supported effort levels (`low` .. `max`), lowest first; empty = no effort.
    pub effort_levels: Vec<String>,
}

impl ModelInfo {
    pub fn list(init: &Value) -> Vec<Self> {
        let text = |m: &Value, key: &str| m[key].as_str().unwrap_or_default().to_string();
        init["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let value = m["value"].as_str()?.to_string();
                let resolved = m["resolvedModel"].as_str().map_or_else(|| value.clone(), str::to_string);
                let effort_levels = m["supportedEffortLevels"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                Some(Self { value, resolved, display_name: text(m, "displayName"), description: text(m, "description"), effort_levels })
            })
            .collect()
    }
}

/// Slash command (built-in, skill, or custom command) from the `initialize` answer.
#[derive(Clone, Debug, PartialEq)]
pub struct SlashCommand {
    /// Without the leading `/`.
    pub name: String,
    pub description: String,
    /// Argument hint (`<file>`), empty if none.
    pub argument_hint: String,
}

impl SlashCommand {
    pub fn list(init: &Value) -> Vec<Self> {
        init["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                Some(Self {
                    name: c["name"].as_str()?.to_string(),
                    description: c["description"].as_str().unwrap_or_default().to_string(),
                    argument_hint: c["argumentHint"].as_str().unwrap_or_default().to_string(),
                })
            })
            .collect()
    }
}

/// One saved session.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub modified: SystemTime,
}

/// Standard Base64 (with `=`), for attached images.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_resets_to_zero_once_reset_time_passes() {
        let limit = Limit { kind: "session".into(), model: None, percent: 91.0, resets_at: Some(1000) };
        assert_eq!(limit.percent_at(999), 91.0);
        assert!(!limit.is_stale(999));
        assert_eq!(limit.percent_at(1000), 0.0, "exactly at reset time");
        assert!(limit.is_stale(1001));
        let window = Window { percent: 29.0, resets_at: 500 };
        assert_eq!(window.percent_at(400), 29.0);
        assert_eq!(window.percent_at(600), 0.0);
        let no_reset = Limit { resets_at: None, ..limit };
        assert_eq!(no_reset.percent_at(i64::MAX), 91.0);
    }

    #[test]
    fn models_from_initialize() {
        let init = json!({"models": [
            {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)", "description": "Opus",
             "supportedEffortLevels": ["low", "high"]},
            {"value": "claude-opus-4-8", "displayName": "Opus 4.8"},
            {"displayName": "no value"},
        ]});
        let models = ModelInfo::list(&init);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].resolved, "claude-opus-5-5");
        assert_eq!((models[1].resolved.as_str(), models[1].description.as_str()), ("claude-opus-4-8", ""));
        assert_eq!(models[0].effort_levels, ["low", "high"]);
        assert!(models[1].effort_levels.is_empty());
        assert!(ModelInfo::list(&json!({})).is_empty());
    }

    #[test]
    fn commands_from_initialize() {
        let init = json!({"commands": [
            {"name": "compact", "description": "Clear history but keep a summary", "argumentHint": "<instructions>"},
            {"name": "review"},
            {"description": "no name"},
        ]});
        let commands = SlashCommand::list(&init);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].argument_hint, "<instructions>");
        assert_eq!((commands[1].name.as_str(), commands[1].description.as_str()), ("review", ""));
    }

    #[test]
    fn base64_matches_rfc4648() {
        for (input, encoded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(input.as_bytes()), encoded);
        }
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }

    #[test]
    fn task_updates_merge() {
        let mut task = TaskUpdate { id: "a".into(), tool_use_id: Some("t1".into()), description: Some("Read".into()), started_at: Some(1), ..Default::default() };
        assert!(task.is_working(), "just announced");
        task.merge(TaskUpdate { id: "a".into(), activity: Some("Reading".into()), tokens: Some(5), ..Default::default() });
        task.merge(TaskUpdate { id: "a".into(), state: Some(TaskState::Finished), ended_at: Some(9), report: Some("ok".into()), description: Some("other".into()), ..Default::default() });
        assert!(!task.is_working());
        assert_eq!((task.description.as_deref(), task.tokens, task.report.as_deref()), (Some("Read"), Some(5), Some("ok")));
        // Woken by a message: works again, still owned by its first tool call.
        task.merge(TaskUpdate { id: "a".into(), tool_use_id: Some("t2".into()), state: Some(TaskState::Working), ..Default::default() });
        assert!(task.is_working() && task.report.is_none() && task.ended_at.is_none());
        assert_eq!(task.tool_use_id.as_deref(), Some("t1"));
    }
}
