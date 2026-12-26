//! Tasks running next to the main conversation (subagents, background commands, workflows): what is known
//! about them, the pill in the composer, and the dialog behind it, like the VS Code extension's "Agent map":
//! a tree of agents, each opening its details (state, report, prompt, steps, output, stop button).

use agent_protocol::{Event, TaskKind, TaskState, TaskUpdate, WorkflowStep};
use anyhow::Result;
use futures::FutureExt;
use futures::future::{BoxFuture, ready};

use super::*;

/// Newest transcript entries shown before "Show earlier steps".
const SHOWN_STEPS: usize = 40;
/// Finished agents from before the last prompt are folded from this many on.
const FOLD_EARLIER: usize = 3;
/// Panel width from which the map grows to the right; below it, it is an indented list.
const WIDE_MAP: f32 = 720.;
/// Panel width below which buttons on cards and the pill are shortened (side bar).
const NARROW: f32 = 520.;
/// Lines of a background command's output in its details.
const OUTPUT_LINES: usize = 200;
/// Only the end of an output file is read (bytes).
const OUTPUT_TAIL: u64 = 64 * 1024;
const NODE_WIDTH: f32 = 236.;
/// A title and two lines below it.
const NODE_HEIGHT: f32 = 68.;
/// Length of a connector between the levels of the map.
const LINK: f32 = 16.;

/// The task dialog: the map, or the details of one task.
#[derive(Default)]
pub(super) struct TaskPanel {
    /// Task, or agent of a workflow, whose details are shown; `None` = the map.
    selected: Option<String>,
    /// Opened from its card in the chat: Esc closes the dialog instead of going back to the map.
    direct: bool,
    /// Steps of the selected agent, and the size of the transcript they were read from.
    entries: Vec<Entry>,
    known: u64,
    output: Option<String>,
    /// The steps or output could not be read / the task could not be stopped.
    unread: Option<String>,
    failed: Option<String>,
    /// Loaded once after the task ended: nothing more will come.
    settled: bool,
    stopping: bool,
    all_steps: bool,
    prompt_open: bool,
    /// Show the folded finished agents.
    earlier: bool,
    /// Report as text and parsed.
    report: (String, Vec<Md>),
    scroll: ScrollHandle,
    /// The output keeps showing its end, unless the user scrolled up; its length when last shown.
    output_scroll: ScrollHandle,
    output_len: usize,
    _poll: Option<Task<()>>,
}

/// Whether the end was in view at the last frame (also before the first one).
fn at_end(scroll: &ScrollHandle) -> bool {
    scroll.max_offset().y + scroll.offset().y < px(4.)
}

/// What the details of a task are read from.
enum Loaded {
    Steps(Option<(u64, Vec<Event>)>),
    Output(String),
}

/// A card on the map.
struct Node<'a> {
    task: std::borrow::Cow<'a, TaskUpdate>,
    /// Waiting for a free slot of its workflow.
    queued: bool,
    children: Vec<Node<'a>>,
}

pub(super) fn is_agent(name: &str) -> bool {
    matches!(name, "Agent" | "Task")
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Commands the agent simply waits for are ordinary tool calls, not tasks to follow.
fn listed(t: &TaskUpdate) -> bool {
    !(t.kind == Some(TaskKind::Shell) && t.background != Some(true))
}

fn in_background(t: &TaskUpdate) -> bool {
    t.background == Some(true)
}

/// Label and tooltip of the composer pill, and whether something runs. As in the VS Code extension a number means
/// "running now": agents first, otherwise commands and workflows. Afterwards only a session that had agents keeps
/// the pill (without a number); the output of ended commands is reached from their cards.
fn pill_words(tasks: &[TaskUpdate], now: i64) -> Option<(String, String, bool)> {
    let count = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let working: Vec<&TaskUpdate> = tasks.iter().filter(|t| listed(t) && t.is_working()).collect();
    let agents = working.iter().filter(|t| t.kind == Some(TaskKind::Agent)).count();
    let words: Vec<String> = [(agents, "agent"), (working.len() - agents, "task")].into_iter().filter(|(n, _)| *n > 0).map(|(n, word)| count(n, word)).collect();
    let Some(first) = words.first() else {
        let had_agents = tasks.iter().any(|t| matches!(t.kind, Some(TaskKind::Agent | TaskKind::Workflow)));
        return had_agents.then(|| ("Agents".into(), "No agents are working".into(), false));
    };
    let time = working.iter().filter_map(|t| t.started_at).min().map(|oldest| format!(" · {}", elapsed_label((now - oldest) / 1000)));
    Some((format!("{first}{}", time.unwrap_or_default()), format!("{} running", words.join(" and ")), true))
}

/// Merge news about a task. News about something never announced (the CLI's own tasks) is dropped.
fn merge(tasks: &mut Vec<TaskUpdate>, update: TaskUpdate, now: i64) {
    match tasks.iter_mut().find(|t| t.id == update.id) {
        Some(t) => t.merge(update),
        None if update.kind.is_some() => tasks.push(TaskUpdate { started_at: update.started_at.or(Some(now)), ..update }),
        None => {}
    }
}

/// Model and context fill of the agent started by tool call `tool`, from its own messages: known before it ends.
/// A message is counted when it starts, so it can be slightly behind the CLI's own count (`task_progress`, which also
/// tells when a compact made the context smaller): the number never goes back here.
pub(super) fn set_context(tasks: &mut [TaskUpdate], tool: &str, model: String, tokens: u64) {
    if let Some(t) = tasks.iter_mut().rev().find(|t| t.kind == Some(TaskKind::Agent) && t.is_working() && t.tool_use_id.as_deref() == Some(tool)) {
        (t.model, t.tokens) = (Some(model), t.tokens.max(Some(tokens)));
    }
}

/// `running` = everything in the background now: other background tasks have ended.
pub(super) fn sync_running(tasks: &mut Vec<TaskUpdate>, running: Vec<TaskUpdate>, now: i64) {
    let ids: Vec<String> = running.iter().map(|t| t.id.clone()).collect();
    running.into_iter().for_each(|t| merge(tasks, t, now));
    stop(tasks, now, |t| in_background(t) && !ids.contains(&t.id));
}

/// Working tasks matching `which` have ended without saying so, along with the agents they were waiting for.
pub(super) fn stop(tasks: &mut [TaskUpdate], now: i64, which: impl Fn(&TaskUpdate) -> bool) {
    let mut stopped: Vec<String> = Vec::new();
    while let Some(t) = tasks.iter_mut().find(|t| t.is_working() && (which(t) || (!in_background(t) && t.parent.as_ref().is_some_and(|p| stopped.contains(p))))) {
        (t.state, t.ended_at) = (Some(TaskState::Stopped), Some(now));
        stopped.push(t.id.clone());
    }
}

fn step_task(step: &WorkflowStep, parent: &str) -> TaskUpdate {
    TaskUpdate {
        id: step.id.clone().unwrap_or_default(),
        parent: Some(parent.to_string()),
        kind: Some(TaskKind::Agent),
        description: Some(step.label.clone()),
        agent_type: Some(step.phase.clone()).filter(|p| !p.is_empty()),
        background: Some(true),
        state: step.state,
        model: step.model.clone(),
        tokens: step.tokens,
        tool_uses: step.tool_uses,
        duration_ms: step.duration_ms,
        ..Default::default()
    }
}

/// Agents and workflows below `parent` (`None` = the main conversation, which also gets tasks whose parent is
/// not known), except the ones in `hidden`.
fn tree<'a>(tasks: &'a [TaskUpdate], parent: Option<&str>, hidden: &[String]) -> Vec<Node<'a>> {
    let below = |t: &TaskUpdate| match (parent, t.parent.as_deref()) {
        (Some(p), own) => own == Some(p) && t.id != p,
        (None, own) => own.is_none_or(|own| !tasks.iter().any(|t| t.id == own)),
    };
    tasks
        .iter()
        .filter(|t| matches!(t.kind, Some(TaskKind::Agent | TaskKind::Workflow)) && below(t) && !hidden.contains(&t.id))
        .map(|t| {
            let steps = t.steps.iter().flatten().map(|s| Node { task: std::borrow::Cow::Owned(step_task(s, &t.id)), queued: s.state.is_none(), children: Vec::new() });
            Node { task: std::borrow::Cow::Borrowed(t), queued: false, children: steps.chain(tree(tasks, Some(&t.id), hidden)).collect() }
        })
        .collect()
}

/// Task `id`, or the workflow agent `id`.
fn find(tasks: &[TaskUpdate], id: &str) -> Option<TaskUpdate> {
    tasks.iter().find(|t| t.id == id).cloned().or_else(|| {
        let step = |t: &TaskUpdate| Some(step_task(t.steps.as_ref()?.iter().find(|s| s.id.as_deref() == Some(id))?, &t.id));
        tasks.iter().find_map(step)
    })
}

/// Running time in ms; it goes on until the task ends.
fn duration(t: &TaskUpdate, now: i64) -> Option<i64> {
    match t.is_working() {
        true => t.started_at.map(|s| now - s),
        false => t.duration_ms.map(|d| d as i64).or(t.ended_at.zip(t.started_at).map(|(end, start)| end - start)),
    }
    .map(|ms| ms.max(0))
}

/// `2 tools`.
fn tool_count(t: &TaskUpdate) -> Option<String> {
    t.tool_uses.filter(|n| *n > 0).map(|n| format!("{n} tool{}", if n == 1 { "" } else { "s" }))
}

/// `33k tokens · 12s`.
fn cost(t: &TaskUpdate, now: Option<i64>) -> impl Iterator<Item = String> {
    let tokens = t.tokens.filter(|n| *n > 0).map(|n| format!("{} tokens", token_count(n)));
    let time = now.and_then(|now| duration(t, now)).map(|ms| elapsed_label(ms / 1000));
    [tokens, time].into_iter().flatten()
}

/// `2 tools · 33k tokens · 12s`.
fn numbers(t: &TaskUpdate, now: Option<i64>) -> Vec<String> {
    tool_count(t).into_iter().chain(cost(t, now)).collect()
}

/// Lines of a card on the agent map below its title. An agent's model and numbers get their own line: behind a long
/// activity they would be cut off.
fn card_lines(t: &TaskUpdate, word: String, model: Option<String>, now: i64) -> Vec<String> {
    let line = |parts: Vec<String>| parts.join(" · ");
    match t.kind {
        Some(TaskKind::Agent | TaskKind::Workflow) => vec![line(model.into_iter().chain(cost(t, Some(now))).collect()), line([word].into_iter().chain(tool_count(t)).collect())],
        _ => vec![line([word].into_iter().chain(numbers(t, Some(now)).into_iter().rev()).collect())],
    }
}

fn state_word(t: &TaskUpdate) -> &'static str {
    match t.state {
        None | Some(TaskState::Working) => "Working",
        Some(TaskState::Finished) => "Finished",
        Some(TaskState::Failed) => "Failed",
        Some(TaskState::Stopped) => "Stopped",
    }
}

/// Right side of the task's card in the chat. No running time: the transcript is not redrawn every second.
pub(super) fn card_note(t: &TaskUpdate) -> String {
    let mut parts = match (t.is_working(), in_background(t)) {
        (true, true) => vec!["Running in background".to_string()],
        (true, false) => vec!["Running".into()],
        _ if t.state == Some(TaskState::Finished) => Vec::new(),
        _ => vec![state_word(t).into()],
    };
    if let Some(steps) = t.steps.as_ref().filter(|s| !s.is_empty()) {
        let done = steps.iter().filter(|s| matches!(s.state, Some(state) if state != TaskState::Working)).count();
        parts.push(format!("{done}/{} agents", steps.len()));
    }
    parts.extend(numbers(t, (!t.is_working()).then_some(0)));
    if parts.is_empty() { state_word(t).into() } else { parts.join(" · ") }
}

/// `text` on one line: `truncate` only cuts the width, line breaks would run out of the card.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Title of a task on one line. A command without a description is its own title: the `cd <folder>` it starts with
/// is left out, many commands share it and it hides what they do.
fn title_line(text: &str) -> String {
    let after_cd = text.trim_start().strip_prefix("cd ").and_then(|t| {
        let (at, separator) = ["\n", ";", "&&"].iter().filter_map(|s| Some((t.find(s)?, s))).min()?;
        Some(one_line(&t[at + separator.len()..])).filter(|rest| !rest.is_empty())
    });
    after_cd.unwrap_or_else(|| one_line(text))
}

/// First sentence-like line of a report without its markdown markers; its title if there is nothing else.
pub(super) fn preview_line(report: &str) -> String {
    let lines = || report.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = lines().find(|l| !l.starts_with('#')).or(lines().next()).unwrap_or_default();
    line.trim_start_matches(['#', '>', '-', '*', ' ']).replace("**", "").replace('`', "")
}

/// Tool with which an agent hands its report back to the one that started it.
const HANDBACK: &str = "SubagentHandback";

/// Split an agent's transcript into its own steps and the report it handed back. A fork's transcript begins with
/// the call that started it (`owner`): as a step it would link to the details it is shown in.
fn own_steps(events: Vec<Event>, owner: Option<&str>) -> (Vec<Event>, Option<String>) {
    let mut report = None;
    let steps = events
        .into_iter()
        .filter(|e| match e {
            Event::ToolUse { name, input, .. } if name == HANDBACK => {
                report = input["message"].as_str().map(str::to_string).or(report.take());
                false
            }
            Event::ToolUse { id, .. } => owner != Some(id.as_str()),
            _ => true,
        })
        .collect();
    (steps, report)
}

/// Entries of an agent's own transcript. Cards already in `old` keep the state the user gave them.
fn transcript_entries(events: Vec<Event>, old: &[Entry]) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let tool = |entries: &mut Vec<Entry>, id: &str| -> Option<usize> { entries.iter().rposition(|e| matches!(e, Entry::Tool(t) if t.find(id).is_some())) };
    for event in events {
        match event {
            Event::TextDelta { text, .. } => match entries.last_mut() {
                Some(Entry::Text { text: t, .. }) => t.push_str(&format!("\n\n{text}")),
                _ => entries.push(Entry::Text { text, blocks: Vec::new() }),
            },
            Event::ThinkingDelta { text, .. } if !text.trim().is_empty() => entries.push(Entry::Thinking(text)),
            Event::User { text, .. } => entries.push(Entry::User { text, files: Vec::new(), context: None, images: Vec::new(), uuid: None }),
            Event::ToolUse { parent, id, name, input } => {
                let mut new = Tool::new(id, name, input, None);
                // Steps are read as a list: only opened when asked for.
                new.open = false;
                if let Some(t) = old.iter().find_map(|e| if let Entry::Tool(t) = e { t.find(&new.id) } else { None }) {
                    (new.open, new.touched) = (t.open, t.touched);
                }
                match parent.and_then(|p| Some((tool(&mut entries, &p)?, p))) {
                    Some((i, p)) => {
                        if let Entry::Tool(t) = &mut entries[i] {
                            t.find_mut(&p).unwrap().children.push(new);
                        }
                    }
                    None => entries.push(Entry::Tool(Box::new(new))),
                }
            }
            Event::ToolResult { tool_use_id, content, is_error, original, .. } => {
                if let Some(i) = tool(&mut entries, &tool_use_id)
                    && let Entry::Tool(t) = &mut entries[i]
                {
                    t.find_mut(&tool_use_id).unwrap().finish(content, is_error, original);
                }
            }
            _ => {}
        }
    }
    for e in &mut entries {
        if let Entry::Text { text, blocks } = e {
            *blocks = markdown::parse(text);
        }
    }
    entries
}

/// End of a text file.
fn read_tail(path: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let from = file.metadata()?.len().saturating_sub(OUTPUT_TAIL);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(OUTPUT_TAIL).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl AgentView {
    /// The task started by tool call `tool_id`.
    pub(super) fn task_of(&self, tool_id: &str) -> Option<&TaskUpdate> {
        self.tasks.iter().rev().find(|t| t.tool_use_id.as_deref() == Some(tool_id) && listed(t))
    }

    pub(super) fn on_task(&mut self, update: TaskUpdate) {
        let (id, report) = (update.id.clone(), update.report.clone());
        merge(&mut self.tasks, update, now_ms());
        let owner = self.tasks.iter().find(|t| t.id == id).and_then(|t| t.tool_use_id.clone());
        if let (Some(report), Some(owner)) = (report, owner)
            && let Some(t) = self.tool_mut(&owner).filter(|t| is_agent(&t.name))
        {
            t.plan = markdown::parse(&report);
        }
    }

    /// Forget tasks whose tool call is no longer in the conversation (rewind), and what they started.
    pub(super) fn prune_tasks(&mut self) {
        let mut kept: Vec<String> = Vec::new();
        for t in std::mem::take(&mut self.tasks) {
            let owned = t.tool_use_id.as_deref().is_some_and(|id| self.tool_ref(id).is_some());
            if owned || t.parent.as_ref().is_some_and(|p| kept.contains(p)) {
                kept.push(t.id.clone());
                self.tasks.push(t);
            }
        }
        self.task_panel = None;
    }

    pub(super) fn tool_ref(&self, id: &str) -> Option<&Tool> {
        self.entries.iter().rev().find_map(|e| if let Entry::Tool(t) = e { t.find(id) } else { None })
    }

    /// Tool `id` where the user sees it: in the open task details, otherwise in the chat.
    pub(super) fn shown_tool_mut(&mut self, id: &str) -> Option<&mut Tool> {
        let in_panel = self.task_panel.iter().flat_map(|p| &p.entries).any(|e| matches!(e, Entry::Tool(t) if t.find(id).is_some()));
        if !in_panel {
            return self.tool_mut(id);
        }
        self.task_panel.as_mut()?.entries.iter_mut().find_map(|e| if let Entry::Tool(t) = e { t.find_mut(id) } else { None })
    }

    /// Status of an entry's dot: a tool that started a task follows that task.
    pub(super) fn status_of(&self, entry: &Entry) -> Status {
        match entry {
            Entry::Tool(t) if !t.waiting() => self.task_of(&t.id).map_or_else(|| entry_status(entry), |task| self.task_status(task)),
            _ => entry_status(entry),
        }
    }

    fn task_status(&self, t: &TaskUpdate) -> Status {
        match t.state {
            _ if self.task_waiting(t) => Status::Waiting,
            None | Some(TaskState::Working) => Status::Running,
            Some(TaskState::Finished) => Status::Done,
            Some(TaskState::Failed) => Status::Failed,
            Some(TaskState::Stopped) => Status::Text,
        }
    }

    fn task_waiting(&self, t: &TaskUpdate) -> bool {
        t.is_working() && t.tool_use_id.as_deref().and_then(|id| self.tool_ref(id)).is_some_and(Tool::waiting)
    }

    /// Its description; tasks of a reopened session may only have the input of their tool call.
    fn task_title(&self, t: &TaskUpdate) -> String {
        let input = || self.tool_ref(t.tool_use_id.as_deref()?).filter(|tool| tool.name != "Workflow").map(|tool| tool_title(&tool.name, &tool.input, &self.cwd).0);
        t.description.clone().or_else(input).map(|title| title_line(&title)).filter(|title| !title.is_empty()).unwrap_or_else(|| match t.kind {
            Some(TaskKind::Agent) => "Agent".into(),
            Some(TaskKind::Workflow) => "Workflow".into(),
            _ => "Task".into(),
        })
    }

    /// Remember the width of the chat before anything is drawn: `ListState` cannot be asked while its own items
    /// are being rendered (it panics).
    pub(super) fn measure(&mut self, cx: &mut Context<Self>) {
        let was = self.narrow();
        self.width = f32::from(self.list.viewport_bounds().size.width);
        if was != self.narrow() {
            self.transcript.update(cx, |_, cx| cx.notify());
        }
    }

    pub(super) fn narrow(&self) -> bool {
        self.width > 0. && self.width < NARROW
    }

    pub(super) fn tasks_working(&self) -> bool {
        self.tasks.iter().any(|t| listed(t) && t.is_working())
    }

    /// Open the task dialog: the details of `id`, or the map.
    pub(super) fn open_tasks(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        (self.dialog, self.page, self.menu) = (None, None, None);
        self.task_panel = Some(TaskPanel { direct: id.is_some(), ..Default::default() });
        self.focus_next = Some(self.input.focus_handle(cx));
        self.select_task(id, cx);
    }

    fn select_task(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let Some(old) = self.task_panel.take() else { return };
        // Without a conversation of its own yet there is nothing to poll for on the map.
        let poll = id.is_some().then(|| self.poll_task(cx));
        self.task_panel = Some(TaskPanel { selected: id, direct: old.direct, earlier: old.earlier, _poll: poll, ..Default::default() });
        self.refresh(cx);
    }

    /// Esc: from details opened on the map back to it.
    pub(super) fn task_back(&mut self, cx: &mut Context<Self>) -> bool {
        let back = self.task_panel.as_ref().is_some_and(|p| p.selected.is_some() && !p.direct);
        if back {
            self.select_task(None, cx);
        }
        back
    }

    /// Read the selected task's steps or output every second, until it was read once after the task ended.
    fn poll_task(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(request) = this.update(cx, |this, cx| this.task_request(cx)) else { break };
                if let Some((ended, request)) = request {
                    let result = request.await;
                    if this.update(cx, |this, cx| this.task_loaded(ended, result, cx)).is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        })
    }

    /// The next read for the open details, and whether the task had already ended.
    fn task_request(&mut self, cx: &mut Context<Self>) -> Option<(bool, BoxFuture<'static, Result<Loaded>>)> {
        let panel = self.task_panel.as_ref()?;
        let task = find(&self.tasks, panel.selected.as_deref()?)?;
        let ended = !task.is_working();
        if ended && panel.settled {
            return None;
        }
        let known = panel.known;
        let background = cx.background_executor().clone();
        let request = match (task.kind, self.agent) {
            // A Codex command's output streams into its card.
            (_, Agent::Gemini) | (Some(TaskKind::Workflow), _) | (Some(TaskKind::Shell), Agent::Codex) => return None,
            (Some(TaskKind::Agent), Agent::Codex) => {
                let steps = self.codex()?.agent_transcript(&task.id);
                async move { Ok(Loaded::Steps(Some((0, steps.await?)))) }.boxed()
            }
            (Some(TaskKind::Agent), Agent::Claude) => {
                let (cwd, session) = (self.cwd.clone(), self.session_id.clone()?);
                background.spawn(async move { Ok(Loaded::Steps(claude::load_subagent(&cwd, &session, &task.id, known)?)) }).boxed()
            }
            _ => {
                let live = match &self.session {
                    Some(s) => s.request("get_task_output", json!({"task_id": task.id})),
                    None => ready(Err(anyhow::anyhow!("{} is not running", self.agent.name()))).boxed(),
                };
                // The process forgets old tasks (and a resumed session never knew them); their output file may remain.
                async move {
                    match (live.await, task.output_file) {
                        (Ok(v), _) if v["output"].is_string() => Ok(Loaded::Output(v["output"].as_str().unwrap_or_default().to_string())),
                        (_, Some(file)) => Ok(Loaded::Output(background.spawn(async move { read_tail(Path::new(&file)) }).await?)),
                        (Err(e), None) => Err(e),
                        (Ok(_), None) => Ok(Loaded::Output(String::new())),
                    }
                }
                .boxed()
            }
        };
        Some((ended, request))
    }

    /// Something new is about to be shown: the details of a working agent stay at its latest step, unless the user
    /// scrolled up. Not on every render: opening a card or the prompt must not scroll it away. A finished agent
    /// opens at the top, where its report is.
    pub(super) fn follow_task(&self) {
        let Some(panel) = &self.task_panel else { return };
        let task = panel.selected.as_deref().and_then(|id| find(&self.tasks, id));
        if task.is_some_and(|t| t.kind == Some(TaskKind::Agent) && t.is_working()) && at_end(&panel.scroll) {
            panel.scroll.scroll_to_bottom();
        }
    }

    fn task_loaded(&mut self, ended: bool, result: Result<Loaded>, cx: &mut Context<Self>) {
        self.follow_task();
        let selected = self.task_panel.as_ref().and_then(|p| p.selected.clone());
        let task = selected.as_deref().and_then(|id| find(&self.tasks, id));
        let Some(panel) = &mut self.task_panel else { return };
        panel.settled = ended;
        panel.unread = None;
        let (mut nested, mut handed) = (Vec::new(), None);
        match result {
            Ok(Loaded::Steps(None)) => {}
            Ok(Loaded::Steps(Some((size, events)))) => {
                panel.known = size;
                // Agents this one started: in a reopened session its own transcript is the only place that names them.
                let ended = |e: &Event| if let Event::Task(t) = e { (!t.is_working()).then(|| (**t).clone()) } else { None };
                nested = events.iter().filter_map(ended).filter(|t| Some(&t.id) != selected.as_ref()).map(|t| TaskUpdate { parent: selected.clone(), ..t }).collect();
                let (steps, report) = own_steps(events, task.as_ref().and_then(|t| t.tool_use_id.as_deref()));
                panel.entries = transcript_entries(steps, &panel.entries);
                handed = report.filter(|r| task.as_ref().is_some_and(|t| t.report.as_ref() != Some(r)));
            }
            Ok(Loaded::Output(text)) => panel.output = Some(text),
            // A new agent has no transcript for a moment.
            Err(e) if ended => panel.unread = Some(e.to_string()),
            Err(_) => {}
        }
        nested.into_iter().for_each(|t| merge(&mut self.tasks, t, now_ms()));
        if let (Some(report), Some(id)) = (handed, selected.filter(|id| self.tasks.iter().any(|t| t.id == *id))) {
            self.on_task(TaskUpdate { id, report: Some(report), ..Default::default() });
            // Its card in the chat shows the first line of the report.
            cx.notify();
        }
        self.refresh(cx);
    }

    fn stop_task(&mut self, id: String, cx: &mut Context<Self>) {
        let (Some(session), Some(panel)) = (&self.session, &mut self.task_panel) else { return };
        let request = session.stop_task(&id);
        (panel.stopping, panel.failed) = (true, None);
        self.task_action(request, "Could not stop this task", cx);
    }

    /// The conversation goes on without waiting for tool call `tool_use_id` (Ctrl+B in the Claude CLI).
    fn background_task(&mut self, tool_use_id: String, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let request = session.request("background_tasks", json!({"tool_use_id": tool_use_id}));
        let request = async move {
            match request.await? {
                v if v["backgrounded"] == false => Err(anyhow::anyhow!("it may have just finished")),
                v => Ok(v),
            }
        };
        self.task_action(request.boxed(), "Could not move this to the background", cx);
    }

    fn task_action(&mut self, request: BoxFuture<'static, Result<Value>>, error: &'static str, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match (result, &mut this.task_panel) {
                    (Err(e), Some(panel)) => (panel.stopping, panel.failed) = (false, Some(format!("{error}: {e}"))),
                    (Err(e), None) => this.entries.push(Entry::Notice(format!("{error}: {e}"))),
                    (Ok(_), _) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.refresh(cx);
    }

    /// Final answer of an agent: from its task, or the result of the tool call that waited for it.
    fn task_report(&self, t: &TaskUpdate) -> Option<String> {
        let result = || self.tool_ref(t.tool_use_id.as_deref()?).filter(|tool| is_agent(&tool.name))?.result.as_ref().filter(|(text, error)| !error && !text.trim().is_empty());
        t.report.clone().or_else(|| result().map(|(text, _)| text.clone())).filter(|_| !t.is_working())
    }

    /// Output of a command: read from the CLI (Claude), or streamed into its card (Codex).
    fn output<'a>(&'a self, panel: &'a TaskPanel, t: &TaskUpdate) -> Option<&'a str> {
        let card = || self.tool_ref(t.tool_use_id.as_deref()?).filter(|_| self.agent == Agent::Codex).map(|tool| tool.result.as_ref().map_or(&tool.live, |(text, _)| text));
        panel.output.as_ref().or_else(card).map(String::as_str)
    }

    /// Before rendering: the parsed report follows the selected task.
    pub(super) fn sync_task_panel(&mut self) {
        let Some(task) = self.task_panel.as_ref().and_then(|p| find(&self.tasks, p.selected.as_deref()?)) else { return };
        let report = self.task_report(&task).unwrap_or_default();
        let length = self.output(self.task_panel.as_ref().unwrap(), &task).map_or(0, str::len);
        let Some(panel) = &mut self.task_panel else { return };
        panel.stopping &= task.is_working();
        if panel.output_len != length {
            if panel.output_len == 0 || at_end(&panel.output_scroll) {
                panel.output_scroll.scroll_to_bottom();
            }
            panel.output_len = length;
        }
        if panel.report.0 != report {
            panel.report = (report.clone(), markdown::parse(&report));
        }
    }

    /// Composer pill ([`pill_words`]); click = the map. Dim when nothing runs. Updated once a second by `clock`.
    pub(super) fn render_task_pill(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let (label, tip, running) = pill_words(&self.tasks, now_ms())?;
        let color = if running { rgba(self.palette().accent) } else { self.color("descriptionForeground") };
        // Little space: only the number, or only the icon when nothing runs.
        let label = match self.narrow() {
            true => label.split(' ').next().filter(|_| running).map(str::to_string),
            false => Some(label),
        };
        let tip = crate::workspace::tooltip(format!("{tip} · Click to open the agent map").into(), platform::default_ui_font().into(), &self.theme);
        Some(
            self.chip("tasks", cx, |this, cx| this.open_tasks(None, cx))
                .h(px(22.))
                .rounded_full()
                .whitespace_nowrap()
                .text_color(color)
                .when(running, |d| d.bg(Rgba { a: 0.12, ..color }))
                .child(icon(Icon::ListTree, 12., color))
                .children(label)
                .tooltip(tip),
        )
    }

    /// Buttons on the card of tool `id` when it runs a task: move it to the background, open its details.
    pub(super) fn task_links(&self, id: &str, cx: &Context<Self>) -> Vec<Stateful<Div>> {
        let link = self.color("textLink.foreground");
        let narrow = self.narrow();
        let pill = |key: String, glyph: Icon, label: &'static str| {
            div()
                .id(SharedString::from(key))
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px(px(7.))
                .py(px(2.))
                .rounded_full()
                .text_size(self.fs(11.5))
                .text_color(link)
                .bg(self.faint("textLink.foreground", 0.1))
                .cursor_pointer()
                .hover(|s| s.bg(self.faint("textLink.foreground", 0.2)))
                .child(icon(glyph, 11., link))
                .map(|d| match narrow {
                    true => d.py(px(4.)).tooltip(crate::workspace::tooltip(label.into(), platform::default_ui_font().into(), &self.theme)),
                    false => d.child(label),
                })
        };
        // Also commands the agent waits for: they are not in the dialog, but can be sent to the background.
        let detach = self.tasks.iter().rev().find(|t| t.tool_use_id.as_deref() == Some(id)).and_then(|t| self.detachable(t)).map(|tool| {
            pill(format!("task-detach-{id}"), Icon::StepOver, "Run in background").on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.background_task(tool.clone(), cx);
            }))
        });
        let details = self.task_of(id).map(|t| {
            let task = t.id.clone();
            pill(format!("task-{task}"), Icon::ListTree, "Details").on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_tasks(Some(task.clone()), cx);
                cx.notify();
            }))
        });
        detach.into_iter().chain(details).collect()
    }

    /// Tool call to send to the background; only Claude can do that on request.
    fn detachable(&self, t: &TaskUpdate) -> Option<String> {
        let possible = self.agent == Agent::Claude && self.session.is_some() && t.is_working() && t.background == Some(false) && !self.task_waiting(t);
        t.tool_use_id.clone().filter(|_| possible)
    }

    pub(super) fn render_tasks(&self, panel: &TaskPanel, exit: Option<f32>, cx: &Context<Self>) -> Div {
        match panel.selected.as_deref().and_then(|id| find(&self.tasks, id)) {
            Some(task) => self.render_task(panel, &task, exit, cx),
            None => self.render_map(panel, exit, cx),
        }
    }

    fn render_map(&self, panel: &TaskPanel, exit: Option<f32>, cx: &Context<Self>) -> Div {
        let muted = self.color("descriptionForeground");
        let agents = self.tasks.iter().filter(|t| t.kind == Some(TaskKind::Agent)).count() + self.tasks.iter().flat_map(|t| &t.steps).flatten().count();
        let others: Vec<&TaskUpdate> = self.tasks.iter().filter(|t| listed(t) && !matches!(t.kind, Some(TaskKind::Agent | TaskKind::Workflow))).collect();
        // Agents that ended before the last prompt.
        let prompt = self.entries.iter().rposition(|e| matches!(e, Entry::User { .. })).unwrap_or(0);
        let old = |t: &&TaskUpdate| {
            let owner = t.tool_use_id.as_deref();
            !t.is_working() && t.parent.is_none() && matches!(t.kind, Some(TaskKind::Agent | TaskKind::Workflow)) && self.entries[..prompt].iter().any(|e| matches!(e, Entry::Tool(tool) if owner == Some(tool.id.as_str())))
        };
        let earlier: Vec<String> = self.tasks.iter().filter(old).map(|t| t.id.clone()).collect();
        let fold = earlier.len() >= FOLD_EARLIER && !panel.earlier;
        let nodes = tree(&self.tasks, None, if fold { &earlier } else { &[] });
        let wide = self.width >= WIDE_MAP;
        let folded = fold.then(|| {
            self.map_card("tasks-earlier".into(), None, format!("{} earlier agents", earlier.len()), vec!["Finished before your last message".into(), "Click to show".into()], NODE_HEIGHT, wide)
                .cursor_pointer()
                .hover(|s| s.border_color(self.color("focusBorder")))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &mut this.task_panel {
                        p.earlier = true;
                    }
                    this.refresh(cx);
                }))
                .into_any_element()
        });
        let model = self.model.as_deref().and_then(|m| model_label(&self.models, None, Some(m)));
        let context = self.context.as_ref().map(|(_, tokens)| format!("{} tokens in context", token_count(*tokens)));
        let main = self.map_card(
            "tasks-main".into(),
            Some(if self.busy { Status::Running } else { Status::Text }),
            "Main agent".into(),
            vec![[model, context].into_iter().flatten().collect::<Vec<_>>().join(" · ")],
            NODE_HEIGHT,
            wide,
        );
        let branches: Vec<AnyElement> = folded.into_iter().chain(nodes.iter().map(|n| self.map_branch(n, wide, cx))).collect();
        let map = match branches.is_empty() {
            true => None,
            false => Some(self.map_level(main.into_any_element(), branches, wide)),
        };
        let subtitle = match agents {
            0 => "No agents in this session".to_string(),
            1 => "1 agent · click it for details".into(),
            n => format!("{n} agents · click an agent for details"),
        };
        let content = div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_3()
            .child(div().flex_none().text_size(self.fs(12.5)).text_color(muted).child(subtitle))
            .child(
                div()
                    .id("tasks-map")
                    .min_h_0()
                    .overflow_scroll()
                    .track_scroll(&panel.scroll)
                    .flex()
                    .flex_col()
                    .gap_3()
                    // Room for the focus of a hovered card at the edge.
                    .p(px(2.))
                    .children(map.map(|m| div().flex().child(m)))
                    .when(!others.is_empty(), |d| {
                        d.child(self.section(format!("{} background task{}", others.len(), if others.len() == 1 { "" } else { "s" })))
                            .child(div().flex().flex_col().gap_1p5().children(others.iter().map(|t| self.task_card(t, false, false, cx))))
                    }),
            );
        self.overlay_sized("Agent map".into(), None, if wide { 1040. } else { 600. }, content, exit, cx)
    }

    /// `node` with the agents it started.
    fn map_branch(&self, node: &Node, wide: bool, cx: &Context<Self>) -> AnyElement {
        let card = self.task_card(&node.task, node.queued, wide, cx);
        match node.children.is_empty() {
            true => card,
            false => self.map_level(card, node.children.iter().map(|c| self.map_branch(c, wide, cx)).collect(), wide).into_any_element(),
        }
    }

    /// A card and its branches, joined by lines: to the right of it (`wide`), or indented below it.
    fn map_level(&self, card: AnyElement, branches: Vec<AnyElement>, wide: bool) -> Div {
        // Half the height of a card: where a line meets it in the indented layout.
        const MIDDLE: f32 = NODE_HEIGHT / 2.;
        let color = self.faint("descriptionForeground", 0.6);
        let line = || div().absolute().bg(color);
        let last = branches.len() - 1;
        let branches = branches.into_iter().enumerate().map(|(i, branch)| {
            let row = div().relative().flex_none().pl(px(LINK)).py(px(4.));
            match wide {
                true => row
                    .flex()
                    .child(line().left_0().w(px(LINK)).h(px(1.)).top(relative(0.5)).mt(px(-0.5)))
                    .when(last > 0, |d| {
                        let rail = line().left_0().w(px(1.));
                        d.child(match i {
                            0 => rail.top(relative(0.5)).bottom_0(),
                            i if i == last => rail.top_0().h(relative(0.5)),
                            _ => rail.top_0().bottom_0(),
                        })
                    })
                    .child(branch),
                false => row
                    .child(line().left_0().w(px(LINK)).h(px(1.)).top(px(4. + MIDDLE)))
                    .child(if i == last { line().left_0().w(px(1.)).top_0().h(px(4. + MIDDLE)) } else { line().left_0().w(px(1.)).top_0().bottom_0() })
                    .child(branch),
            }
        });
        let level = div().flex().flex_col().children(branches);
        match wide {
            true => div().flex().flex_none().items_center().child(card).child(div().flex_none().w(px(LINK)).h(px(1.)).bg(color)).child(level),
            false => div().flex().flex_col().w_full().child(card).child(level.ml(px(12.))),
        }
    }

    fn map_card(&self, id: SharedString, status: Option<Status>, title: String, lines: Vec<String>, height: f32, wide: bool) -> Stateful<Div> {
        let muted = self.color("descriptionForeground");
        div()
            .id(id)
            .flex()
            .flex_none()
            .flex_col()
            .justify_center()
            .gap(px(1.))
            .h(px(height))
            .map(|d| if wide { d.w(px(NODE_WIDTH)) } else { d.w_full() })
            .px(px(11.))
            .rounded(px(9.))
            .border_1()
            .border_color(self.color("widget.border"))
            .bg(self.color("editor.background"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(status.map(|s| div().flex_none().size(px(7.)).rounded_full().bg(self.status_color(s))))
                    .child(div().flex_1().min_w_0().truncate().text_size(self.fs(13.)).font_weight(FontWeight::MEDIUM).child(title)),
            )
            .children(lines.into_iter().filter(|l| !l.is_empty()).map(|l| div().truncate().text_size(self.fs(11.5)).text_color(muted).child(one_line(&l))))
    }

    fn task_card(&self, t: &TaskUpdate, queued: bool, wide: bool, cx: &Context<Self>) -> AnyElement {
        let status = if queued { Status::Thinking } else { self.task_status(t) };
        let word = match status {
            _ if queued => "Queued".to_string(),
            Status::Waiting => "Waiting for your permission".into(),
            Status::Running => t.activity.clone().unwrap_or_else(|| "Working".into()),
            _ => state_word(t).into(),
        };
        let model = t.model.as_deref().and_then(|m| model_label(&self.models, None, Some(m)));
        let lines = card_lines(t, word, model, now_ms());
        let height = if lines.len() > 1 { NODE_HEIGHT } else { 50. };
        let card = self.map_card(format!("task-card-{}", t.id).into(), Some(status), self.task_title(t), lines, height, wide);
        if queued || t.id.is_empty() {
            return card.opacity(0.7).into_any_element();
        }
        let id = t.id.clone();
        card.cursor_pointer()
            .hover(|s| s.border_color(self.color("focusBorder")).bg(self.color("list.hoverBackground")))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_task(Some(id.clone()), cx);
                if let Some(p) = &mut this.task_panel {
                    p.direct = false;
                }
            }))
            .into_any_element()
    }

    fn section(&self, title: String) -> Div {
        div().flex_none().pt_1().text_size(self.fs(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(self.color("descriptionForeground")).child(title)
    }

    /// Details of one task.
    fn render_task(&self, panel: &TaskPanel, t: &TaskUpdate, exit: Option<f32>, cx: &Context<Self>) -> Div {
        let (muted, error) = (self.color("descriptionForeground"), self.color("errorForeground"));
        let status = self.task_status(t);
        let owner = t.tool_use_id.as_deref().and_then(|id| self.tool_ref(id));
        let word = if status == Status::Waiting { "Waiting for your permission" } else { state_word(t) };
        let model = t.model.as_deref().and_then(|m| model_label(&self.models, None, Some(m)));
        let place = match (t.kind, t.background) {
            (Some(TaskKind::Shell), _) => Some("Background command"),
            (Some(TaskKind::Workflow), _) => Some("Workflow"),
            (_, Some(true)) => Some("Background"),
            (Some(TaskKind::Agent), _) => Some("Foreground"),
            _ => None,
        };
        let facts = [t.agent_type.clone(), model, place.map(str::to_string)].into_iter().flatten().chain(numbers(t, Some(now_ms()))).collect::<Vec<_>>().join(" · ");
        let head = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.timeline_dot("task-detail", status, false, cx))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(word))
            .child(div().min_w_0().max_w_full().text_size(self.fs(12.5)).text_color(muted).child(facts));
        let starter = t.parent.as_deref().and_then(|p| find(&self.tasks, p)).map(|p| {
            let id = p.id.clone();
            div().flex().items_center().gap_1().text_size(self.fs(12.5)).text_color(muted).child("Started by").child(
                div()
                    .id("task-parent")
                    .text_color(self.color("textLink.foreground"))
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(self.task_title(&p))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_task(Some(id.clone()), cx))),
            )
        });
        let now = t.activity.as_ref().filter(|_| t.is_working()).map(|a| div().flex().gap_1().text_size(self.fs(12.5)).child(div().flex_none().text_color(muted).child("Now:")).child(div().min_w_0().truncate().child(one_line(a))));
        // Its permission request can be answered here too; below the steps, where a working agent is followed.
        let asking = owner.filter(|_| status == Status::Waiting).and_then(waiting_tool).map(|tool| self.card().p_3().child(self.render_tool(tool, true, cx)));
        let problem = [panel.failed.clone(), t.error.clone().filter(|_| t.state == Some(TaskState::Failed))]
            .into_iter()
            .flatten()
            .map(|e| self.code_box(clip_lines(&e)).text_color(error).whitespace_normal());
        let report = (!panel.report.1.is_empty()).then(|| self.card().flex_none().p_3().child(self.render_markdown("task-report", &panel.report.1, cx)));

        let prompt = t.prompt.clone().or_else(|| owner.filter(|tool| is_agent(&tool.name))?.input["prompt"].as_str().map(str::to_string)).map(|prompt| {
            let toggle = div()
                .id("task-prompt")
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_size(self.fs(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(icon(if panel.prompt_open { Icon::ChevronDown } else { Icon::ChevronRight }, 12., muted))
                .child("Prompt")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &mut this.task_panel {
                        p.prompt_open = !p.prompt_open;
                    }
                    this.refresh(cx);
                }));
            div().flex().flex_none().flex_col().gap_1p5().child(toggle).when(panel.prompt_open, |d| d.child(self.code_box(prompt)))
        });
        let body = match t.kind {
            Some(TaskKind::Agent) => self.task_steps(panel, t, cx),
            Some(TaskKind::Workflow) => self.workflow_steps(t, cx),
            _ => self.task_output(panel, t, owner),
        };
        let actions = self.task_actions(panel, t, cx);
        let content = div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_3()
            .child(
                div()
                    .id("task-detail")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&panel.scroll)
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(head)
                    .children(starter)
                    .children(now)
                    .children(problem)
                    .children(report)
                    .children(prompt)
                    .child(body)
                    .children(asking),
            )
            .children(actions);
        let back = div()
            .id("task-back")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(self.color("toolbar.hoverBackground")))
            .child(icon(Icon::ChevronRight, 15., muted).with_transformation(Transformation::rotate(radians(std::f32::consts::PI))))
            .tooltip(crate::workspace::tooltip("Agent map".into(), platform::default_ui_font().into(), &self.theme))
            .on_click(cx.listener(|this, _, _, cx| this.select_task(None, cx)));
        self.overlay_sized(self.task_title(t).into(), Some(back.into_any_element()), 720., content, exit, cx)
    }

    fn task_actions(&self, panel: &TaskPanel, t: &TaskUpdate, cx: &Context<Self>) -> Option<Div> {
        // Agents of a workflow are stopped with their workflow.
        if !t.is_working() || self.session.is_none() || !self.tasks.iter().any(|x| x.id == t.id) {
            return None;
        }
        if panel.stopping {
            return Some(div().flex_none().text_size(self.fs(12.5)).text_color(self.color("descriptionForeground")).child("Stopping…"));
        }
        let id = t.id.clone();
        let label = if t.kind == Some(TaskKind::Agent) { "Stop agent" } else { "Stop" };
        let detach = self.detachable(t);
        Some(
            div()
                .flex()
                .flex_none()
                .gap_2()
                .child(self.button("task-stop", label, false, cx, move |this, cx| this.stop_task(id.clone(), cx)))
                .children(detach.map(|tool| self.button("task-detach", "Run in background", false, cx, move |this, cx| this.background_task(tool.clone(), cx)))),
        )
    }

    /// What an agent did, on the same timeline as the chat.
    fn task_steps(&self, panel: &TaskPanel, t: &TaskUpdate, cx: &Context<Self>) -> Div {
        // The final answer is already shown as the report.
        let repeated = matches!(panel.entries.last(), Some(Entry::Text { text, .. }) if text.trim() == panel.report.0.trim());
        let entries = &panel.entries[..panel.entries.len() - usize::from(repeated)];
        if entries.is_empty() {
            let text = match &panel.unread {
                Some(e) => format!("No steps to show: {e}"),
                None if t.is_working() || !panel.settled => "Waiting for the first step…".into(),
                None => "This agent used no tools.".into(),
            };
            return div().flex_none().text_size(self.fs(12.5)).text_color(self.color("descriptionForeground")).child(text);
        }
        let tools = entries.iter().filter(|e| matches!(e, Entry::Tool(_))).count();
        let from = if panel.all_steps { 0 } else { entries.len().saturating_sub(SHOWN_STEPS) };
        // Steps are not new to the user each time the details open.
        self.settled.set(true);
        let rows: Vec<AnyElement> = (from..entries.len())
            .map(|i| {
                let e = &entries[i];
                let body = self.render_entry(None, e, cx);
                let row = if on_timeline(e) { self.timeline_row(entries, i, e, body, cx) } else { div().child(body) };
                // Entries outside the chat have no index of their own for their element ids.
                div().id(("task-entry", i)).child(row).into_any_element()
            })
            .collect();
        self.settled.set(false);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_2()
            .child(self.section(match tools {
                0 => "Steps".into(),
                1 => "Steps (1 tool call)".into(),
                n => format!("Steps ({n} tool calls)"),
            }))
            .when(from > 0, |d| {
                d.child(
                    div()
                        .id("task-all-steps")
                        .text_size(self.fs(12.5))
                        .text_color(self.color("textLink.foreground"))
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(format!("Show {from} earlier steps"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(p) = &mut this.task_panel {
                                p.all_steps = true;
                            }
                            this.refresh(cx);
                        })),
                )
            })
            .child(div().flex().flex_col().gap(px(ENTRY_GAP)).children(rows))
    }

    /// Agents of a workflow per phase.
    fn workflow_steps(&self, t: &TaskUpdate, cx: &Context<Self>) -> Div {
        let steps = t.steps.as_deref().unwrap_or_default();
        let mut phases: Vec<&str> = Vec::new();
        steps.iter().for_each(|s| if !phases.contains(&s.phase.as_str()) { phases.push(&s.phase) });
        div().flex().flex_none().flex_col().gap_2().children(phases.into_iter().map(|phase| {
            let agents: Vec<_> = steps.iter().filter(|s| s.phase == phase).collect();
            let done = agents.iter().filter(|s| s.state == Some(TaskState::Finished)).count();
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(self.section(format!("{} · {done}/{} done", if phase.is_empty() { "Agents" } else { phase }, agents.len())))
                .children(agents.into_iter().map(|s| self.task_card(&step_task(s, &t.id), s.state.is_none(), false, cx)))
        }))
    }

    /// Command and output of a background command.
    fn task_output(&self, panel: &TaskPanel, t: &TaskUpdate, owner: Option<&Tool>) -> Div {
        let muted = self.color("descriptionForeground");
        let command = owner.filter(|tool| is_shell(&tool.name)).map(|tool| self.code_box(format!("$ {}", input_text(&tool.input))));
        let output = match (self.output(panel, t), &panel.unread) {
            (Some(text), _) if !text.trim().is_empty() => {
                let text = div().id("task-output").max_h(px(320.)).overflow_y_scroll().track_scroll(&panel.output_scroll).child(tail_lines(text.trim_start_matches(['\r', '\n']), OUTPUT_LINES));
                self.code_box(text)
            }
            (_, Some(e)) => div().text_color(muted).child(format!("The output is no longer available: {e}")),
            _ if t.is_working() => div().text_color(muted).child("No output yet"),
            _ => div().text_color(muted).child("No output"),
        };
        div().flex().flex_none().flex_col().gap_2().children(command).child(self.section("Output".into())).child(output)
    }
}

/// The step of `tool`'s agent that waits for an answer.
fn waiting_tool(tool: &Tool) -> Option<&Tool> {
    if tool.permission.is_some() {
        return Some(tool);
    }
    tool.children.iter().find_map(waiting_tool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_is_in_view_until_scrolled_up() {
        let scroll = ScrollHandle::new();
        assert!(at_end(&scroll), "nothing drawn yet: opens at the end");
        scroll.set_offset(gpui::point(px(0.), px(40.)));
        assert!(!at_end(&scroll));
    }

    fn agent(id: &str, parent: Option<&str>) -> TaskUpdate {
        TaskUpdate { id: id.into(), kind: Some(TaskKind::Agent), parent: parent.map(str::to_string), started_at: Some(1000), ..Default::default() }
    }

    #[test]
    fn pill_counts_only_what_runs() {
        let shell = |id: &str| TaskUpdate { kind: Some(TaskKind::Shell), background: Some(true), ..agent(id, None) };
        let done = |t: TaskUpdate| TaskUpdate { state: Some(TaskState::Finished), ..t };
        let label = |tasks: &[TaskUpdate]| pill_words(tasks, 6000).map(|(label, ..)| label.split(" · ").next().unwrap().to_string());
        assert_eq!(label(&[shell("a"), shell("b"), done(shell("c"))]).as_deref(), Some("2 tasks"));
        assert_eq!(label(&[done(shell("a")), done(shell("b"))]), None, "only ended commands: no pill");
        assert_eq!(label(&[done(agent("a", None)), done(shell("b"))]).as_deref(), Some("Agents"));
        assert_eq!(label(&[done(agent("a", None)), shell("b")]).as_deref(), Some("1 task"));
        let (_, tip, running) = pill_words(&[agent("a", None), shell("b"), shell("c")], 6000).unwrap();
        assert_eq!((tip.as_str(), running), ("1 agent and 2 tasks running", true));
    }

    #[test]
    fn ended_tasks_are_noticed() {
        let mut tasks = Vec::new();
        merge(&mut tasks, TaskUpdate { id: "x".into(), activity: Some("?".into()), ..Default::default() }, 5);
        assert!(tasks.is_empty(), "never announced");
        merge(&mut tasks, agent("a", None), 5);
        merge(&mut tasks, agent("b", Some("a")), 5);
        merge(&mut tasks, TaskUpdate { background: Some(true), started_at: None, ..agent("c", None) }, 5);
        assert_eq!(tasks[2].started_at, Some(5));
        // The list of background tasks says nothing about agents the conversation waits for.
        sync_running(&mut tasks, vec![TaskUpdate { background: Some(true), ..agent("d", None) }], 9);
        let states = |tasks: &[TaskUpdate]| tasks.iter().map(TaskUpdate::is_working).collect::<Vec<_>>();
        assert_eq!(states(&tasks), [true, true, false, true]);
        assert_eq!((tasks[2].state, tasks[2].ended_at), (Some(TaskState::Stopped), Some(9)));
        // End of the turn: the foreground agent and the one it waited for; the background one goes on.
        stop(&mut tasks, 10, |t| !in_background(t) && t.parent.is_none());
        assert_eq!(states(&tasks), [false, false, false, true]);
    }

    #[test]
    fn map_nests_agents_and_workflow_steps() {
        let step = |id: &str, state| WorkflowStep { id: Some(id.into()), label: id.into(), phase: "Scan".into(), state, model: None, tokens: None, tool_uses: None, duration_ms: None };
        let tasks = [
            agent("a", None),
            agent("b", Some("a")),
            agent("lost", Some("gone")),
            TaskUpdate { kind: Some(TaskKind::Workflow), steps: Some(vec![step("s1", Some(TaskState::Finished)), step("s2", None)]), ..agent("w", None) },
            TaskUpdate { kind: Some(TaskKind::Shell), background: Some(true), ..agent("sh", None) },
        ];
        let shape = |nodes: &[Node]| nodes.iter().map(|n| format!("{}:{}", n.task.id, n.children.iter().map(|c| c.task.id.clone()).collect::<Vec<_>>().join(","))).collect::<Vec<_>>();
        assert_eq!(shape(&tree(&tasks, None, &[])), ["a:b", "lost:", "w:s1,s2"], "commands are listed separately");
        assert_eq!(shape(&tree(&tasks, None, &["a".into()])), ["lost:", "w:s1,s2"], "hidden with everything below it");
        assert!(tree(&tasks, None, &[])[2].children[1].queued);
        assert_eq!(find(&tasks, "s1").unwrap().parent.as_deref(), Some("w"));
        assert_eq!(card_note(&tasks[3]), "Running · 1/2 agents");
    }

    #[test]
    fn cards_name_the_model_and_tokens_of_an_agent() {
        let mut tasks = vec![TaskUpdate { tool_use_id: Some("call".into()), tool_uses: Some(3), ..agent("a", None) }];
        set_context(&mut tasks, "other", "x".into(), 1);
        assert_eq!(tasks[0].model, None);
        set_context(&mut tasks, "call", "claude-haiku-5-5".into(), 33_000);
        set_context(&mut tasks, "call", "claude-haiku-5-5".into(), 32_000);
        let lines = card_lines(&tasks[0], "Reading a.rs".into(), tasks[0].model.clone(), 13_000);
        assert_eq!(lines, ["claude-haiku-5-5 · 33k tokens · 12s", "Reading a.rs · 3 tools"]);
        merge(&mut tasks, TaskUpdate { id: "a".into(), tokens: Some(41_000), ..Default::default() }, 0);
        assert!(card_lines(&tasks[0], "Working".into(), None, 13_000)[0].starts_with("41k tokens"), "every step brings a new count");
        let shell = TaskUpdate { kind: Some(TaskKind::Shell), ..agent("b", None) };
        assert_eq!(card_lines(&shell, "Working".into(), None, 13_000), ["Working · 12s"]);
    }

    #[test]
    fn titles_are_one_line_without_the_folder() {
        assert_eq!(title_line("cd /c/a; python - <<'E'\nimport sys\n  from sub"), "python - <<'E' import sys from sub");
        assert_eq!(title_line("cd C:/a/b\nsed -i 's/x;y/z/' f && ls"), "sed -i 's/x;y/z/' f && ls");
        assert_eq!(title_line("cd a && cat > b; ls"), "cat > b; ls");
        assert_eq!(title_line("cd /only/this\n"), "cd /only/this");
        assert_eq!(title_line("Run clippy; then tests"), "Run clippy; then tests");
    }

    #[test]
    fn task_numbers() {
        let mut t = TaskUpdate { tool_uses: Some(1), tokens: Some(32_600), ..agent("a", None) };
        assert_eq!(numbers(&t, Some(13_000)), ["1 tool", "33k tokens", "12s"]);
        assert_eq!(card_note(&t), "Running · 1 tool · 33k tokens");
        (t.state, t.ended_at) = (Some(TaskState::Finished), Some(4000));
        assert_eq!(card_note(&t), "1 tool · 33k tokens · 3s", "the time stops when it ends");
        t.state = Some(TaskState::Stopped);
        assert!(card_note(&t).starts_with("Stopped · "));
        assert!(!listed(&TaskUpdate { kind: Some(TaskKind::Shell), background: Some(false), ..Default::default() }));
        assert_eq!(preview_line("\n# Title\n\n- **Read** `calc`\nmore"), "Read calc");
        assert_eq!(preview_line("# Only a title"), "Only a title");
    }

    #[test]
    fn own_steps_leave_out_the_start_and_the_handback() {
        let tool = |id: &str, name: &str, input: Value| Event::ToolUse { parent: None, id: id.into(), name: name.into(), input };
        let events = vec![tool("t0", "Agent", json!({})), tool("t1", "Bash", json!({})), tool("t2", "Agent", json!({})), tool("t3", HANDBACK, json!({"message": "Done"}))];
        let (steps, report) = own_steps(events, Some("t0"));
        let ids: Vec<_> = steps.iter().map(|e| if let Event::ToolUse { id, .. } = e { id.as_str() } else { "" }).collect();
        assert_eq!((ids, report.as_deref()), (vec!["t1", "t2"], Some("Done")));
    }

    #[test]
    fn transcripts_become_entries_and_keep_opened_cards() {
        let events = || {
            vec![
                Event::TextDelta { parent: None, text: "Look".into() },
                Event::ToolUse { parent: None, id: "t".into(), name: "Bash".into(), input: json!({"command": "ls"}) },
                Event::ToolResult { parent: None, tool_use_id: "t".into(), content: "a".into(), is_error: false, original: None },
                Event::TextDelta { parent: None, text: "Done".into() },
            ]
        };
        let mut entries = transcript_entries(events(), &[]);
        assert_eq!(entries.len(), 3);
        let Entry::Tool(t) = &mut entries[1] else { panic!() };
        assert!(!t.open && t.result.as_ref().is_some_and(|r| r.0 == "a"));
        (t.open, t.touched) = (true, true);
        let again = transcript_entries(events(), &entries);
        assert!(matches!(&again[1], Entry::Tool(t) if t.open), "still open after the next read");
        assert!(matches!(&again[2], Entry::Text { blocks, .. } if blocks.len() == 1));
    }
}
