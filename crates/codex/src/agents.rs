//! Subagents: each one is its own thread in the same process. Their tool calls, approvals, and state are
//! shown under the tool call that started them; the other notifications of those threads are not needed.
//! Commands that outlive their turn (Codex stops waiting for long ones by itself; the protocol has no way to
//! ask for it) are tasks too.

use std::cell::RefCell;
use std::sync::{Arc, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_protocol::{Event, TaskKind, TaskState, TaskUpdate};
use anyhow::{Result, anyhow};
use futures::FutureExt;
use futures::future::{BoxFuture, ready};
use serde_json::{Value, json};

use crate::{Options, Session, Shared};

#[derive(Default)]
pub(crate) struct SubAgent {
    /// Tool call it is shown under.
    tool: String,
    turn: Option<String>,
    /// Its last message: the final answer once its turn ends.
    report: Option<String>,
    steps: u64,
}

/// A running command of the main conversation.
#[derive(Default)]
pub(crate) struct Command {
    process: String,
    started_at: i64,
    /// Announced as a task: its turn ended before it did.
    background: bool,
    stopped: bool,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// `/root/read_calc` → `Read calc`.
fn agent_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path).replace(['_', '-'], " ");
    let mut chars = name.chars();
    chars.next().map_or_else(|| "Agent".into(), |c| c.to_uppercase().chain(chars).collect())
}

/// Tool name and input of a `collabAgentToolCall`.
pub(crate) fn collab_tool(item: &Value) -> (&'static str, Value) {
    let prompt = item["prompt"].as_str().unwrap_or_default();
    match item["tool"].as_str().unwrap_or_default() {
        "spawnAgent" => ("Agent", json!({"description": prompt.lines().next().unwrap_or_default(), "prompt": prompt})),
        "wait" => ("Wait", json!({"description": "Waiting for agents"})),
        "sendInput" | "sendMessage" | "followupTask" => ("SendMessage", json!({"description": prompt})),
        "resumeAgent" => ("ResumeAgent", json!({"description": prompt})),
        "closeAgent" | "interruptAgent" => ("StopAgent", json!({})),
        _ => ("ListAgents", json!({})),
    }
}

/// `event` of agent thread `thread` as seen from the main conversation: below tool `tool`.
fn nested(thread: &str, tool: &str, event: Event) -> Event {
    let parent = Some(tool.to_string());
    match event {
        Event::ToolUse { parent: None, id, name, input } => Event::ToolUse { parent, id, name, input },
        Event::ToolResult { parent: None, tool_use_id, content, is_error, original } => Event::ToolResult { parent, tool_use_id, content, is_error, original },
        Event::Task(mut t) if t.id != thread => {
            t.parent.get_or_insert_with(|| thread.to_string());
            Event::Task(t)
        }
        e => e,
    }
}

impl Shared {
    /// Keep track of commands: `item` of the main conversation started or ended.
    pub(crate) fn command_changed(&self, item: &Value, started: bool, on_event: &dyn Fn(Event)) {
        if item["type"] != "commandExecution" {
            return;
        }
        let id = item["id"].as_str().unwrap_or_default().to_string();
        let mut st = self.state.lock().unwrap();
        if started {
            let process = item["processId"].as_str().unwrap_or_default().to_string();
            st.commands.insert(id, Command { process, started_at: now_ms(), ..Default::default() });
            return;
        }
        let Some(command) = st.commands.remove(&id).filter(|c| c.background) else { return };
        drop(st);
        let state = match item["exitCode"].as_i64() {
            _ if command.stopped => TaskState::Stopped,
            Some(0) => TaskState::Finished,
            _ => TaskState::Failed,
        };
        let error = item["exitCode"].as_i64().filter(|_| state == TaskState::Failed).map(|c| format!("Exit code {c}"));
        on_event(Event::Task(Box::new(TaskUpdate { id, state: Some(state), ended_at: Some(now_ms()), error, ..Default::default() })));
    }

    /// The turn ended: commands still running go on in the background.
    pub(crate) fn commands_left(&self, on_event: &dyn Fn(Event)) {
        let mut left = Vec::new();
        for (id, c) in self.state.lock().unwrap().commands.iter_mut().filter(|(_, c)| !c.background) {
            c.background = true;
            left.push((id.clone(), c.started_at));
        }
        for (id, started_at) in left {
            on_event(Event::Task(Box::new(TaskUpdate { id: id.clone(), tool_use_id: Some(id), kind: Some(TaskKind::Shell), background: Some(true), started_at: Some(started_at), ..Default::default() })));
        }
    }

    /// Tool call of the subagent running in `thread`.
    pub(crate) fn agent_tool(&self, thread: &str) -> Option<String> {
        self.state.lock().unwrap().agents.get(thread).map(|a| a.tool.clone())
    }

    /// `item` (from the thread that owns the agent) started agent `thread`.
    pub(crate) fn agent_spawned(&self, thread: &str, item: &Value, description: String, on_event: &dyn Fn(Event)) {
        let tool = item["id"].as_str().unwrap_or_default().to_string();
        self.state.lock().unwrap().agents.entry(thread.to_string()).or_insert_with(|| SubAgent { tool: tool.clone(), ..Default::default() });
        on_event(Event::Task(Box::new(TaskUpdate {
            id: thread.to_string(),
            tool_use_id: Some(tool),
            kind: Some(TaskKind::Agent),
            description: Some(description).filter(|d| !d.is_empty()),
            model: item["model"].as_str().map(str::to_string),
            prompt: item["prompt"].as_str().filter(|p| !p.is_empty()).map(str::to_string),
            background: Some(true),
            started_at: item["startedAtMs"].as_i64(),
            ..Default::default()
        })));
    }

    /// `subAgentActivity` item: an agent was started, or ended.
    pub(crate) fn agent_activity(&self, item: &Value, on_event: &dyn Fn(Event)) {
        let thread = item["agentThreadId"].as_str().unwrap_or_default();
        let state = match item["kind"].as_str().unwrap_or_default() {
            "started" => {
                let name = agent_name(item["agentPath"].as_str().unwrap_or_default());
                self.show_tool(item["id"].as_str().unwrap_or_default(), None, "Agent", json!({"description": name}), on_event);
                return self.agent_spawned(thread, item, name, on_event);
            }
            "completed" => TaskState::Finished,
            "interrupted" => TaskState::Stopped,
            _ => return,
        };
        on_event(Event::Task(Box::new(TaskUpdate { id: thread.into(), state: Some(state), ended_at: item["startedAtMs"].as_i64(), ..Default::default() })));
    }

    /// Request or notification of agent thread `thread`, with its events placed under `tool`. The
    /// paragraph tracking of the main conversation's text is left alone.
    pub(crate) fn in_agent(&self, thread: &str, tool: &str, on_event: &dyn Fn(Event), run: impl FnOnce(&dyn Fn(Event))) {
        let items = |st: &crate::State| (st.text_item.clone(), st.thinking_item.clone());
        let saved = items(&self.state.lock().unwrap());
        run(&|e| on_event(nested(thread, tool, e)));
        let mut st = self.state.lock().unwrap();
        (st.text_item, st.thinking_item) = saved;
    }

    pub(crate) fn agent_notification(self: &Arc<Self>, thread: &str, method: &str, p: &Value, on_event: &dyn Fn(Event)) {
        let update = |t: TaskUpdate| on_event(Event::Task(Box::new(TaskUpdate { id: thread.to_string(), ..t })));
        let with = |change: &dyn Fn(&mut SubAgent)| {
            if let Some(a) = self.state.lock().unwrap().agents.get_mut(thread) {
                change(a);
            }
        };
        match method {
            "turn/started" => {
                with(&|a| (a.turn, a.report) = (p["turn"]["id"].as_str().map(str::to_string), None));
                update(TaskUpdate { state: Some(TaskState::Working), ..Default::default() });
            }
            "turn/completed" => {
                let report = self.state.lock().unwrap().agents.get_mut(thread).and_then(|a| {
                    a.turn = None;
                    a.report.take()
                });
                let state = match p["turn"]["status"].as_str() {
                    Some("failed") => TaskState::Failed,
                    Some("interrupted") => TaskState::Stopped,
                    _ => TaskState::Finished,
                };
                let error = p["turn"]["error"]["message"].as_str().map(str::to_string);
                update(TaskUpdate { state: Some(state), ended_at: Some(now_ms()), report, error, ..Default::default() });
            }
            "thread/tokenUsage/updated" => update(TaskUpdate { tokens: p["tokenUsage"]["last"]["totalTokens"].as_u64(), ..Default::default() }),
            "item/started" | "item/completed" => match p["item"]["type"].as_str().unwrap_or_default() {
                "agentMessage" if method == "item/completed" => with(&|a| a.report = p["item"]["text"].as_str().map(str::to_string)),
                "agentMessage" | "reasoning" | "userMessage" | "contextCompaction" | "plan" => {}
                _ if method == "item/started" => {
                    self.item_started(&p["item"], "", true, on_event);
                    with(&|a| a.steps += 1);
                    let steps = self.state.lock().unwrap().agents.get(thread).map(|a| a.steps);
                    update(TaskUpdate { tool_uses: steps, ..Default::default() });
                }
                _ => self.item_completed(&p["item"], true, on_event),
            },
            "item/commandExecution/outputDelta" | "item/fileChange/patchUpdated" | "serverRequest/resolved" => self.notification(method, p, on_event),
            _ => {}
        }
    }
}

impl Session {
    /// Stop task `id`: a command left running, or the running turn of a subagent (its thread id).
    pub fn stop_task(&self, id: &str) -> BoxFuture<'static, Result<Value>> {
        let mut st = self.shared.state.lock().unwrap();
        let thread = st.thread.clone();
        let command = st.commands.get_mut(id).map(|c| {
            c.stopped = true;
            c.process.clone()
        });
        let turn = st.agents.get(id).and_then(|a| a.turn.clone());
        drop(st);
        match (command, turn) {
            (Some(process), _) => self.shared.request("thread/backgroundTerminals/terminate", json!({"threadId": thread, "processId": process})),
            (None, Some(turn)) => self.shared.request("turn/interrupt", json!({"threadId": id, "turnId": turn})),
            (None, None) => ready(Err(anyhow!("It is not running anymore"))).boxed(),
        }
    }

    /// Conversation of subagent `thread` without its prompts.
    pub fn agent_transcript(&self, thread: &str) -> BoxFuture<'static, Result<Vec<Event>>> {
        let turns = self.shared.request("thread/turns/list", json!({"threadId": thread, "itemsView": "full", "sortDirection": "asc", "limit": 200}));
        let options = Options { cwd: self.shared.cwd.clone(), ..Default::default() };
        async move { Ok(transcript(&turns.await?, &options)) }.boxed()
    }
}

/// Items are translated by a state of their own: in the live one these tools were already shown.
fn transcript(turns: &Value, options: &Options) -> Vec<Event> {
    let shared = Shared::new(mpsc::channel().0, options);
    let events = RefCell::new(Vec::new());
    let push = |e: Event| {
        if !matches!(e, Event::User { .. }) {
            events.borrow_mut().push(e);
        }
    };
    for item in turns["data"].as_array().into_iter().flatten().flat_map(|t| t["items"].as_array().into_iter().flatten()) {
        shared.item_started(item, "", false, &push);
        shared.item_completed(item, false, &push);
    }
    events.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_agent_path() {
        assert_eq!(agent_name("/root/read_calc"), "Read calc");
        assert_eq!(agent_name(""), "Agent");
        assert_eq!(collab_tool(&json!({"tool": "wait"})).0, "Wait");
        assert_eq!(collab_tool(&json!({"tool": "spawnAgent", "prompt": "Do it\nwell"})).1["description"], "Do it");
    }

    #[test]
    fn transcripts_are_translated_without_the_prompt() {
        let turns = json!({"data": [{"id": "x", "items": [
            {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "go"}]},
            {"type": "commandExecution", "id": "c", "command": "ls", "status": "completed", "aggregatedOutput": "a", "exitCode": 0},
            {"type": "agentMessage", "id": "m", "text": "done"},
        ]}]});
        let events = transcript(&turns, &Options::default());
        assert!(matches!(&events[..], [Event::ToolUse { name, .. }, Event::ToolResult { content, .. }, Event::TextDelta { text, .. }] if name == "Shell" && content == "a" && text == "done"), "{events:?}");
    }
}
