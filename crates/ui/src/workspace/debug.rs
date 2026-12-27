//! Debugger in the workspace via the Debug Adapter Protocol (crate `dap`): per-file breakpoints,
//! debug sessions, the Run and Debug view (launch.json configurations, Variables, Call Stack, Breakpoints),
//! the debug toolbar floating above the editor, highlighting of the stopped frame, and the Debug Console.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dap::{LaunchConfig, SourceBreakpoint, StackFrame, Variable};
use futures::StreamExt;
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, Entity, Focusable, FontWeight, MouseDownEvent, Rgba, ScrollStrategy,
    SharedString, Stateful, Task, UniformListScrollHandle, Window, deferred, div, prelude::*, px,
};
use serde_json::json;

use super::Workspace;
use super::chrome::{MenuEntry, item};
use super::context_menu::Target;
use super::panel::PanelTab;
use super::sidebar::SidebarView;
use crate::EditorView;
use crate::anim;
use crate::editor_view::{BreakpointKind, CollapseCursors, Newline};
use crate::icons::{Icon, file_icon, icon};

/// Lines kept in the Debug Console; the oldest are dropped.
const CONSOLE_LINES: usize = 5000;
/// Depth limit of the variable tree (protects against circular references).
const MAX_DEPTH: usize = 32;

/// Call stack per thread: thread name, then each frame `name (file:line)` indented.
fn call_stack_text(threads: &[dap::Thread], frames: &HashMap<i64, Vec<StackFrame>>) -> String {
    let mut out = String::new();
    for thread in threads {
        out.push_str(&thread.name);
        out.push('\n');
        for frame in frames.get(&thread.id).into_iter().flatten() {
            let source = frame.source.as_ref().and_then(|s| s.path.clone().or(s.name.clone()));
            match source {
                Some(source) => out.push_str(&format!("    {} ({source}:{})\n", frame.name, frame.line)),
                None => out.push_str(&format!("    {}\n", frame.name)),
            }
        }
    }
    out
}

/// One breakpoint in one file.
#[derive(Clone, Debug, PartialEq)]
struct Bp {
    /// 0-based line.
    line: usize,
    /// `None` as long as no session has answered (drawn red like VS Code).
    verified: Option<bool>,
    id: Option<i64>,
    message: Option<String>,
    /// Stop only if this expression is true.
    condition: Option<String>,
    /// Stop only if the hit count satisfies this (e.g. `5`, `>= 5`; the format belongs to the adapter).
    hit_condition: Option<String>,
    /// Logpoint: this message is printed (`{expression}` evaluated) instead of stopping.
    log_message: Option<String>,
}

impl Bp {
    fn new(line: usize) -> Self {
        Self { line, verified: None, id: None, message: None, condition: None, hit_condition: None, log_message: None }
    }

    fn field_mut(&mut self, field: BpField) -> &mut Option<String> {
        match field {
            BpField::Condition => &mut self.condition,
            BpField::HitCount => &mut self.hit_condition,
            BpField::LogMessage => &mut self.log_message,
        }
    }

    fn kind(&self) -> BreakpointKind {
        match (&self.log_message, &self.condition, &self.hit_condition) {
            (Some(_), ..) => BreakpointKind::Log,
            (None, None, None) => BreakpointKind::Plain,
            _ => BreakpointKind::Conditional,
        }
    }

    /// Description for the tooltip and the Breakpoints list: condition, hit count, log message.
    fn detail(&self) -> Option<String> {
        let parts: Vec<String> = [("Condition", &self.condition), ("Hit Count", &self.hit_condition), ("Log Message", &self.log_message)]
            .into_iter()
            .filter_map(|(label, v)| Some(format!("{label}: {}", v.as_ref()?)))
            .collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

/// Part of a breakpoint edited via an input (gutter menu and the Breakpoints list).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BpField {
    Condition,
    HitCount,
    LogMessage,
}

/// Set `field` of the breakpoint at `line` to `text` (empty = removed); the breakpoint is created first
/// if there is none on that line.
fn set_field(list: &mut Vec<Bp>, line: usize, field: BpField, text: &str) {
    let i = match list.iter().position(|b| b.line == line) {
        Some(i) => i,
        None => {
            let i = list.partition_point(|b| b.line < line);
            list.insert(i, Bp::new(line));
            i
        }
    };
    let text = text.trim();
    *list[i].field_mut(field) = (!text.is_empty()).then(|| text.to_string());
}

/// Add a breakpoint at `line`, or remove it if it already exists. `true` = added.
fn toggle(list: &mut Vec<Bp>, line: usize) -> bool {
    match list.iter().position(|b| b.line == line) {
        Some(i) => {
            list.remove(i);
            false
        }
        None => {
            let i = list.partition_point(|b| b.line < line);
            list.insert(i, Bp::new(line));
            true
        }
    }
}

/// Apply a `setBreakpoints` answer (same order as sent). The adapter may
/// move a breakpoint to another line; duplicates that arise from that are dropped. Answers for
/// a list that has changed since (different count) are ignored: the next request is what counts.
fn apply_verified(list: &mut Vec<Bp>, result: &[dap::Breakpoint]) {
    if list.len() != result.len() {
        return;
    }
    for (bp, r) in list.iter_mut().zip(result) {
        bp.verified = Some(r.verified);
        bp.id = r.id;
        bp.message = r.message.clone();
        if let Some(line) = r.line.filter(|l| *l > 0) {
            bp.line = line as usize - 1;
        }
    }
    list.sort_by_key(|b| b.line);
    list.dedup_by_key(|b| b.line);
}

fn source_breakpoints(list: &[Bp]) -> Vec<SourceBreakpoint> {
    list.iter()
        .map(|b| SourceBreakpoint {
            line: b.line as u32 + 1,
            condition: b.condition.clone(),
            hit_condition: b.hit_condition.clone(),
            log_message: b.log_message.clone(),
        })
        .collect()
}

/// Files whose breakpoints now differ from what was sent (`sent`), including
/// files whose breakpoints were all removed.
fn changed_paths(breakpoints: &BTreeMap<PathBuf, Vec<Bp>>, sent: &BTreeMap<PathBuf, Vec<SourceBreakpoint>>) -> Vec<PathBuf> {
    let paths: std::collections::BTreeSet<&PathBuf> = sent.keys().chain(breakpoints.keys()).collect();
    paths
        .into_iter()
        .filter(|p| {
            let now = breakpoints.get(*p).map(|l| source_breakpoints(l)).unwrap_or_default();
            sent.get(*p).map_or(&[][..], Vec::as_slice) != now.as_slice()
        })
        .cloned()
        .collect()
}

/// Color (theme key) of adapter output per `category` of the `output` event.
fn console_key(category: &str) -> &'static str {
    match category {
        "stderr" | "important" => "errorForeground",
        "console" => "descriptionForeground",
        _ => "terminal.foreground",
    }
}

/// One row of the variable tree.
#[derive(Clone, Debug, PartialEq)]
struct VarRow {
    depth: usize,
    name: String,
    value: String,
    /// > 0: can be expanded.
    reference: i64,
    scope: bool,
}

/// Flatten scopes → variables → expanded children into display rows. Children not loaded yet
/// (absent from `children`) have no rows yet.
fn variable_rows(scopes: &[dap::Scope], children: &HashMap<i64, Vec<Variable>>, expanded: &HashSet<i64>) -> Vec<VarRow> {
    fn push(out: &mut Vec<VarRow>, reference: i64, depth: usize, children: &HashMap<i64, Vec<Variable>>, expanded: &HashSet<i64>) {
        for v in children.get(&reference).into_iter().flatten() {
            let r = v.variables_reference;
            out.push(VarRow { depth, name: v.name.clone(), value: v.value.clone(), reference: r, scope: false });
            if r > 0 && depth < MAX_DEPTH && expanded.contains(&r) {
                push(out, r, depth + 1, children, expanded);
            }
        }
    }
    let mut out = Vec::new();
    for s in scopes {
        let r = s.variables_reference;
        out.push(VarRow { depth: 0, name: s.name.clone(), value: String::new(), reference: r, scope: true });
        if expanded.contains(&r) {
            push(&mut out, r, 1, children, expanded);
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum RunState {
    /// `initialize`/`launch` not finished yet.
    Starting,
    Running,
    Stopped,
}

/// Execution command for the stopped thread.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Step {
    Continue,
    Over,
    Into,
    Out,
    Pause,
}

impl Step {
    fn command(self) -> &'static str {
        match self {
            Step::Continue => "continue",
            Step::Over => "next",
            Step::Into => "stepIn",
            Step::Out => "stepOut",
            Step::Pause => "pause",
        }
    }
}

struct Session {
    id: u64,
    client: Arc<dap::Client>,
    adapter: dap::AdapterCommand,
    /// The resolved configuration; reused on restart.
    config: LaunchConfig,
    root: PathBuf,
    state: RunState,
    threads: Vec<dap::Thread>,
    /// Frames per thread already requested.
    frames: HashMap<i64, Vec<StackFrame>>,
    /// The thread that last stopped and its selected frame.
    thread: Option<i64>,
    frame: Option<i64>,
    scopes: Vec<dap::Scope>,
    /// Variables already loaded per `variablesReference`.
    children: HashMap<i64, Vec<Variable>>,
    expanded: HashSet<i64>,
    /// File and line (0-based) of the selected frame, highlighted in the editor.
    location: Option<(PathBuf, usize)>,
    /// Last stop reason (`breakpoint`, `step`, ...).
    reason: String,
    /// Increases whenever the stop position changes; adapter answers for an old position are ignored.
    stop_seq: u64,
    _events: Task<()>,
    _start: Task<()>,
}

impl Session {
    /// The program runs again: everything derived from the stop position no longer applies.
    fn clear_stop(&mut self) {
        self.stop_seq += 1;
        self.frames.clear();
        self.frame = None;
        self.scopes.clear();
        self.children.clear();
        self.expanded.clear();
        self.location = None;
    }
}

/// Append `text` to `lines`; the first piece continues the last line if that line is
/// still open with the same color. Returns the color of the line now open.
fn append_output(lines: &mut Vec<ConsoleLine>, open: Option<&'static str>, text: &str, key: &'static str) -> Option<&'static str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    for (i, part) in body.split('\n').enumerate() {
        let part = part.trim_end_matches('\r');
        match lines.last_mut() {
            Some(last) if i == 0 && open == Some(key) => last.text.push_str(part),
            _ => lines.push(ConsoleLine { text: part.to_string(), key }),
        }
    }
    (!text.ends_with('\n')).then_some(key)
}

pub(super) struct ConsoleLine {
    text: String,
    key: &'static str,
}

pub(super) struct DebugState {
    /// Breakpoints per absolute path, sorted by line.
    breakpoints: BTreeMap<PathBuf, Vec<Bp>>,
    session: Option<Session>,
    next_id: u64,
    /// The adapter is being started (before the session exists).
    launching: bool,
    configs: Vec<LaunchConfig>,
    config_error: Option<String>,
    selected: usize,
    config_menu: bool,
    /// Collapsed sections: Variables, Call Stack, Breakpoints.
    collapsed: [bool; 3],
    console: Vec<ConsoleLine>,
    /// Color of the last console line if that line doesn't end with `\n` yet.
    open: Option<&'static str>,
    console_scroll: UniformListScrollHandle,
    pub(super) console_input: Entity<EditorView>,
}

impl DebugState {
    pub(super) fn new(console_input: Entity<EditorView>) -> Self {
        Self {
            breakpoints: BTreeMap::new(),
            session: None,
            next_id: 0,
            launching: false,
            configs: Vec::new(),
            config_error: None,
            selected: 0,
            config_menu: false,
            collapsed: [false; 3],
            console: Vec::new(),
            open: None,
            console_scroll: UniformListScrollHandle::new(),
            console_input,
        }
    }

    /// There is a debug session (status bar changes color, toolbar shown).
    pub(super) fn is_active(&self) -> bool {
        self.session.is_some()
    }

    fn session_mut(&mut self, id: u64) -> Option<&mut Session> {
        self.session.as_mut().filter(|s| s.id == id)
    }

    /// Session `id` that is still stopped at position `stop_seq`.
    fn stopped_session(&mut self, id: u64, stop_seq: u64) -> Option<&mut Session> {
        self.session_mut(id).filter(|s| s.state == RunState::Stopped && s.stop_seq == stop_seq)
    }

    /// A whole message (always starts on a new line).
    fn push_console(&mut self, text: &str, key: &'static str) {
        self.open = None;
        self.push_output(&format!("{text}\n"), key);
    }

    /// Adapter output: `print` may arrive in pieces, so a piece without a trailing `\n`
    /// is continued by the next piece with the same color.
    fn push_output(&mut self, text: &str, key: &'static str) {
        self.open = append_output(&mut self.console, self.open, text, key);
        if self.console.len() > CONSOLE_LINES {
            self.console.drain(..self.console.len() - CONSOLE_LINES);
        }
        self.console_scroll.scroll_to_item(self.console.len().saturating_sub(1), ScrollStrategy::Bottom);
    }
}

impl Workspace {
    /// Debug working folder: the project folder, or the active file's folder if there is no project.
    fn debug_root(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let active = self.active_view().and_then(|v| v.read(cx).editor.path());
        self.project.as_ref().map(|p| p.root.clone()).or_else(|| active?.parent().map(Path::to_path_buf))
    }

    fn active_path(&self, cx: &Context<Self>) -> Option<PathBuf> {
        self.active_view().and_then(|v| v.read(cx).editor.path())
    }

    pub(super) fn reload_launch_configs(&mut self) {
        let d = &mut self.debug;
        match self.project.as_ref().map(|p| dap::load_launch_json(&p.root)) {
            Some(Ok(configs)) => (d.configs, d.config_error) = (configs, None),
            Some(Err(e)) => (d.configs, d.config_error) = (Vec::new(), Some(format!("Invalid launch.json: {e:#}"))),
            None => (d.configs, d.config_error) = (Vec::new(), None),
        }
        d.selected = d.selected.min(d.configs.len().saturating_sub(1));
    }

    /// Ctrl+Shift+D: open the Run and Debug view.
    pub(super) fn show_debug(&mut self, cx: &mut Context<Self>) {
        self.reload_launch_configs();
        self.show_sidebar(SidebarView::Debug, cx);
    }

    /// launch.json changed on disk: reload the configuration list.
    pub(super) fn debug_files_changed(&mut self, paths: &[PathBuf]) {
        if let Some(project) = &self.project
            && paths.contains(&dap::launch_json_path(&project.root))
        {
            self.reload_launch_configs();
        }
    }

    /// An error that stops debugging (adapter missing, etc.): status bar, Output, and Debug Console.
    #[track_caller]
    fn debug_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.debug.push_console(&message, "errorForeground");
        self.show_message(format!("Debug: {message}"), cx);
    }

    fn console_log(&mut self, message: &str, key: &'static str, cx: &mut Context<Self>) {
        self.debug.push_console(message, key);
        cx.notify();
    }

    /// F5: start debugging with the selected configuration, or continue if stopped.
    pub(super) fn debug_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = &self.debug.session {
            if s.state == RunState::Stopped {
                self.debug_step(Step::Continue, cx);
            }
            return;
        }
        if self.debug.launching {
            return;
        }
        let Some(root) = self.debug_root(cx) else {
            return self.show_message("Debug: open a folder or file first.".into(), cx);
        };
        let active = self.active_path(cx);
        self.reload_launch_configs();
        if let Some(e) = self.debug.config_error.clone() {
            return self.debug_error(e, cx);
        }
        let config = match self.debug.configs.get(self.debug.selected) {
            Some(config) => config.clone(),
            // Without launch.json: use a template configuration for the active file type, if recognized.
            None => match dap::parse_launch_json(&dap::launch_template(active.as_deref())).unwrap_or_default().as_slice() {
                [only] => only.clone(),
                _ => {
                    self.show_sidebar(SidebarView::Debug, cx);
                    return self.show_message(
                        "Debug: no .vscode/launch.json found and the active file type is not recognized. Create a launch.json in the Run and Debug view."
                            .into(),
                        cx,
                    );
                }
            },
        };
        let vars = dap::Variables { workspace_folder: root.clone(), file: active };
        match config.resolve(&vars) {
            Ok(config) => self.launch_session(config, root, window, cx),
            Err(e) => self.debug_error(format!("{e:#}"), cx),
        }
    }

    /// Start the adapter for `config` (already resolved) then start its session.
    pub(super) fn launch_session(&mut self, config: LaunchConfig, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !self.trusted {
            return self.ask_trust(window, cx);
        }
        let adapter = match dap::resolve_adapter(&config.type_, &self.settings.debug_adapters) {
            Ok(adapter) => adapter,
            Err(e) => return self.debug_error(format!("{e:#}"), cx),
        };
        if let Err(hint) = adapter.check() {
            return self.debug_error(hint, cx);
        }
        self.debug.console.clear();
        let command = std::iter::once(adapter.command.as_str()).chain(adapter.args.iter().map(String::as_str)).collect::<Vec<_>>();
        self.debug.push_console(&format!("Starting \"{}\" via `{}`", config.name, command.join(" ")), "descriptionForeground");
        self.debug.launching = true;
        self.show_panel(PanelTab::DebugConsole, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let started = {
                let (adapter, root) = (adapter.clone(), root.clone());
                cx.background_executor().spawn(async move { adapter.start(Some(&root)) }).await
            };
            this.update_in(cx, |this, window, cx| {
                this.debug.launching = false;
                match started {
                    Ok((client, events)) => this.begin_session(client, events, adapter, config, root, window, cx),
                    Err(e) => this.debug_error(format!("{e:#}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_session(
        &mut self,
        client: dap::Client,
        mut events: dap::Events,
        adapter: dap::AdapterCommand,
        config: LaunchConfig,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debug.next_id += 1;
        let id = self.debug.next_id;
        let client = Arc::new(client);
        let sent: BTreeMap<PathBuf, Vec<SourceBreakpoint>> =
            self.debug.breakpoints.iter().map(|(path, list)| (path.clone(), source_breakpoints(list))).collect();
        let events_task = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let closed = event == dap::Event::Closed;
                let ok = this.update_in(cx, |this, window, cx| this.debug_event(id, event, window, cx)).is_ok();
                if closed || !ok {
                    break;
                }
            }
        });
        let start_task = {
            let (client, config) = (client.clone(), config.clone());
            cx.spawn(async move |this, cx| {
                let result = client.start(&config, &sent, None).await;
                this.update(cx, |this, cx| this.session_started(id, result, sent, cx)).ok();
            })
        };
        self.debug.session = Some(Session {
            id,
            client,
            adapter,
            config,
            root,
            state: RunState::Starting,
            threads: Vec::new(),
            frames: HashMap::new(),
            thread: None,
            frame: None,
            scopes: Vec::new(),
            children: HashMap::new(),
            expanded: HashSet::new(),
            location: None,
            reason: String::new(),
            stop_seq: 0,
            _events: events_task,
            _start: start_task,
        });
        cx.notify();
    }

    fn session_started(
        &mut self,
        id: u64,
        result: anyhow::Result<BTreeMap<PathBuf, Vec<dap::Breakpoint>>>,
        sent: BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.debug.session_mut(id) else { return };
        match result {
            Ok(verified) => {
                if session.state == RunState::Starting {
                    session.state = RunState::Running;
                }
                // Breakpoints changed while the session was starting have not been sent yet. Computed before
                // the answer is applied: an answer for the old list must not overwrite the new list.
                let changed = changed_paths(&self.debug.breakpoints, &sent);
                for (path, list) in verified {
                    if !changed.contains(&path)
                        && let Some(bps) = self.debug.breakpoints.get_mut(&path)
                    {
                        apply_verified(bps, &list);
                    }
                }
                for path in changed {
                    self.send_breakpoints(&path, cx);
                }
            }
            Err(e) => {
                let mut message = format!("failed to start session: {e:#}");
                // An adapter that stops immediately usually means it isn't installed (e.g. the debugpy module).
                if message.contains("exited") {
                    message = format!("{message}. {}", session.adapter.install_hint());
                }
                self.debug_error(message, cx);
                self.end_session(cx);
            }
        }
        cx.notify();
    }

    /// End the session: the adapter is disconnected in the background. A launched program is stopped too;
    /// an attached program is left running (like Disconnect in VS Code).
    fn end_session(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.debug.session.take() {
            let client = session.client;
            // Other tasks only hold a `Weak` (the start task is cancelled along with the rest of `session`), so
            // this is the last Arc: dropping it kills the adapter process if `disconnect` isn't answered.
            let disconnect = client.disconnect(session.config.request != "attach");
            let executor = cx.background_executor().clone();
            let timer = executor.timer(Duration::from_secs(2));
            executor
                .spawn(async move {
                    futures::future::select(Box::pin(disconnect), timer).await;
                    drop(client);
                })
                .detach();
            self.debug.push_console("Debug session ended.", "descriptionForeground");
        }
        for bp in self.debug.breakpoints.values_mut().flatten() {
            (bp.verified, bp.id, bp.message) = (None, None, None);
        }
        cx.notify();
    }

    fn debug_event(&mut self, id: u64, event: dap::Event, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.debug.session_mut(id) else { return };
        match event {
            dap::Event::Output { category, output } => {
                if category != "telemetry" {
                    self.debug.push_output(&output, console_key(&category));
                }
            }
            dap::Event::Stopped { reason, thread_id, .. } => {
                session.state = RunState::Stopped;
                session.reason = reason;
                session.thread = thread_id.or(session.thread);
                session.clear_stop();
                self.fetch_stack(id, window, cx);
            }
            dap::Event::Continued { .. } => {
                session.state = RunState::Running;
                session.clear_stop();
            }
            dap::Event::Thread { reason, thread_id } => match reason.as_str() {
                "started" if !session.threads.iter().any(|t| t.id == thread_id) => {
                    session.threads.push(dap::Thread { id: thread_id, name: format!("Thread {thread_id}") });
                }
                "exited" => session.threads.retain(|t| t.id != thread_id),
                _ => {}
            },
            dap::Event::Breakpoint { breakpoint, .. } => {
                let found = self.debug.breakpoints.values_mut().flatten().find(|b| b.id.is_some() && b.id == breakpoint.id);
                if let Some(bp) = found {
                    bp.verified = Some(breakpoint.verified);
                    bp.message = breakpoint.message;
                    if let Some(line) = breakpoint.line.filter(|l| *l > 0) {
                        bp.line = line as usize - 1;
                    }
                }
            }
            dap::Event::Exited { exit_code } => {
                self.debug.push_console(&format!("Program exited with code {exit_code}."), "descriptionForeground");
            }
            dap::Event::Terminated | dap::Event::Closed => self.end_session(cx),
            dap::Event::Initialized | dap::Event::Other { .. } => {}
        }
        cx.notify();
    }

    /// The program stopped: fetch the thread list and the stack of the stopped thread, then pick the
    /// topmost frame that has a file.
    fn fetch_stack(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.debug.session_mut(id) else { return };
        let (client, thread, seq) = (Arc::downgrade(&session.client), session.thread, session.stop_seq);
        cx.spawn_in(window, async move |this, cx| {
            let Some(request) = client.upgrade().map(|c| c.threads()) else { return };
            let threads = request.await.unwrap_or_default();
            let thread = thread.or(threads.first().map(|t| t.id));
            // The Arc is only borrowed to build the request, not held while waiting.
            let frames = match thread {
                Some(t) => match client.upgrade().map(|c| c.stack_trace(t)) {
                    Some(request) => request.await,
                    None => return,
                },
                None => Ok(Vec::new()),
            };
            this.update_in(cx, |this, window, cx| {
                // The program is running again (Continue/Step pressed before the answer arrived): stale.
                let Some(session) = this.debug.stopped_session(id, seq) else { return };
                if !threads.is_empty() {
                    session.threads = threads;
                }
                session.thread = thread;
                match frames {
                    Ok(frames) => {
                        let top = frames.iter().find(|f| frame_path(f).is_some()).or(frames.first()).cloned();
                        if let Some(t) = thread {
                            session.frames.insert(t, frames);
                        }
                        if let Some(frame) = top {
                            this.select_frame(id, frame, window, cx);
                        }
                    }
                    Err(e) => this.debug.push_console(&format!("stackTrace failed: {e:#}"), "errorForeground"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Make `frame` the selected frame: open its file at that line, then load its scopes (the first
    /// scope that isn't expensive is expanded right away, like VS Code).
    fn select_frame(&mut self, id: u64, frame: StackFrame, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.debug.session_mut(id) else { return };
        session.frame = Some(frame.id);
        session.scopes.clear();
        session.children.clear();
        session.expanded.clear();
        let path = frame_path(&frame);
        session.location = path.clone().map(|p| (p, frame.line.saturating_sub(1) as usize));
        let (client, seq) = (Arc::downgrade(&session.client), session.stop_seq);
        if let Some(path) = path {
            self.open_path(path, window, cx);
        }
        let frame_id = frame.id;
        cx.spawn(async move |this, cx| {
            let Some(request) = client.upgrade().map(|c| c.scopes(frame_id)) else { return };
            let scopes = match request.await {
                Ok(scopes) => scopes,
                Err(e) => {
                    let message = format!("scopes failed: {e:#}");
                    this.update(cx, |this, cx| {
                        if this.debug.stopped_session(id, seq).is_some() {
                            this.console_log(&message, "errorForeground", cx);
                        }
                    })
                    .ok();
                    return;
                }
            };
            let first = scopes.iter().find(|s| !s.expensive && s.variables_reference > 0).map(|s| s.variables_reference);
            let vars = match first.and_then(|r| client.upgrade().map(|c| c.variables(r))) {
                Some(request) => request.await.ok(),
                None => None,
            };
            this.update(cx, |this, cx| {
                let Some(session) = this.debug.stopped_session(id, seq).filter(|s| s.frame == Some(frame_id)) else { return };
                session.scopes = scopes;
                if let (Some(r), Some(vars)) = (first, vars) {
                    session.children.insert(r, vars);
                    session.expanded.insert(r);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Expand/collapse a variable; its children are requested from the adapter on first expand.
    fn toggle_variable(&mut self, reference: i64, cx: &mut Context<Self>) {
        let Some(session) = self.debug.session.as_mut() else { return };
        if !session.expanded.remove(&reference) {
            session.expanded.insert(reference);
            if !session.children.contains_key(&reference) {
                let (id, seq, request) = (session.id, session.stop_seq, session.client.variables(reference));
                cx.spawn(async move |this, cx| {
                    let result = request.await;
                    this.update(cx, |this, cx| {
                        let Some(s) = this.debug.stopped_session(id, seq) else { return };
                        match result {
                            Ok(vars) => {
                                s.children.insert(reference, vars);
                            }
                            Err(e) => this.debug.push_console(&format!("variables failed: {e:#}"), "errorForeground"),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// Continue/step/pause for the stopped thread (or the first thread).
    pub(super) fn debug_step(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(session) = self.debug.session.as_mut() else {
            return self.show_message("Debug: no active debug session.".into(), cx);
        };
        let allowed = match step {
            Step::Pause => session.state == RunState::Running,
            _ => session.state == RunState::Stopped,
        };
        if !allowed {
            return;
        }
        let thread = session.thread.or(session.threads.first().map(|t| t.id));
        let client = Arc::downgrade(&session.client);
        if step != Step::Pause {
            session.state = RunState::Running;
            session.clear_stop();
        }
        cx.spawn(async move |this, cx| {
            let thread = match thread {
                Some(t) => Some(t),
                None => {
                    let Some(request) = client.upgrade().map(|c| c.threads()) else { return };
                    request.await.ok().and_then(|t| t.first().map(|t| t.id))
                }
            };
            let result = match thread {
                Some(t) => {
                    let Some(request) = client.upgrade().map(|c| c.request(step.command(), json!({"threadId": t}))) else {
                        return;
                    };
                    request.await.map(drop)
                }
                None => Err(anyhow::anyhow!("no thread")),
            };
            if let Err(e) = result {
                let message = format!("{} failed: {e:#}", step.command());
                this.update(cx, |this, cx| this.console_log(&message, "errorForeground", cx)).ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// Shift+F5: stop the session (a launched program is killed too).
    pub(super) fn debug_stop(&mut self, cx: &mut Context<Self>) {
        if self.debug.session.is_some() {
            self.end_session(cx);
        }
    }

    /// Ctrl+Shift+F5: stop then start again with the same configuration.
    pub(super) fn debug_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.debug.session else {
            return self.debug_start(window, cx);
        };
        let (config, root) = (session.config.clone(), session.root.clone());
        self.end_session(cx);
        self.launch_session(config, root, window, cx);
    }

    /// Gutter click or F9: set/remove a breakpoint then send it to the running session.
    pub(super) fn toggle_breakpoint_at(&mut self, path: PathBuf, line: usize, cx: &mut Context<Self>) {
        let list = self.debug.breakpoints.entry(path.clone()).or_default();
        toggle(list, line);
        if list.is_empty() {
            self.debug.breakpoints.remove(&path);
        }
        self.send_breakpoints(&path, cx);
        cx.notify();
    }

    /// F9 on the cursor line of the active editor.
    pub(super) fn toggle_breakpoint_action(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let editor = &view.read(cx).editor;
        let Some(path) = editor.path() else {
            return self.show_message("Debug: save the file before adding a breakpoint.".into(), cx);
        };
        let line = editor.buffer().char_to_line(editor.primary().head);
        self.toggle_breakpoint_at(path, line, cx);
    }

    /// Context menu of the gutter for line `line` in editor `view`.
    pub(super) fn gutter_menu(&self, view: &Entity<EditorView>, line: usize, window: &Window, cx: &Context<Self>) -> Vec<MenuEntry> {
        let path = view.read(cx).editor.path();
        let has = path.as_ref().and_then(|p| self.debug.breakpoints.get(p)).is_some_and(|list| list.iter().any(|b| b.line == line));
        let key = self.shortcut(window, &super::ToggleBreakpoint);
        let toggle = path.clone();
        let mut entries = vec![item(if has { "Remove Breakpoint" } else { "Add Breakpoint" }, key, move |this, _, cx| match &toggle {
            Some(path) => this.toggle_breakpoint_at(path.clone(), line, cx),
            None => this.show_message("Debug: save the file before adding a breakpoint.".into(), cx),
        })];
        let fields: &[(&str, BpField)] = match has {
            true => &[("Edit Condition…", BpField::Condition), ("Edit Hit Count…", BpField::HitCount), ("Edit Log Message…", BpField::LogMessage)],
            false => &[("Add Conditional Breakpoint…", BpField::Condition), ("Add Logpoint…", BpField::LogMessage)],
        };
        for &(label, field) in fields {
            let path = path.clone();
            entries.push(item(label, None, move |this, window, cx| match &path {
                Some(path) => this.show_breakpoint_input(path.clone(), line, field, window, cx),
                None => this.show_message("Debug: save the file before adding a breakpoint.".into(), cx),
            }));
        }
        if !self.debug.breakpoints.is_empty() {
            entries.push(None);
            entries.push(item("Remove All Breakpoints", None, |this, _, cx| this.remove_all_breakpoints(cx)));
        }
        entries
    }

    /// Context menu of a Breakpoints list row.
    pub(super) fn breakpoint_menu(&self, path: &Path, line: usize) -> Vec<MenuEntry> {
        let (open, remove) = (path.to_path_buf(), path.to_path_buf());
        let edit = |label: &str, field: BpField| {
            let path = path.to_path_buf();
            item(label.to_string(), None, move |this, window, cx| this.show_breakpoint_input(path.clone(), line, field, window, cx))
        };
        vec![
            item("Go to Breakpoint", None, move |this, window, cx| {
                this.open_location(open.clone(), &json!({"start": {"line": line, "character": 0}}), window, cx)
            }),
            None,
            edit("Edit Condition…", BpField::Condition),
            edit("Edit Hit Count…", BpField::HitCount),
            edit("Edit Log Message…", BpField::LogMessage),
            None,
            item("Remove Breakpoint", None, move |this, _, cx| this.toggle_breakpoint_at(remove.clone(), line, cx)),
            item("Remove All Breakpoints", None, |this, _, cx| this.remove_all_breakpoints(cx)),
        ]
    }

    /// Current value of `field` of breakpoint `path`:`line`.
    pub(super) fn breakpoint_field(&mut self, path: &Path, line: usize, field: BpField) -> Option<String> {
        self.debug.breakpoints.get_mut(path)?.iter_mut().find(|b| b.line == line)?.field_mut(field).clone()
    }

    /// Save `field` of breakpoint `path`:`line` from the input (empty = removed) then send it to the session.
    pub(super) fn set_breakpoint_field(&mut self, path: PathBuf, line: usize, field: BpField, text: &str, cx: &mut Context<Self>) {
        set_field(self.debug.breakpoints.entry(path.clone()).or_default(), line, field, text);
        self.send_breakpoints(&path, cx);
        cx.notify();
    }

    /// The session's call stack as text (for Copy Call Stack).
    pub(super) fn call_stack_text(&self) -> String {
        self.debug.session.as_ref().map_or_else(String::new, |s| call_stack_text(&s.threads, &s.frames))
    }

    fn remove_all_breakpoints(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = std::mem::take(&mut self.debug.breakpoints).into_keys().collect();
        for path in paths {
            self.send_breakpoints(&path, cx);
        }
        cx.notify();
    }

    /// Send the full breakpoint list of `path` to the session (while the session is starting, `Client::start`
    /// sends it; changes in between are followed up by `session_started`).
    fn send_breakpoints(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(session) = self.debug.session.as_ref().filter(|s| s.state != RunState::Starting) else { return };
        let list = source_breakpoints(self.debug.breakpoints.get(path).map_or(&[][..], Vec::as_slice));
        let (id, request, path) = (session.id, session.client.set_breakpoints(path, &list), path.to_path_buf());
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                if this.debug.session_mut(id).is_none() {
                    return;
                }
                match result {
                    Ok(result) => {
                        if let Some(list) = this.debug.breakpoints.get_mut(&path) {
                            apply_verified(list, &result);
                        }
                    }
                    Err(e) => this.debug.push_console(&format!("setBreakpoints failed: {e:#}"), "errorForeground"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Pass breakpoints and the stopped frame's line to all editors (called on every render;
    /// views are only redrawn if the value changed).
    pub(super) fn sync_debug_views(&mut self, cx: &mut Context<Self>) {
        let location = self.debug.session.as_ref().and_then(|s| s.location.clone());
        for view in self.views() {
            let Some(path) = view.read(cx).editor.path() else { continue };
            let breakpoints = self
                .debug
                .breakpoints
                .get(&path)
                .map(|list| list.iter().map(|b| (b.line, b.verified.unwrap_or(true), b.kind())).collect())
                .unwrap_or_default();
            let line = location.as_ref().filter(|(p, _)| *p == path).map(|(_, line)| *line);
            view.update(cx, |v, cx| {
                v.set_breakpoints(breakpoints, cx);
                v.set_debug_line(line, cx);
            });
        }
    }

    /// Enter in the Debug Console input: evaluate the expression in the selected frame.
    fn console_submit(&mut self, cx: &mut Context<Self>) {
        let expression = self.debug.console_input.read(cx).text().trim().to_string();
        if expression.is_empty() {
            return;
        }
        self.debug.console_input.update(cx, |input, cx| input.set_text("", cx));
        self.debug.push_console(&format!("> {expression}"), "terminal.ansiBlue");
        let Some(session) = &self.debug.session else {
            return self.console_log("No debug session is running.", "errorForeground", cx);
        };
        let request = session.client.evaluate(&expression, session.frame, "repl");
        cx.spawn(async move |this, cx| {
            let (text, key) = match request.await {
                Ok(r) => (r.result, "terminal.foreground"),
                Err(e) => (format!("{e:#}"), "errorForeground"),
            };
            this.update(cx, |this, cx| this.console_log(&text, key, cx)).ok();
        })
        .detach();
        cx.notify();
    }

    /// Open `.vscode/launch.json`; if missing, create it from a template matching the active file.
    pub(super) fn open_launch_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else {
            return self.show_message("Debug: open a folder first to create a launch.json.".into(), cx);
        };
        let path = dap::launch_json_path(&root);
        if !path.exists() {
            let text = dap::launch_template(self.active_path(cx).as_deref());
            let written = std::fs::create_dir_all(path.parent().unwrap_or(&root)).and_then(|_| platform::write_atomic(&path, text.as_bytes()));
            if let Err(e) = written {
                return self.show_message(format!("Failed to create {}: {e}", path.display()), cx);
            }
        }
        self.reload_launch_configs();
        self.open_path(path, window, cx);
    }

    // ---------- render ----------

    /// Collapsible section header (like Source Control).
    fn debug_section(&self, i: usize, title: &'static str, actions: Vec<AnyElement>, body: impl FnOnce() -> AnyElement, cx: &Context<Self>) -> Div {
        let open = !self.debug.collapsed[i];
        let header = div()
            .id(("debug-section", i))
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(self.sidebar_row()))
            .pl_1()
            .pr_2()
            .cursor_pointer()
            .font_weight(FontWeight::BOLD)
            .text_size(px(11.))
            .child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., self.color("icon.foreground")))
            .child(div().flex_1().child(title))
            .when(open, |d| d.child(div().flex().gap(px(2.)).children(actions)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.debug.collapsed[i] = !this.debug.collapsed[i];
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .border_t_1()
            .border_color(self.hairline())
            .map(|d| if open { d.flex_1() } else { d.flex_none() })
            .child(header)
            .when(open, |d| d.child(div().id(("debug-section-body", i)).flex_1().min_h_0().overflow_y_scroll().child(body())))
    }

    fn debug_row(&self, id: impl Into<gpui::ElementId>, depth: usize) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(22.))
            .pl(px(8. + 12. * depth as f32))
            .pr_2()
            .whitespace_nowrap()
            .overflow_hidden()
            .hover(|s| s.bg(self.color("list.hoverBackground")))
    }

    pub(super) fn render_debug(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let muted = self.color("descriptionForeground");
        let note = |text: String| div().px_4().py_1().text_color(muted).child(text).into_any_element();
        let d = &self.debug;
        let session = d.session.as_ref();

        // Top row: start button + configuration picker, or a prompt to create launch.json.
        let top = if d.configs.is_empty() {
            let button_bg = self.color("button.background");
            let button_fg = self.color("button.foreground");
            let hover = self.color("button.hoverBackground");
            let hint = self.hint("Run and Debug", &super::DebugStart);
            div()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .pt_1()
                .pb_3()
                .child(
                    div()
                        .id("debug-run")
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .h(px(28.))
                        .rounded_md()
                        .cursor_pointer()
                        .bg(button_bg)
                        .text_color(button_fg)
                        .font_weight(FontWeight::MEDIUM)
                        .hover(move |s| s.bg(hover))
                        .child(icon(Icon::Play, 14., button_fg))
                        .child("Run and Debug")
                        .tooltip(self.tooltip(hint))
                        .on_click(cx.listener(|this, _, window, cx| this.debug_start(window, cx))),
                )
                .when_some(d.config_error.clone(), |el, e| el.child(div().text_color(self.color("errorForeground")).child(e)))
                .when(self.project.is_some(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .text_color(muted)
                            .child("To customize Run and Debug,")
                            .child(
                                div()
                                    .id("debug-create-launch")
                                    .cursor_pointer()
                                    .text_color(self.color("textLink.foreground"))
                                    .hover(|s| s.underline())
                                    .child("create a launch.json file.")
                                    .on_click(cx.listener(|this, _, window, cx| this.open_launch_json(window, cx))),
                            ),
                    )
                })
                .into_any_element()
        } else {
            self.render_config_bar(window, cx).into_any_element()
        };

        let variables = self.debug_section(0, "VARIABLES", Vec::new(), || self.render_variables(session, &note, cx), cx);
        let stack = self.debug_section(1, "CALL STACK", Vec::new(), || self.render_call_stack(session, &note, cx), cx);
        let remove_all = self.row_button("debug-remove-all", Icon::Trash, "Remove all breakpoints", cx, |this, _, cx| {
            this.remove_all_breakpoints(cx)
        });
        let actions = if d.breakpoints.is_empty() { Vec::new() } else { vec![remove_all] };
        let breakpoints = self.debug_section(2, "BREAKPOINTS", actions, || self.render_breakpoint_list(&note, cx), cx);
        div().size_full().flex().flex_col().child(top).child(variables).child(stack).child(breakpoints).into_any_element()
    }

    /// Start button, launch.json configuration dropdown, and the open launch.json button.
    fn render_config_bar(&self, _: &Window, cx: &Context<Self>) -> impl IntoElement {
        let d = &self.debug;
        let name = d.configs.get(d.selected).map_or_else(String::new, |c| c.name.clone());
        let start_fg = self.color("debugIcon.startForeground");
        let hover = self.color("toolbar.hoverBackground");
        let menu = d.config_menu.then(|| {
            let mut entries: Vec<MenuEntry> = d
                .configs
                .iter()
                .enumerate()
                .map(|(i, c)| -> MenuEntry {
                    Some((
                        c.name.clone().into(),
                        None,
                        Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                            this.debug.selected = i;
                            this.debug.config_menu = false;
                            cx.notify();
                        }),
                    ))
                })
                .collect();
            entries.push(None);
            entries.push(Some((
                "Open launch.json".into(),
                None,
                Box::new(|this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                    this.debug.config_menu = false;
                    this.open_launch_json(window, cx);
                }),
            )));
            deferred(
                self.menu_list("debug-config-menu", entries, cx)
                    .absolute()
                    .top(px(30.))
                    .left_0()
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.debug.config_menu = false;
                        cx.notify();
                    })),
            )
            .with_priority(2)
        });
        let start_hint = self.hint("Start Debugging", &super::DebugStart);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .mx_3()
            .mb_2()
            .h(px(28.))
            .pl_1()
            .pr_1()
            .rounded_md()
            .border_1()
            .border_color(self.color("input.border"))
            .bg(self.color("input.background"))
            .child(
                div()
                    .id("debug-start")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(icon(Icon::Play, 15., start_fg))
                    .tooltip(self.tooltip(start_hint))
                    .on_click(cx.listener(|this, _, window, cx| this.debug_start(window, cx))),
            )
            .child(
                div()
                    .id("debug-config")
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .h_full()
                    .px_1()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(icon(Icon::ChevronDown, 13., self.color("icon.foreground")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.debug.config_menu = !this.debug.config_menu;
                        cx.notify();
                    }))
                    .children(menu),
            )
            .child(self.row_button("debug-open-launch", Icon::Settings, "Open launch.json", cx, |this, window, cx| {
                this.open_launch_json(window, cx)
            }))
    }

    fn render_variables(&self, session: Option<&Session>, note: &dyn Fn(String) -> AnyElement, cx: &Context<Self>) -> AnyElement {
        let Some(session) = session.filter(|s| s.state == RunState::Stopped) else {
            return note(if self.debug.session.is_some() { "Program is running." } else { "Not debugging." }.into());
        };
        let rows = variable_rows(&session.scopes, &session.children, &session.expanded);
        let fg = self.color("icon.foreground");
        let (name_color, value_color) = (self.color("debugTokenExpression.name"), self.color("debugTokenExpression.value"));
        div()
            .flex()
            .flex_col()
            .children(rows.into_iter().enumerate().map(|(i, row)| {
                let chevron = match (row.reference > 0, session.expanded.contains(&row.reference)) {
                    (false, _) => div().w(px(14.)).flex_none().into_any_element(),
                    (true, open) => icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., fg).flex_none().into_any_element(),
                };
                let reference = row.reference;
                let (name, value) = (row.name.clone(), row.value.clone());
                let base = self
                    .debug_row(("debug-var", i), row.depth)
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        this.open_context_menu(Target::Variable(name.clone(), value.clone()), e.position, cx)
                    }))
                    .child(chevron);
                let base = match row.scope {
                    true => base.font_weight(FontWeight::SEMIBOLD).child(row.name),
                    false => base
                        .child(div().flex_none().text_color(name_color).child(match row.value.is_empty() {
                            true => row.name,
                            false => format!("{}:", row.name),
                        }))
                        .child(div().flex_1().min_w_0().truncate().text_color(value_color).child(row.value.clone()))
                        .tooltip(self.tooltip(row.value.into())),
                };
                base.when(reference > 0, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.toggle_variable(reference, cx)))
                })
            }))
            .into_any_element()
    }

    fn render_call_stack(&self, session: Option<&Session>, note: &dyn Fn(String) -> AnyElement, cx: &Context<Self>) -> AnyElement {
        let Some(session) = session else { return note("Not debugging.".into()) };
        if session.threads.is_empty() {
            return note(if session.state == RunState::Starting { "Starting…" } else { "Running…" }.into());
        }
        let muted = self.color("descriptionForeground");
        let selected = self.color("list.inactiveSelectionBackground");
        let mut rows: Vec<AnyElement> = Vec::new();
        for thread in &session.threads {
            let stopped_here = session.state == RunState::Stopped && session.thread == Some(thread.id);
            let status = if stopped_here { format!("PAUSED ON {}", session.reason.to_uppercase()) } else { "RUNNING".into() };
            rows.push(
                self.debug_row(SharedString::from(format!("debug-thread-{}", thread.id)), 0)
                    .child(icon(Icon::ChevronDown, 14., self.color("icon.foreground")))
                    .child(div().flex_1().min_w_0().truncate().child(thread.name.clone()))
                    .child(div().flex_none().text_size(px(10.)).text_color(muted).child(status))
                    .into_any_element(),
            );
            for frame in session.frames.get(&thread.id).into_iter().flatten() {
                let file = |p: &String| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned());
                let location = frame.source.as_ref().and_then(|s| s.path.as_ref().and_then(file).or(s.name.clone())).unwrap_or_default();
                let active = session.frame == Some(frame.id);
                let (id, frame_clone) = (session.id, frame.clone());
                rows.push(
                    self.debug_row(SharedString::from(format!("debug-frame-{}", frame.id)), 1)
                        .cursor_pointer()
                        .when(active, |d| d.bg(selected))
                        .child(div().flex_1().min_w_0().truncate().child(frame.name.clone()))
                        .child(div().flex_none().text_size(px(12.)).text_color(muted).child(format!("{location}:{}", frame.line)))
                        .on_click(cx.listener(move |this, _, window, cx| this.select_frame(id, frame_clone.clone(), window, cx)))
                        .into_any_element(),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                this.open_context_menu(Target::CallStack, e.position, cx)
            }))
            .children(rows)
            .into_any_element()
    }

    fn render_breakpoint_list(&self, note: &dyn Fn(String) -> AnyElement, cx: &Context<Self>) -> AnyElement {
        if self.debug.breakpoints.is_empty() {
            return note("Click the gutter left of a line number, or press F9, to add a breakpoint.".into());
        }
        let muted = self.color("descriptionForeground");
        let mut rows: Vec<AnyElement> = Vec::new();
        for (path, list) in &self.debug.breakpoints {
            let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let dir = path.parent().and_then(|p| self.project.as_ref().map_or(Some(p), |pr| p.strip_prefix(&pr.root).ok())).map(|p| p.display().to_string());
            let glyph = file_icon(path);
            for bp in list {
                let n = rows.len();
                let group = SharedString::from(format!("debug-bp-{n}"));
                let color = match bp.verified {
                    Some(false) => self.color("debugIcon.breakpointUnverifiedForeground"),
                    _ => self.color("debugIcon.breakpointForeground"),
                };
                let (open_path, remove_path, menu_path, line) = (path.clone(), path.clone(), path.clone(), bp.line);
                let tip = [bp.message.clone(), bp.detail()].into_iter().flatten().collect::<Vec<_>>().join("\n");
                let tip = if tip.is_empty() { format!("{}:{}", path.display(), bp.line + 1) } else { tip };
                let shape = match bp.kind() {
                    // Logpoint: a small square (a div can't be rotated into a diamond like in the gutter).
                    BreakpointKind::Log => div().size(px(8.)).rounded(px(1.5)),
                    _ => div().size(px(9.)).rounded_full(),
                };
                rows.push(
                    self.debug_row(("debug-bp", n), 0)
                        .group(group.clone())
                        .cursor_pointer()
                        .child(shape.flex_none().bg(color))
                        .child(glyph.element(self.sidebar_icon()))
                        .child(div().flex_none().child(name.clone()))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(muted).child(dir.clone().unwrap_or_default()))
                        .child(div().flex_none().opacity(0.).group_hover(group, |s| s.opacity(1.)).child(self.row_button(
                            ("debug-bp-remove", n),
                            Icon::X,
                            "Remove breakpoint",
                            cx,
                            move |this, _, cx| this.toggle_breakpoint_at(remove_path.clone(), line, cx),
                        )))
                        .child(div().flex_none().text_size(px(12.)).text_color(muted).child((bp.line + 1).to_string()))
                        .tooltip(self.tooltip(tip.into()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_location(open_path.clone(), &json!({"start": {"line": line, "character": 0}}), window, cx)
                        }))
                        .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.open_context_menu(Target::Breakpoint(menu_path.clone(), line), e.position, cx)
                        }))
                        .into_any_element(),
                );
            }
        }
        div().flex().flex_col().children(rows).into_any_element()
    }

    /// Debug toolbar floating above the editor area while there is a session.
    pub(super) fn render_debug_toolbar(&self, _: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.debug.session.as_ref()?;
        let stopped = session.state == RunState::Stopped;
        let hover = self.color("toolbar.hoverBackground");
        let button = |id: &'static str, glyph: Icon, color: &str, tip: super::chrome::Tip, enabled: bool, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded_md()
                .child(icon(glyph, 16., self.color(color)))
                .tooltip(self.tooltip(tip))
                .map(|d| match enabled {
                    true => d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _, window, cx| run(this, window, cx))),
                    false => d.opacity(0.4),
                })
        };
        let continue_or_pause = match stopped {
            true => button("debug-continue", Icon::Continue, "debugIcon.continueForeground", self.hint("Continue", &super::DebugContinue), true, |this, _, cx| {
                this.debug_step(Step::Continue, cx)
            }),
            false => button(
                "debug-pause",
                Icon::Pause,
                "debugIcon.continueForeground",
                self.hint("Pause", &super::DebugPause),
                session.state == RunState::Running,
                |this, _, cx| this.debug_step(Step::Pause, cx),
            ),
        };
        let toolbar = div()
            .occlude()
            .flex()
            .items_center()
            .gap(px(2.))
            .h(px(32.))
            .px(px(4.))
            .rounded_md()
            .border_1()
            .border_color(self.color("widget.border"))
            .bg(self.color("debugToolBar.background"))
            .shadow_md()
            .child(continue_or_pause)
            .child(button("debug-step-over", Icon::StepOver, "debugIcon.continueForeground", self.hint("Step Over", &super::DebugStepOver), stopped, |this, _, cx| {
                this.debug_step(Step::Over, cx)
            }))
            .child(button("debug-step-into", Icon::StepInto, "debugIcon.continueForeground", self.hint("Step Into", &super::DebugStepInto), stopped, |this, _, cx| {
                this.debug_step(Step::Into, cx)
            }))
            .child(button("debug-step-out", Icon::StepOut, "debugIcon.continueForeground", self.hint("Step Out", &super::DebugStepOut), stopped, |this, _, cx| {
                this.debug_step(Step::Out, cx)
            }))
            .child(button("debug-restart", Icon::Restart, "debugIcon.restartForeground", self.hint("Restart", &super::DebugRestart), true, |this, window, cx| {
                this.debug_restart(window, cx)
            }))
            .child(button("debug-stop", Icon::Stop, "debugIcon.stopForeground", self.hint("Stop", &super::DebugStop), true, |this, _, cx| {
                this.debug_stop(cx)
            }))
            .with_animation(
                "debug-toolbar-in",
                Animation::new(Duration::from_millis(180)).with_easing(anim::ease_out_cubic),
                |d, t| d.opacity(t).mt(px(-6. * (1. - t))),
            );
        Some(div().absolute().top(px(3.)).left_0().right_0().flex().justify_center().child(toolbar).into_any_element())
    }

    /// Status bar item during a session: configuration name (click opens Run and Debug).
    pub(super) fn render_debug_status(&self, fg: Rgba, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.debug.session.as_ref()?;
        let hover = self.color("statusBarItem.hoverBackground");
        Some(
            div()
                .id("sb-debug")
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h_full()
                .px_2()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.7))
                .child(icon(Icon::Debug, 13., fg))
                .child(session.config.name.clone())
                .on_click(cx.listener(|this, _, _, cx| this.show_debug(cx)))
                .into_any_element(),
        )
    }

    /// Contents of the Debug Console tab: adapter output and the expression evaluation input.
    pub(super) fn render_debug_console(&self, font: SharedString, font_size: f32, line_height: f32, window: &Window, cx: &Context<Self>) -> AnyElement {
        let list: AnyElement = if self.debug.console.is_empty() {
            div()
                .flex_1()
                .px_3()
                .text_size(px(12.))
                .text_color(self.color("descriptionForeground"))
                .child("Debug adapter output appears here. Start debugging with F5.")
                .into_any_element()
        } else {
            self.line_list("debug-console-lines", self.debug.console.len(), line_height, cx, |this, i| {
                let line = &this.debug.console[i];
                (line.text.as_str(), line.key)
            })
            .track_scroll(&self.debug.console_scroll)
            .into_any_element()
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().flex().flex_col().font_family(font).text_size(px(font_size)).child(list))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(self.hairline())
                    .on_action(cx.listener(|this, _: &Newline, _, cx| this.console_submit(cx)))
                    .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.focus_active(window, cx)))
                    .child(icon(Icon::ChevronRight, 14., self.color("icon.foreground")))
                    .child(self.input_box(&self.debug.console_input, window, cx)),
            )
            .into_any_element()
    }

    /// Ctrl+Shift+Y: focus the Debug Console input; if already focused, hide the panel.
    pub(super) fn show_debug_console(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.visible && self.debug.console_input.focus_handle(cx).is_focused(window) {
            return self.toggle_panel(window, cx);
        }
        self.show_panel(PanelTab::DebugConsole, window, cx);
        window.focus(&self.debug.console_input.focus_handle(cx), cx);
    }
}

/// Path of the frame's file on disk, if any.
fn frame_path(frame: &StackFrame) -> Option<PathBuf> {
    let path = PathBuf::from(frame.source.as_ref()?.path.as_ref()?);
    path.is_file().then(|| std::path::absolute(&path).unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bp(id: i64, verified: bool, line: Option<u32>) -> dap::Breakpoint {
        dap::Breakpoint { id: Some(id), verified, line, message: None }
    }

    #[test]
    fn call_stack_lists_frames_per_thread() {
        let source = dap::Source { name: Some("main.rs".into()), path: Some("/p/main.rs".into()), source_reference: None };
        let frame = |id, name: &str, source| StackFrame { id, name: name.into(), source, line: 7, column: 1 };
        let threads = [dap::Thread { id: 1, name: "main".into() }, dap::Thread { id: 2, name: "worker".into() }];
        let frames = HashMap::from([(1, vec![frame(10, "run", Some(source)), frame(11, "start", None)])]);
        assert_eq!(call_stack_text(&threads, &frames), "main\n    run (/p/main.rs:7)\n    start\nworker\n");
    }

    #[test]
    fn breakpoint_fields_are_sent_and_cleared() {
        let mut list = vec![Bp::new(4)];
        set_field(&mut list, 2, BpField::LogMessage, "  x = {x} ");
        set_field(&mut list, 4, BpField::Condition, "x > 1");
        assert_eq!(list.iter().map(|b| (b.line, b.kind())).collect::<Vec<_>>(), [(2, BreakpointKind::Log), (4, BreakpointKind::Conditional)]);
        let sent = source_breakpoints(&list);
        assert_eq!(sent[0].log_message.as_deref(), Some("x = {x}"), "spaces at the edges are trimmed");
        assert_eq!(sent[1].condition.as_deref(), Some("x > 1"));
        set_field(&mut list, 4, BpField::Condition, " ");
        assert_eq!(list[1].kind(), BreakpointKind::Plain, "empty input removes the condition, the breakpoint stays");
        assert_eq!(list[0].detail().as_deref(), Some("Log Message: x = {x}"));
    }

    #[test]
    fn toggle_keeps_lines_sorted_and_unique() {
        let mut list = Vec::new();
        assert!(toggle(&mut list, 5));
        assert!(toggle(&mut list, 1));
        assert!(toggle(&mut list, 3));
        assert_eq!(list.iter().map(|b| b.line).collect::<Vec<_>>(), [1, 3, 5]);
        assert!(!toggle(&mut list, 3), "the same line is removed");
        assert_eq!(list.iter().map(|b| b.line).collect::<Vec<_>>(), [1, 5]);
        assert_eq!(source_breakpoints(&list).iter().map(|s| s.line).collect::<Vec<_>>(), [2, 6], "DAP starts at 1");
    }

    #[test]
    fn apply_verified_moves_and_dedups() {
        let mut list = vec![Bp::new(1), Bp::new(2), Bp::new(9)];
        // The adapter moves line 3 (1-based) to 2, so it overlaps the first breakpoint.
        apply_verified(&mut list, &[bp(1, true, Some(2)), bp(2, true, Some(2)), bp(3, false, None)]);
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].line, list[0].verified, list[0].id), (1, Some(true), Some(1)));
        assert_eq!((list[1].line, list[1].verified), (9, Some(false)), "a line not sent = unchanged");
        // A stale answer (different count) is ignored.
        apply_verified(&mut list, &[bp(7, false, Some(40))]);
        assert_eq!(list[0].id, Some(1));
    }

    #[test]
    fn breakpoints_changed_during_start_are_detected() {
        let (a, b, c) = (PathBuf::from("a.py"), PathBuf::from("b.py"), PathBuf::from("c.py"));
        let sent_line = |line| SourceBreakpoint { line, ..Default::default() };
        // Sent at start: a line 6, b line 1, c line 3 (1-based).
        let sent = BTreeMap::from([(a.clone(), vec![sent_line(6)]), (b.clone(), vec![sent_line(1)]), (c.clone(), vec![sent_line(3)])]);
        // During start: a replaced by another line with the same count, c fully removed, b unchanged.
        let now = BTreeMap::from([(a.clone(), vec![Bp::new(7)]), (b.clone(), vec![Bp::new(0)])]);
        assert_eq!(changed_paths(&now, &sent), [a, c]);
        assert!(changed_paths(&BTreeMap::new(), &BTreeMap::new()).is_empty());
    }

    #[test]
    fn variable_rows_follow_expansion() {
        let scope = |name: &str, r| dap::Scope { name: name.into(), variables_reference: r, expensive: false };
        let var = |name: &str, r| Variable { name: name.into(), value: "v".into(), type_: None, variables_reference: r };
        let scopes = [scope("Locals", 1), scope("Globals", 2)];
        let children = HashMap::from([(1, vec![var("a", 0), var("obj", 3)]), (3, vec![var("x", 0)]), (2, vec![var("g", 0)])]);
        let names = |expanded: &[i64]| -> Vec<(usize, String)> {
            let expanded = expanded.iter().copied().collect();
            variable_rows(&scopes, &children, &expanded).into_iter().map(|r| (r.depth, r.name)).collect()
        };
        assert_eq!(names(&[]), [(0, "Locals".into()), (0, "Globals".into())]);
        assert_eq!(
            names(&[1, 3]),
            [(0, "Locals".into()), (1, "a".into()), (1, "obj".into()), (2, "x".into()), (0, "Globals".into())]
        );
        // Circular references don't cause endless recursion.
        let cyclic = HashMap::from([(1, vec![var("self", 1)])]);
        let rows = variable_rows(&scopes[..1], &cyclic, &HashSet::from([1]));
        assert_eq!(rows.len(), MAX_DEPTH + 1);
    }

    #[test]
    fn output_chunks_join_into_lines() {
        let mut lines = Vec::new();
        let mut open = None;
        for chunk in ["result", " ", "42", "\n", "a\r\nb"] {
            open = append_output(&mut lines, open, chunk, "terminal.foreground");
        }
        open = append_output(&mut lines, open, "err\n", "errorForeground");
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["result 42", "a", "b", "err"], "a different color starts a new line");
        assert_eq!(open, None);
    }

    #[test]
    fn console_colors_by_category() {
        assert_eq!(console_key("stderr"), "errorForeground");
        assert_eq!(console_key("console"), "descriptionForeground");
        assert_eq!(console_key("stdout"), "terminal.foreground");
    }
}
