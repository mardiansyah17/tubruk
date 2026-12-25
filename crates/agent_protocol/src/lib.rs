//! Shared language between agent clients (crates `claude`, `codex`, `acp`) and the chat tab (`ui::agent_view`).
//! Each client translates its own process protocol into [`Event`] and the types here, so the UI
//! does not need to know which agent is running. The shapes follow Claude Code because the chat tab
//! was built for Claude first; the `initialize` answer (read by [`ModelInfo::list`] and
//! [`SlashCommand::list`]) is also shaped like the Claude CLI answer.

use std::path::PathBuf;
use std::sync::Arc;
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
    /// Context window fill after the last response (input + cache + output tokens) and the model that answered, of the
    /// main conversation, or of the subagent started by tool call `parent`. Shrinks again after compact.
    Context { parent: Option<String>, model: String, tokens: u64 },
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
    /// `type` (`notice`, `tool_output`, `history_loaded`, `account` from the `codex` crate; `agent_options` = models, commands, and effort changed, `acp`).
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
    pub model: Option<String>,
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
    /// Folder it belongs to.
    pub cwd: Option<PathBuf>,
    /// Git branch it was on.
    pub branch: Option<String>,
    /// First message in lowercase, for a search that also looks there.
    pub first_message: Option<Arc<str>>,
    /// Has an answer nobody looked at yet.
    pub unread: bool,
}

impl SessionInfo {
    pub fn new(id: impl Into<String>, title: impl Into<String>, modified: SystemTime) -> Self {
        Self { id: id.into(), title: title.into(), modified, cwd: None, branch: None, first_message: None, unread: false }
    }
}

/// Which saved sessions to list, seen from a project folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    /// The ones of the folder, or of its Git worktree.
    #[default]
    Project,
    /// Also the ones of the other worktrees of its repository.
    Worktrees,
    /// Every session.
    All,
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

/// `2026-12-05T12:09:59.906603+00:00` (or `Z` suffix) → Unix seconds; fractional seconds dropped.
pub fn parse_iso8601(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(str::parse::<i64>);
    let (year, month, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let (time, zone) = rest.split_at(rest.find(['Z', '+', '-']).unwrap_or(rest.len()));
    let mut t = time.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let minute: i64 = t.next()?.parse().ok()?;
    let second: i64 = t.next().unwrap_or("0").split('.').next()?.parse().ok()?;
    let offset = match zone {
        "" | "Z" => 0,
        _ => {
            let digits = zone[1..].replace(':', "");
            let minutes = digits.get(..2)?.parse::<i64>().ok()? * 60 + digits.get(2..4).unwrap_or("0").parse::<i64>().ok()?;
            if zone.starts_with('-') { -minutes } else { minutes }
        }
    };
    // Number of days since 1970-01-01 (days_from_civil algorithm, proleptic Gregorian calendar).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset * 60)
}

/// Unix seconds → `2026-12-05T12:09:59Z`, the reverse of [`parse_iso8601`].
pub fn format_iso8601(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // civil_from_days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

/// `text` without `<ide_x>...</ide_x>` blocks; a truncated block (short preview) is dropped to the end.
pub fn without_ide_blocks(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<ide_") {
        out.push_str(&rest[..start]);
        let tag = rest[start + 1..].split(['>', ' ']).next().unwrap_or_default();
        let close = format!("</{tag}>");
        rest = match rest[start..].find(&close) {
            Some(end) => &rest[start + end + close.len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn iso8601_to_unix() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2026-12-05T12:10:00.906603+00:00"), Some(1_796_472_600));
        assert_eq!(parse_iso8601("2026-12-05T19:10:00+07:00"), Some(1_796_472_600));
        assert_eq!(parse_iso8601("2024-02-29T00:00:00-0130"), Some(1_709_170_200));
        assert_eq!(parse_iso8601("tomorrow"), None);
        assert_eq!(format_iso8601(1_796_472_600), "2026-12-05T12:10:00Z");
        for t in [0, 951_782_399, 951_782_400, 1_709_170_200, 1_735_689_599] {
            assert_eq!(parse_iso8601(&format_iso8601(t)), Some(t));
        }
    }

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
