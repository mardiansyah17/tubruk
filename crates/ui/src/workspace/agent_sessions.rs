//! The "Claude Code: Sessions" and "Codex: Sessions" views in the left sidebar, like the Sessions panel
//! of the VS Code extension: account and subscription usage limits, then the project's session list (open ones
//! marked). Both agents look the same; their state is separate (`Workspace::sessions`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_protocol::{Limit, Scope, SessionInfo, Usage};
use futures::FutureExt;
use futures::future::LocalBoxFuture;
use gpui::{
    Animation, AnimationExt, AnyElement, App, BoxShadow, Context, Entity, Focusable, FontWeight, IntoElement, KeyDownEvent,
    PromptLevel, SharedString, SpringAnimation, Task, Window, div, point, prelude::*, px, relative,
};

use super::chrome::{CHECKED, MenuEntry, item};
use super::context_menu::{Target, copy_item};
use super::sidebar::SidebarView;
use super::{Item, Workspace};
use crate::{EditorView, anim};
use crate::agent_view::{Agent, AgentView};
use crate::icons::{self, Icon, icon};

/// This many more rows are shown at a time.
const PAGE: usize = 200;
/// Account and usage are reread at most once per minute (each read = one CLI process).
const USAGE_TTL: Duration = Duration::from_secs(60);
/// Quota is reread automatically as long as the Sessions view has been opened.
const USAGE_REFRESH: Duration = Duration::from_secs(300);
/// How often and how long an update of the CLI in the terminal is looked for.
const CLI_UPDATE_POLL: Duration = Duration::from_secs(5);
const CLI_UPDATE_LIMIT: Duration = Duration::from_secs(30 * 60);
/// Shown instead of the account: even reading it starts the CLI in the project folder, which runs its hooks.
const UNTRUSTED: &str = "Off in Restricted Mode. Trust this folder to connect.";
const USAGE_URL: &str = "https://claude.ai/settings/usage";

pub(super) struct AgentSessions {
    account: Option<String>,
    limits: Vec<Limit>,
    /// The CLI failed to run or answered with an error.
    error: Option<String>,
    /// The CLI is not installed (checked on every refresh): the account card offers to set it up.
    missing: bool,
    loading: bool,
    loaded_at: Option<Instant>,
    filter: Filter,
    /// Worktrees of the project's repository; `branch` = checked out in the project's own (Claude only).
    worktrees: Vec<PathBuf>,
    branch: Option<String>,
    /// How many rows are shown.
    shown: usize,
    history: Vec<SessionInfo>,
    /// Archived sessions (`claude::archive_session`), shown in the Archived tab.
    archived: Vec<SessionInfo>,
    /// List tab: `TAB_RECENT`, `TAB_ARCHIVED`, or `TAB_SAVED` (bookmarked responses).
    tab: usize,
    /// Account card expanded (full quota); collapsed = percentage summary in the header.
    usage_open: bool,
    /// The search icon was clicked: the toolbar turns into an input box.
    search_open: bool,
    /// The search box was shown in the previous frame, and when it was last closed (exit animation:
    /// the box shrinks back into the search icon).
    was_searching: std::cell::Cell<bool>,
    search_closed: std::cell::Cell<Option<Instant>>,
    pub(super) search: Entity<EditorView>,
    _usage_task: Option<Task<()>>,
    /// Shine round on the quota bar: bumped every `SHINE_EVERY`, so its animation id changes and
    /// the shine plays once more (without a repeating animation that keeps requesting frames).
    shine: u32,
    _shine_task: Option<Task<()>>,
    _history_task: Option<Task<()>>,
    /// History and archive have been read once (before that: skeleton, not "No conversations").
    lists_loaded: bool,
    /// Tab pill position (tab index, fractional while switching/dragging).
    tab_pos: anim::Tween,
    /// Tab being pressed: x where the press started, and the pill position once dragged.
    tab_press: Option<(f32, Option<f32>)>,
    /// Bounds of the tab track from the last frame, to turn mouse x into a pill position.
    tab_track: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    /// Codex: thread-less `app-server` connection (list, archive, account) and its working folder.
    codex: Option<(PathBuf, codex::Session)>,
    /// Gemini: session-less `agy acp` connection (list) and its working folder.
    gemini: Option<(PathBuf, acp::Session)>,
    /// Waits for the CLI to be updated in the terminal.
    _cli_update: Option<Task<()>>,
}

impl AgentSessions {
    pub(super) fn new(agent: Agent, search: Entity<EditorView>) -> Self {
        Self {
            account: None,
            limits: Vec::new(),
            error: None,
            missing: false,
            loading: false,
            loaded_at: None,
            filter: Filter::of(agent),
            worktrees: Vec::new(),
            branch: None,
            shown: PAGE,
            history: Vec::new(),
            archived: Vec::new(),
            tab: TAB_RECENT,
            usage_open: true,
            search_open: false,
            was_searching: Default::default(),
            search_closed: Default::default(),
            search,
            shine: 0,
            _shine_task: None,
            _usage_task: None,
            _history_task: None,
            lists_loaded: false,
            tab_pos: anim::Tween::new(0., Duration::from_millis(260)),
            tab_press: None,
            tab_track: Default::default(),
            codex: None,
            gemini: None,
            _cli_update: None,
        }
    }
}

/// Which sessions are listed, and how: the choices of the CLIs' own session pickers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Filter {
    scope: Scope,
    /// Claude: only the ones on the current branch.
    branch_only: bool,
    /// Codex: by the time they were created, not used last.
    by_creation: bool,
}

impl Filter {
    /// What the picker of `agent`'s CLI starts with: only `agy` lists every project right away.
    fn of(agent: Agent) -> Self {
        Self { scope: if agent == Agent::Gemini { Scope::All } else { Scope::Project }, ..Default::default() }
    }
}

/// What [`Workspace::load_lists`] reads.
#[derive(Default)]
struct Lists {
    history: Vec<SessionInfo>,
    archived: Vec<SessionInfo>,
    worktrees: Vec<PathBuf>,
    branch: Option<String>,
}

/// Whether a session of folder `dir` can go on in project `cwd`: the same folder, or one of its repository.
fn same_project(cwd: &Path, dir: &Path, worktrees: &[PathBuf]) -> bool {
    let inside = |path: &Path, root: &Path| claude::worktree_of(path, &[root.to_path_buf()]).is_some();
    claude::worktree_of(dir, worktrees).is_some() || (inside(cwd, dir) && inside(dir, cwd))
}

/// The folder `cwd` as it is in each of `worktrees`: Codex takes only these as the same project.
fn same_folder_in(worktrees: &[PathBuf], cwd: &Path) -> Vec<PathBuf> {
    // The spelling of `cwd` may differ from Git's in case and slashes, the number of parts doesn't.
    let Some(own) = claude::worktree_of(cwd, worktrees) else { return Vec::new() };
    let inside: PathBuf = cwd.components().skip(own.components().count()).collect();
    worktrees.iter().map(|w| w.components().chain(inside.components()).collect()).collect()
}

/// Account email and usage limits, or an error message.
type AccountUsage = Result<(Option<String>, Vec<Limit>), String>;

/// Location of a Claude Code view: `None` = right side bar, `Some((pane, tab index))`.
type Place = Option<(usize, usize)>;

/// A session currently open in a Claude Code view.
struct OpenSession {
    id: String,
    title: String,
    busy: bool,
}

/// One row of the session list.
#[derive(Debug, PartialEq)]
struct Row {
    id: String,
    title: String,
    /// `None` = a new session not yet in history (treated as "now").
    modified: Option<SystemTime>,
    open: bool,
    busy: bool,
    cwd: Option<PathBuf>,
    branch: Option<String>,
    first_message: Option<Arc<str>>,
    unread: bool,
}

impl Row {
    /// Whether it is found with `query` (lowercase), like in the picker of `agent`'s CLI: by title and branch, except for
    /// Claude also by first message, folder and id. `title:` limits it to the title for Gemini.
    // ponytail: `agy` also searches the text of the conversations, ACP doesn't; that index is in its SQLite database.
    fn matches(&self, query: &str, agent: Agent) -> bool {
        if let Some(title) = query.strip_prefix("title:").filter(|_| agent == Agent::Gemini) {
            return self.title.to_lowercase().contains(title.trim());
        }
        let has = |text: &str| text.to_lowercase().contains(query);
        let folder = || self.cwd.as_ref().is_some_and(|c| has(&c.to_string_lossy()));
        has(&self.title) || self.branch.as_deref().is_some_and(has) || (agent != Agent::Claude && (folder() || has(&self.id) || self.first_message.as_ref().is_some_and(|m| m.contains(query))))
    }
}

/// Merge history with open sessions (their latest titles; new sessions not yet
/// saved on top), then filter by `query` (case-insensitive).
fn session_rows(history: &[SessionInfo], open: &[OpenSession], query: &str, agent: Agent) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let fresh = open.iter().filter(|o| !history.iter().any(|h| h.id == o.id)).map(|o| Row {
        id: o.id.clone(),
        title: o.title.clone(),
        modified: None,
        open: true,
        busy: o.busy,
        cwd: None,
        branch: None,
        first_message: None,
            unread: false,
    });
    let saved = history.iter().map(|h| {
        let live = open.iter().find(|o| o.id == h.id);
        Row {
            id: h.id.clone(),
            title: live.map_or_else(|| h.title.clone(), |o| o.title.clone()),
            modified: Some(h.modified),
            open: live.is_some(),
            busy: live.is_some_and(|o| o.busy),
            cwd: h.cwd.clone(),
            branch: h.branch.clone(),
            first_message: h.first_message.clone(),
            // Marked as read by its view.
            unread: h.unread && live.is_none(),
        }
    });
    fresh.chain(saved).filter(|r| r.matches(&query, agent)).collect()
}

/// Groups in the session list, in display order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Group {
    Open,
    Today,
    Yesterday,
    Week,
    Month,
    Older,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Group::Open => "In editor",
            Group::Today => "Today",
            Group::Yesterday => "Yesterday",
            Group::Week => "Previous 7 days",
            Group::Month => "Previous 30 days",
            Group::Older => "Older",
        }
    }
}

/// Time label for rows in older groups, from the local calendar day: weekday (`Mon`) within a week,
/// otherwise the date (`Dec 6`). "7d" in the 30-day group is confusing next to the 7-day group.
fn day_label(secs: i64, offset: i64, group: Group) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let day = (secs + offset).div_euclid(86400);
    if group == Group::Week {
        // January 1, 1970 was a Thursday.
        return DAYS[(day + 4).rem_euclid(7) as usize].to_string();
    }
    // Days since epoch → Gregorian date (civil_from_days algorithm).
    let z = day + 719_468;
    let doe = z - z.div_euclid(146_097) * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{} {d}", MONTHS[(m - 1) as usize])
}

/// Tooltip of a row: the whole title and the local time of the last activity.
fn row_tip(row: &Row, offset: i64) -> String {
    let when = row.modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| {
        let secs = d.as_secs() as i64;
        let minute = (secs + offset).rem_euclid(86400) / 60;
        format!("Last active {}, {:02}:{:02}", day_label(secs, offset, Group::Older), minute / 60, minute % 60)
    });
    let state = if row.busy { Some("Working now".to_string()) } else { when.map(|w| if row.unread { format!("Unread \u{b7} {w}") } else { w }) };
    let place = [row.branch.clone(), row.cwd.as_ref().map(|c| c.display().to_string())].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ");
    [Some(crate::agent_view::title_tip(&row.title)), state, Some(place).filter(|p| !p.is_empty())].into_iter().flatten().collect::<Vec<_>>().join("\n")
}

/// Group rows: those open in the editor on top, the rest per local calendar day
/// (`offset` = UTC offset in seconds). Order within a group stays the order of `rows`.
fn group_rows(rows: Vec<Row>, now: i64, offset: i64) -> Vec<(Group, Vec<Row>)> {
    let today = (now + offset).div_euclid(86400);
    let group = |row: &Row| {
        let Some(t) = row.modified.filter(|_| !row.open) else {
            return if row.open { Group::Open } else { Group::Today };
        };
        let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        match today - (secs + offset).div_euclid(86400) {
            ..=0 => Group::Today,
            1 => Group::Yesterday,
            2..=7 => Group::Week,
            8..=30 => Group::Month,
            _ => Group::Older,
        }
    };
    let mut rows: Vec<(Group, Row)> = rows.into_iter().map(|r| (group(&r), r)).collect();
    rows.sort_by_key(|(g, _)| *g);
    let mut out: Vec<(Group, Vec<Row>)> = Vec::new();
    for (g, row) in rows {
        match out.last_mut() {
            Some((last, list)) if *last == g => list.push(row),
            _ => out.push((g, vec![row])),
        }
    }
    out
}

/// Interval between shines on the quota bar.
const SHINE_EVERY: Duration = Duration::from_secs(4);

/// Fill `bar` of the quota bar in row `index`: grows from zero when it appears, then every round `round` a white
/// shine sweeps left to right (the next row follows slightly behind).
fn usage_fill(bar: gpui::Div, part: f32, index: usize, round: u32, reduce: bool) -> impl IntoElement {
    let clear = gpui::Rgba { r: 1., g: 1., b: 1., a: 0. };
    let white = gpui::Rgba { a: 0.55, ..clear };
    let grad = |a, b| gpui::linear_gradient(90., gpui::linear_color_stop(a, 0.), gpui::linear_color_stop(b, 1.));
    let shine = div()
        .absolute()
        .top_0()
        .h_full()
        .w(relative(0.45))
        .flex()
        .child(div().h_full().flex_1().bg(grad(clear, white)))
        .child(div().h_full().flex_1().bg(grad(white, clear)))
        .with_animation(
            gpui::ElementId::Name(format!("usage-shine-{index}-{round}").into()),
            // This shine wakes the whole `Workspace` (uncached) every frame: limited.
            Animation::new(Duration::from_millis(1300)).with_max_fps(anim::LOOP_FPS).with_easing({ let delay = (index as f32 * 0.18).min(0.5); anim::staggered(delay, 1. - delay) }),
            move |d, t| d.left(relative(-0.45 + 1.45 * t)).opacity(if t >= 1. { 0. } else { 1. }),
        );
    bar.relative()
        .h_full()
        .rounded_full()
        .overflow_hidden()
        .when(!reduce && round > 0, |d| d.child(shine))
        .with_animation(
            gpui::ElementId::Name(format!("usage-fill-{index}").into()),
            Animation::new(Duration::from_millis(900)).with_max_fps(anim::LOOP_FPS).with_easing({ let delay = (index as f32 * 0.12).min(0.4); anim::staggered(delay, 1. - delay) }),
            move |d, t| d.w(relative(part * if reduce { 1. } else { t })),
        )
}

/// Limit names like in the extension: `Session (5hr)`, `Weekly (7 day)`, `Fable limit`.
fn limit_label(limit: &Limit) -> String {
    match (limit.kind.as_str(), &limit.model) {
        (_, Some(model)) => format!("{model} limit"),
        ("session", _) => "Session (5hr)".into(),
        ("weekly_all", _) => "Weekly (7 day)".into(),
        (kind, None) => {
            let kind = kind.replace('_', " ");
            let mut chars = kind.chars();
            chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
        }
    }
}

const TAB_RECENT: usize = 0;
const TAB_ARCHIVED: usize = 1;
const TAB_SAVED: usize = 2;
const TABS: usize = 3;

/// Tab pill position (0..TABS-1) for the mouse at `x`: the pill center follows the mouse, the track is
/// `TABS` pills wide starting at `left`.
fn tab_position(x: f32, left: f32, width: f32) -> f32 {
    if width <= 0. {
        return 0.;
    }
    let n = TABS as f32;
    ((x - left) / width * n - 0.5).clamp(0., n - 1.)
}

/// Release of a press on the tabs: dragged = snaps to the nearest tab; clicked = the clicked tab.
fn tab_release(dragged: Option<f32>, x: f32, left: f32, width: f32) -> usize {
    let at = match dragged {
        Some(pos) => pos.round(),
        None if width > 0. => ((x - left) / width * TABS as f32).floor(),
        None => 0.,
    };
    at.clamp(0., (TABS - 1) as f32) as usize
}

/// Short limit name for the collapsed card: `5h`, `Week`, `Fable`.
fn short_limit_label(limit: &Limit) -> String {
    match (limit.kind.as_str(), &limit.model) {
        (_, Some(model)) => model.clone(),
        ("session", _) => "5h".into(),
        ("weekly_all", _) => "Week".into(),
        _ => limit_label(limit),
    }
}

/// Codex and Gemini quota windows (5-hour session, weekly) as limits in the Sessions view.
fn codex_limits(usage: Usage) -> Vec<Limit> {
    [("session", usage.five_hour), ("weekly_all", usage.seven_day)]
        .into_iter()
        .filter_map(|(kind, w)| Some(Limit { kind: kind.into(), model: None, percent: w?.percent, resets_at: Some(w?.resets_at) }))
        .collect()
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Workspace {
    /// Claude Code working folder: the project folder, or the process's working folder.
    pub(super) fn claude_cwd(&self) -> PathBuf {
        self.project.as_ref().map(|p| p.root.clone()).or_else(|| std::env::current_dir().ok()).unwrap_or_default()
    }

    /// State of the "Sessions" view of `agent`.
    fn sessions(&self, agent: Agent) -> &AgentSessions {
        match agent {
            Agent::Claude => &self.claude_sessions,
            Agent::Codex => &self.codex_sessions,
            Agent::Gemini => &self.gemini_sessions,
        }
    }

    fn sessions_mut(&mut self, agent: Agent) -> &mut AgentSessions {
        match agent {
            Agent::Claude => &mut self.claude_sessions,
            Agent::Codex => &mut self.codex_sessions,
            Agent::Gemini => &mut self.gemini_sessions,
        }
    }

    pub(super) fn show_sessions(&mut self, agent: Agent, cx: &mut Context<Self>) {
        self.show_sidebar(SidebarView::Sessions(agent), cx);
        self.refresh_sessions(agent, false, cx);
    }

    /// Thread-less `codex app-server` connection for the "Codex: Sessions" view, restarted
    /// when the project folder changes (the thread list is filtered per working folder).
    fn codex_client(&mut self) -> Result<&codex::Session, String> {
        if !self.trusted {
            return Err(UNTRUSTED.into());
        }
        let cwd = self.claude_cwd();
        let s = &mut self.codex_sessions;
        if s.codex.as_ref().is_none_or(|(at, _)| *at != cwd) {
            let options = codex::Options { cwd: cwd.clone(), detached: true, ..Default::default() };
            let (client, init) = codex::Session::spawn(Agent::Codex.program(), &options, |_| {}).map_err(|e| format!("Could not start Codex ({e})."))?;
            // No need to await `initialize`: subsequent requests are held until it is ready.
            drop(init);
            s.codex = Some((cwd, client));
        }
        Ok(&s.codex.as_ref().expect("just created").1)
    }

    /// Session-less `agy acp` connection for the "Gemini: Sessions" view, like [`Self::codex_client`].
    fn gemini_client(&mut self) -> Result<&acp::Session, String> {
        if !self.trusted {
            return Err(UNTRUSTED.into());
        }
        let cwd = self.claude_cwd();
        let s = &mut self.gemini_sessions;
        if s.gemini.as_ref().is_none_or(|(at, _)| *at != cwd) {
            let (client, init) = crate::agent_view::spawn_detached_gemini(&cwd).map_err(|e| format!("Could not start Gemini ({e})."))?;
            drop(init);
            s.gemini = Some((cwd, client));
        }
        Ok(&s.gemini.as_ref().expect("just created").1)
    }

    /// Login/logout from an `agent` tab: the side bar process keeps the old account in memory, so
    /// it is restarted and then the account and its quota are read again.
    pub(super) fn account_changed(&mut self, agent: Agent, cx: &mut Context<Self>) {
        let s = self.sessions_mut(agent);
        (s.codex, s.gemini) = (None, None);
        self.refresh_sessions(agent, true, cx);
    }

    /// Update the CLI of `agent`, now at version `installed`, in a terminal. Its idle processes stop first, and come back
    /// once the CLI reports another version.
    // ponytail: chats in other windows keep their process; with an npm install on Windows that can make the update fail.
    pub(super) fn update_cli(&mut self, agent: Agent, installed: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(program) = platform::find_program(agent.program()) else {
            return self.show_message(format!("{} was not found", agent.cli()), cx);
        };
        let s = self.sessions_mut(agent);
        (s.codex, s.gemini) = (None, None);
        for (view, _) in self.agent_places(agent, cx) {
            view.update(cx, |v, cx| v.begin_cli_update(cx));
        }
        self.run_in_terminal(None, platform::program_line(&program, "update"), window, cx);
        self.sessions_mut(agent)._cli_update = Some(cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let mut updated = None;
            while updated.is_none() && started.elapsed() < CLI_UPDATE_LIMIT {
                cx.background_executor().timer(CLI_UPDATE_POLL).await;
                let version = crate::agent_view::on_thread(move || crate::agent_view::installed_version(agent)).await;
                updated = version.ok().flatten().filter(|v| *v != installed);
            }
            this.update(cx, |this, cx| this.end_cli_update(agent, updated, cx)).ok();
        }));
    }

    /// The CLI of `agent` was updated to `version`, or is no longer waited for.
    pub(super) fn end_cli_update(&mut self, agent: Agent, version: Option<String>, cx: &mut Context<Self>) {
        for (view, _) in self.agent_places(agent, cx) {
            view.update(cx, |v, cx| v.end_cli_update(version.is_some(), cx));
        }
        if let Some(version) = version {
            self.show_success(format!("{} was updated to {version}.", agent.cli()), cx);
        }
        self.account_changed(agent, cx);
        self.sessions_mut(agent)._cli_update = None;
    }

    /// History and archive of `agent` sessions, of this project or as chosen in the filter.
    fn load_lists(&mut self, agent: Agent, cx: &mut Context<Self>) -> LocalBoxFuture<'static, Lists> {
        let Filter { scope, by_creation, .. } = self.sessions(agent).filter;
        let cwd = self.claude_cwd();
        match agent {
            Agent::Claude => {
                let lists = cx.background_executor().spawn(async move {
                    let trees = crate::agent_view::worktrees(&cwd);
                    let worktrees: Vec<PathBuf> = trees.iter().map(|w| w.path.clone()).collect();
                    let here = claude::worktree_of(&cwd, &worktrees);
                    let branch = trees.iter().find(|w| Some(&w.path) == here).and_then(|w| w.branch.clone());
                    let (history, archived) = (claude::list_sessions(&cwd, &worktrees, scope), claude::list_archived_sessions(&cwd, &worktrees, scope));
                    Lists { history, archived, worktrees, branch }
                });
                lists.boxed_local()
            }
            Agent::Codex => {
                // Known since the last time: the filter offers them only then.
                let folders = if scope == Scope::Worktrees { same_folder_in(&self.sessions(agent).worktrees, &cwd) } else { Vec::new() };
                let worktrees = cx.background_executor().spawn(async move { crate::agent_view::worktrees(&cwd).into_iter().map(|w| w.path).collect() });
                match self.codex_client() {
                    Ok(client) => {
                        let list = |archived| client.list_threads(codex::ThreadList { archived, folders: folders.clone(), everywhere: scope == Scope::All, by_creation });
                        let (history, archived) = (list(false), list(true));
                        async move { Lists { history: history.await.unwrap_or_default(), archived: archived.await.unwrap_or_default(), worktrees: worktrees.await, branch: None } }.boxed_local()
                    }
                    Err(_) => futures::future::ready(Default::default()).boxed_local(),
                }
            }
            Agent::Gemini => match self.gemini_client() {
                Ok(client) => {
                    let lists = crate::agent_view::split_archived(client.list_sessions(scope == Scope::All));
                    async move {
                        let (history, archived) = lists.await.unwrap_or_default();
                        Lists { history, archived, ..Default::default() }
                    }
                    .boxed_local()
                }
                Err(_) => futures::future::ready(Default::default()).boxed_local(),
            },
        }
    }

    /// Menu of the filter button of the session list.
    pub(super) fn session_filter_menu(&self, agent: Agent) -> Vec<MenuEntry> {
        let s = self.sessions(agent);
        let choice = |label: String, on: bool, change: fn(&mut Filter)| {
            item(label, on.then(|| CHECKED.to_string()), move |this, _, cx| {
                let s = this.sessions_mut(agent);
                change(&mut s.filter);
                s.shown = PAGE;
                this.refresh_sessions(agent, false, cx);
                cx.notify();
            })
        };
        fn toggle(f: &mut Filter, scope: Scope) {
            f.scope = if f.scope == scope { Scope::Project } else { scope };
        }
        let worktrees = (s.worktrees.len() > 1).then(|| choice("Show All Worktrees".into(), s.filter.scope == Scope::Worktrees, |f| toggle(f, Scope::Worktrees)));
        let mut menu = vec![choice("Show All Projects".into(), s.filter.scope == Scope::All, |f| toggle(f, Scope::All))];
        menu.extend(worktrees);
        match agent {
            Agent::Codex => menu.extend([
                None,
                choice("Sort by Last Updated".into(), !s.filter.by_creation, |f| f.by_creation = false),
                choice("Sort by Created".into(), s.filter.by_creation, |f| f.by_creation = true),
            ]),
            _ => {
                if let Some(branch) = &s.branch {
                    menu.push(choice(format!("Only Current Branch ({branch})"), s.filter.branch_only, |f| f.branch_only = !f.branch_only));
                }
            }
        }
        menu
    }

    /// Session `id` is about to be seen: its mark in the list goes away.
    fn seen(&mut self, agent: Agent, id: &str) {
        let s = self.sessions_mut(agent);
        s.history.iter_mut().chain(&mut s.archived).filter(|h| h.id == id).for_each(|h| h.unread = false);
    }

    fn saved_session(&self, agent: Agent, id: &str) -> Option<SessionInfo> {
        let s = self.sessions(agent);
        s.history.iter().chain(&s.archived).find(|h| h.id == id).cloned()
    }

    /// Folder of `info` if it is a session of another project than this one, which Claude and Codex don't just go on with here.
    /// For Codex every other folder is one; `agy` opens any session in the folder it runs in.
    fn elsewhere(&self, agent: Agent, info: &SessionInfo) -> Option<PathBuf> {
        let s = self.sessions(agent);
        let (same, worktrees) = match agent {
            Agent::Gemini => return None,
            Agent::Codex => (s.filter.scope == Scope::Project, &[][..]),
            _ => (s.filter.scope != Scope::All, &s.worktrees[..]),
        };
        let dir = info.cwd.clone().filter(|_| !same)?;
        (!same_project(&self.claude_cwd(), &dir, worktrees)).then_some(dir)
    }

    fn resume_in_terminal(&mut self, agent: Agent, id: &str, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let command = match agent {
            Agent::Claude => format!("claude --resume {id}"),
            Agent::Codex => format!("codex resume {id}"),
            Agent::Gemini => format!("agy --conversation {id}"),
        };
        self.run_in_terminal(Some(cwd), command, window, cx)
    }

    /// `info` is a session of `dir`, another project: Claude only goes on with it there, Codex asks where.
    fn ask_where_to_resume(&mut self, agent: Agent, info: SessionInfo, dir: PathBuf, view: Option<Entity<AgentView>>, window: &mut Window, cx: &mut Context<Self>) {
        const HERE: &str = "Resume Here";
        const TERMINAL: &str = "Resume in Terminal";
        const FOLDER: &str = "Open Its Folder";
        let mut choices = Vec::new();
        if agent == Agent::Codex {
            choices.push(HERE);
        }
        if dir.is_dir() {
            choices.extend([FOLDER, TERMINAL]);
        } else if choices.is_empty() {
            return self.show_message(format!("The folder of this session no longer exists: {}", dir.display()), cx);
        }
        choices.push("Cancel");
        let answer = window.prompt(PromptLevel::Info, "This session is from a different folder.", Some(&dir.display().to_string()), &choices, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(choice) = answer.await.ok().and_then(|i| choices.get(i).copied()) else { return };
            this.update_in(cx, |this, window, cx| match choice {
                HERE => this.resume_saved(agent, info, None, view, window, cx),
                TERMINAL => this.resume_in_terminal(agent, &info.id, dir, window, cx),
                FOLDER => {
                    if let Err(e) = super::open_window_like(vec![dir], window, cx) {
                        this.show_message(format!("Failed to open a new window: {e}"), cx);
                    }
                }
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Show the conversation of session `id` without going on with it.
    fn preview_session(&mut self, agent: Agent, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Only Claude's transcripts can be read without its CLI.
        if !self.trusted && agent != Agent::Claude {
            return self.ask_trust(window, cx);
        }
        let Some(mut info) = self.saved_session(agent, id) else { return };
        // From here on only set for a session of another project: the filter may be another one when it is resumed.
        info.cwd = self.elsewhere(agent, &info);
        if info.unread && let Ok(client) = self.codex_client() {
            client.mark_read(id);
        }
        self.seen(agent, id);
        let view = self.view_for_other_session(agent, window, cx);
        view.update(cx, |v, cx| v.preview_session(info, cx));
    }

    /// Go on with session `info`, which `view` shows a preview of, in that same view.
    pub(super) fn resume_preview(&mut self, view: &Entity<AgentView>, mut info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        let (agent, view) = (view.read(cx).agent(), Some(view.clone()));
        match info.cwd.take() {
            Some(dir) => self.ask_where_to_resume(agent, info, dir, view, window, cx),
            None => self.resume_saved(agent, info, None, view, window, cx),
        }
    }

    /// Account and usage limits of `agent`: Claude via a short CLI process without messages (the
    /// `initialize` response carries the account, `get_usage` its limits), Codex via the side bar connection.
    fn load_usage(&mut self, agent: Agent) -> LocalBoxFuture<'static, AccountUsage> {
        match agent {
            Agent::Claude => {
                let options = claude::Options { cwd: self.claude_cwd(), ..Default::default() };
                async move {
                    let (session, init) = claude::Session::spawn(Agent::Claude.program(), &options, |_| {}).map_err(|e| format!("Could not start Claude Code ({e})."))?;
                    let limits = session.limits();
                    let init = init.await;
                    let limits = limits.await;
                    drop(session);
                    init.map(|init| (init["account"]["email"].as_str().map(str::to_string), limits.unwrap_or_default())).map_err(|e| format!("{e:#}"))
                }
                .boxed_local()
            }
            Agent::Codex => {
                let client = match self.codex_client() {
                    Ok(client) => client,
                    Err(e) => return futures::future::ready(Err(e)).boxed_local(),
                };
                let (account, usage) = (client.account(), client.usage());
                async move {
                    let account = account.await.map_err(|e| format!("{e:#}"))?;
                    // Quota may fail to read (e.g. an API key account); the account is still shown.
                    Ok((account, usage.await.map(codex_limits).unwrap_or_default()))
                }
                .boxed_local()
            }
            Agent::Gemini => match self.gemini_client() {
                Ok(client) => {
                    let account = client.account();
                    let cwd = self.claude_cwd();
                    async move {
                        let account = account.await.map_err(|e| format!("{e:#}"))?;
                        let usage = match account {
                            Some(_) => crate::agent_view::gemini_usage(&cwd).await.ok().flatten(),
                            None => None,
                        };
                        Ok((account, usage.map(codex_limits).unwrap_or_default()))
                    }
                    .boxed_local()
                }
                Err(e) => futures::future::ready(Err(e)).boxed_local(),
            },
        }
    }

    /// Reread session history, and also account and usage if stale (or `force`).
    pub(super) fn refresh_sessions(&mut self, agent: Agent, force: bool, cx: &mut Context<Self>) {
        // The Saved tab is rendered with `&App`: bookmarks are read here if no agent view exists yet.
        crate::bookmarks::ensure(cx);
        let lists = self.load_lists(agent, cx);
        self.sessions_mut(agent)._history_task = Some(cx.spawn(async move |this, cx| {
            let lists = lists.await;
            this.update(cx, |this, cx| {
                for view in this.claude_views() {
                    if view.read(cx).agent() == agent {
                        view.update(cx, |v, cx| v.sync_title(&lists.history, cx));
                    }
                }
                let s = this.sessions_mut(agent);
                (s.history, s.archived, s.worktrees, s.branch, s.lists_loaded) = (lists.history, lists.archived, lists.worktrees, lists.branch, true);
                cx.notify();
            })
            .ok();
        }));
        let s = self.sessions_mut(agent);
        s.missing = !agent.is_installed();
        if s.missing {
            return cx.notify();
        }
        if !self.trusted {
            // `loaded_at` stays: it is read as soon as the folder is trusted.
            self.sessions_mut(agent).error = Some(UNTRUSTED.into());
            return cx.notify();
        }
        let s = self.sessions_mut(agent);
        if s.loading || (!force && s.loaded_at.is_some_and(|t| t.elapsed() < USAGE_TTL)) {
            return;
        }
        let usage = self.load_usage(agent);
        let s = self.sessions_mut(agent);
        s.loading = true;
        s._usage_task = Some(cx.spawn(async move |this, cx| {
            let result = usage.await;
            this.update(cx, |this, cx| {
                let s = this.sessions_mut(agent);
                s.loading = false;
                s.loaded_at = Some(Instant::now());
                match result {
                    Ok((account, limits)) => (s.account, s.limits, s.error) = (account, limits, None),
                    Err(e) => {
                        s.error = Some(e);
                        // A failed Codex process is restarted on the next refresh.
                        s.codex = None;
                        s.gemini = None;
                    }
                }
                if s._shine_task.is_none() {
                    // ponytail: rerenders the Workspace every SHINE_EVERY while the usage section is open,
                    // even when the sidebar shows another view; check sidebar visibility if it shows up.
                    s._shine_task = Some(cx.spawn(async move |this, cx| loop {
                        cx.background_executor().timer(SHINE_EVERY).await;
                        let alive = this.update(cx, |this, cx| {
                            let s = this.sessions_mut(agent);
                            if s.usage_open && !s.limits.is_empty() {
                                s.shine = s.shine.wrapping_add(1);
                                cx.notify();
                            }
                            // Realtime quota: reread as soon as a limit is past its reset time,
                            // or every USAGE_REFRESH while the usage section is open. USAGE_TTL holds back
                            // a CLI that still reports an old reset time so it isn't read over and over.
                            let now = unix_now();
                            let age = s.loaded_at.map_or(Duration::MAX, |t| t.elapsed());
                            let stale = s.limits.iter().any(|l| l.is_stale(now));
                            // Also when the card is collapsed: its percentage summary is still shown.
                            if age >= USAGE_TTL && (stale || age >= USAGE_REFRESH) {
                                this.refresh_sessions(agent, true, cx);
                            }
                        });
                        if alive.is_err() {
                            break;
                        }
                    }));
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// All `agent` views with their locations.
    fn agent_places(&self, agent: Agent, cx: &App) -> Vec<(Entity<AgentView>, Place)> {
        let tabs = self.panes.iter().flat_map(|p| {
            p.items.iter().enumerate().filter_map(move |(i, item)| match item {
                Item::Claude(view) if view.read(cx).agent() == agent => Some((view.clone(), Some((p.id, i)))),
                _ => None,
            })
        });
        self.dock(agent).map(|v| (v.clone(), None)).into_iter().chain(tabs).collect()
    }

    /// A view ready for another conversation: the right side bar if that is the user's preferred
    /// location and the agent there isn't working; otherwise a new tab.
    fn view_for_other_session(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        let dock_busy = self.dock(agent).is_some_and(|d| d.read(cx).is_busy());
        if self.agent_location(agent) == "sidebar" && !dock_busy {
            return self.open_agent_sidebar(agent, window, cx);
        }
        self.open_agent(agent, window, cx)
    }

    fn new_session(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.view_for_other_session(agent, window, cx);
        if view.read(cx).session_id().is_some() || view.read(cx).is_previewing() {
            view.update(cx, |v, cx| v.clear_session(cx));
        }
    }

    /// Show session `id`: the view that already has it open, or open it from history.
    /// Open session `id` (activate its view if already open, otherwise resume in a new view);
    /// `reveal` = the response to scroll into view (bookmark).
    fn open_session(&mut self, agent: Agent, id: &str, reveal: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.agent_places(agent, cx).into_iter().find(|(v, _)| v.read(cx).session_id() == Some(id));
        if place.is_none() {
            let Some(info) = self.saved_session(agent, id) else {
                return self.show_message("This conversation is no longer available.".into(), cx);
            };
            return match self.elsewhere(agent, &info) {
                Some(dir) => self.ask_where_to_resume(agent, info, dir, None, window, cx),
                None => self.resume_saved(agent, info, reveal, None, window, cx),
            };
        }
        let show = move |view: &Entity<AgentView>, cx: &mut App| {
            if let Some(text) = reveal {
                view.update(cx, |v, cx| v.reveal(text, cx));
            }
        };
        match place {
            Some((view, None)) => {
                self.open_agent_sidebar(agent, window, cx);
                show(&view, cx);
            }
            Some((view, Some((pane, i)))) => {
                self.activate(pane, Some(i), window, cx);
                show(&view, cx);
            }
            None => {}
        }
    }

    /// Go on with saved session `info` in `view` or one of its own, and scroll to response `reveal`.
    fn resume_saved(&mut self, agent: Agent, info: SessionInfo, reveal: Option<String>, view: Option<Entity<AgentView>>, window: &mut Window, cx: &mut Context<Self>) {
        let id = info.id.clone();
        let resume = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let view = view.unwrap_or_else(|| this.view_for_other_session(agent, window, cx));
            window.focus(&view.focus_handle(cx), cx);
            this.seen(agent, &info.id);
            view.update(cx, |v, cx| {
                v.resume(info, cx);
                if let Some(text) = reveal {
                    v.reveal(text, cx);
                }
            });
        };
        // An archived session is restored to history first so the agent can resume it.
        if self.sessions(agent).archived.iter().any(|h| h.id == id) {
            let restored = self.archive_session(agent, &id, false, cx);
            return cx
                .spawn_in(window, async move |this, cx| {
                    if restored.await {
                        this.update_in(cx, resume).ok();
                    }
                })
                .detach();
        }
        resume(self, window, cx);
    }

    /// Context menu of session `id` in the session list.
    pub(super) fn session_menu(&self, agent: Agent, id: &str) -> Vec<MenuEntry> {
        let s = self.sessions(agent);
        let archived = s.archived.iter().any(|h| h.id == id);
        // A new unsaved session has no transcript yet to archive/delete.
        let saved = archived || s.history.iter().any(|h| h.id == id);
        let (open, resume, archive, delete) = (id.to_string(), id.to_string(), id.to_string(), id.to_string());
        let mut menu = vec![item("Open Session", None, move |this, window, cx| this.open_session(agent, &open, None, window, cx))];
        if saved {
            let id = id.to_string();
            menu.push(item("Preview Session", None, move |this, window, cx| this.preview_session(agent, &id, window, cx)));
        }
        if !archived {
            menu.push(item("Resume in Terminal", None, move |this, window, cx| {
                let cwd = this.saved_session(agent, &resume).and_then(|info| this.elsewhere(agent, &info)).unwrap_or_else(|| this.claude_cwd());
                this.resume_in_terminal(agent, &resume, cwd, window, cx)
            }));
        }
        if saved {
            let id = id.to_string();
            menu.push(item("Rename Session\u{2026}", None, move |this, window, cx| this.rename_session(agent, &id, window, cx)));
        }
        if saved {
            menu.push(None);
            menu.push(item(if archived { "Unarchive Session" } else { "Archive Session" }, None, move |this, _, cx| {
                this.archive_session(agent, &archive, !archived, cx).detach();
            }));
            menu.push(item("Delete Session…", None, move |this, window, cx| this.delete_session(agent, &delete, window, cx)));
        }
        menu.extend([None, copy_item("Copy Session ID", id.to_string())]);
        menu
    }

    /// Ask for a new name for session `id`; the CLI and the VS Code extension of `agent` show it too.
    fn rename_session(&mut self, agent: Agent, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.saved_session(agent, id).map(|h| h.title).unwrap_or_default();
        let id = id.to_string();
        let run = Box::new(move |this: &mut Self, name: String, _: &mut Window, cx: &mut Context<Self>| {
            let name = name.trim().to_string();
            if name.is_empty() {
                return this.show_message("Enter a name for the session".into(), cx);
            }
            let views: Vec<_> = this.agent_places(agent, cx).into_iter().map(|(v, _)| v).filter(|v| v.read(cx).shows_session(&id)).collect();
            let request = match views.iter().find_map(|v| v.read(cx).rename_running(&name)) {
                Some(request) => async move { request.await.map(drop).map_err(|e| format!("{e:#}")) }.boxed_local(),
                None if agent == Agent::Codex => match this.codex_client() {
                    Ok(client) => {
                        let request = client.rename(&id, &name);
                        async move { request.await.map(drop).map_err(|e| format!("{e:#}")) }.boxed_local()
                    }
                    Err(e) => futures::future::ready(Err(e)).boxed_local(),
                },
                None if agent == Agent::Gemini => futures::future::ready(acp::agy::rename(&id, &name).map_err(|e| e.to_string())).boxed_local(),
                None => futures::future::ready(claude::rename_session(&this.claude_cwd(), &id, &name).map_err(|e| e.to_string())).boxed_local(),
            };
            cx.spawn(async move |this, cx| {
                let result = request.await;
                this.update(cx, |this, cx| {
                    match result {
                        Ok(()) => views.iter().for_each(|v| v.update(cx, |v, cx| v.set_title(name.clone(), cx))),
                        Err(e) => this.show_message(format!("Could not rename the session: {e}"), cx),
                    }
                    this.sessions_changed(agent, cx);
                })
                .ok();
            })
            .detach();
        });
        self.show_text_input("Rename Session", &current, run, window, cx);
    }

    /// The `agent` view that has session `id` open moves to a new chat (its transcript will be
    /// moved/deleted, and its process must not write there anymore).
    fn leave_session(&mut self, agent: Agent, id: &str, cx: &mut Context<Self>) {
        for view in self.claude_views() {
            if view.read(cx).agent() == agent && view.read(cx).session_id() == Some(id) {
                view.update(cx, |v, cx| v.clear_session(cx));
            }
        }
    }

    /// Reread the session list in the sidebar and in all `agent` views.
    fn sessions_changed(&mut self, agent: Agent, cx: &mut Context<Self>) {
        for view in self.claude_views() {
            if view.read(cx).agent() == agent {
                view.update(cx, |v, cx| v.reload_history(cx));
            }
        }
        self.refresh_sessions(agent, false, cx);
    }

    /// Archive session `id` (`archive`) or restore it to history. Completes with `false` if it
    /// failed (already shown).
    fn archive_session(&mut self, agent: Agent, id: &str, archive: bool, cx: &mut Context<Self>) -> Task<bool> {
        if archive {
            self.leave_session(agent, id, cx);
        }
        let verb = if archive { "archive" } else { "unarchive" };
        let request = match agent {
            // Only writes a small file, fast enough for the UI thread.
            Agent::Claude => futures::future::ready(claude::archive_session(&self.claude_cwd(), id, archive).map_err(|e| e.to_string())).boxed_local(),
            Agent::Codex => match self.codex_client() {
                Ok(client) => {
                    let request = client.archive(id, archive);
                    async move { request.await.map(drop).map_err(|e| format!("{e:#}")) }.boxed_local()
                }
                Err(e) => futures::future::ready(Err(e)).boxed_local(),
            },
            Agent::Gemini => futures::future::ready(acp::agy::archive(id, archive).map_err(|e| e.to_string())).boxed_local(),
        };
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                if let Err(e) = &result {
                    this.show_message(format!("Could not {verb} the session: {e}"), cx);
                }
                this.sessions_changed(agent, cx);
                result.is_ok()
            })
            .unwrap_or(false)
        })
    }

    fn delete_session(&mut self, agent: Agent, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.sessions(agent);
        let title = s.history.iter().chain(&s.archived).find(|h| h.id == id).map_or("this session", |h| h.title.as_str());
        let message = format!("Delete \u{201c}{title}\u{201d}?");
        let detail = "The conversation transcript is removed from disk. This cannot be undone.";
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), &["Delete", "Cancel"], cx);
        let id = id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let request = this.update(cx, |this, cx| {
                match agent {
                    Agent::Gemini => this.agent_places(agent, cx).iter().for_each(|(v, _)| v.update(cx, |v, cx| v.let_go_of(&id, cx))),
                    _ => this.leave_session(agent, &id, cx),
                }
                match agent {
                    Agent::Claude => futures::future::ready(claude::delete_session(&this.claude_cwd(), &id).map_err(|e| e.to_string())).boxed_local(),
                    Agent::Codex => match this.codex_client() {
                        Ok(client) => {
                            let request = client.delete(&id);
                            async move { request.await.map(drop).map_err(|e| format!("{e:#}")) }.boxed_local()
                        }
                        Err(e) => futures::future::ready(Err(e)).boxed_local(),
                    },
                    Agent::Gemini => {
                        let request = crate::agent_view::on_thread(move || acp::agy::delete(Agent::Gemini.program(), &id));
                        async move { request.await.unwrap_or_else(|_| Err("the delete command stopped".into())) }.boxed_local()
                    }
                }
            });
            let Ok(request) = request else { return };
            let result = request.await;
            this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.show_message(format!("Could not delete the session: {e}"), cx);
                }
                this.sessions_changed(agent, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Session of the `agent` view currently shown in the active pane (or the right side bar).
    fn current_session(&self, agent: Agent, cx: &Context<Self>) -> Option<String> {
        let tab = match self.pane(self.active).active_item() {
            Some(Item::Claude(view)) if view.read(cx).agent() == agent => Some(view),
            _ => None,
        };
        let view = tab.or(self.visible_dock().filter(|v| v.read(cx).agent() == agent))?;
        view.read(cx).session_id().map(str::to_string)
    }

    pub(super) fn sessions_actions(&self, agent: Agent, cx: &Context<Self>) -> Vec<gpui::Stateful<gpui::Div>> {
        vec![self.icon_button("claude-refresh", Icon::Refresh, "Refresh".into(), cx, move |this, _, cx| {
            this.refresh_sessions(agent, true, cx)
        })]
    }

    pub(super) fn render_sessions(&self, agent: Agent, window: &Window, cx: &Context<Self>) -> AnyElement {
        // Account card and toolbar stay on top; only the session list scrolls.
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_account(agent, cx))
            .child(self.render_toolbar(agent, window, cx))
            .child(self.render_session_list(agent, cx))
            .into_any_element()
    }

    /// Contents of the account card while the CLI is not installed. The chat has the install steps and waits for the CLI.
    fn render_missing(&self, agent: Agent, cx: &Context<Self>) -> gpui::Div {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div().flex().items_center().gap(px(10.)).child(agent.color_logo(18.)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(self.color("foreground"))
                        .child(format!("{} isn't installed on this computer.", agent.cli())),
                ),
            )
            .child(
                div()
                    .id("sessions-setup")
                    .flex()
                    .justify_center()
                    .py(px(5.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(self.color("toolbar.activeBackground"))
                    .hover(move |s| s.bg(hover))
                    .text_size(px(12.))
                    .text_color(self.color("foreground"))
                    .child(format!("Set up {}", agent.name()))
                    .on_click(cx.listener(move |this, _, window, cx| this.new_session(agent, window, cx))),
            )
    }

    /// Account card: agent logo + email, and the subscription quota. Collapsed = percentage per limit in the header.
    fn render_account(&self, agent: Agent, cx: &Context<Self>) -> gpui::Div {
        let s = self.sessions(agent);
        let (fg, muted, error) = (self.color("foreground"), self.color("descriptionForeground"), self.color("errorForeground"));
        let now = unix_now();
        let card = div()
            .flex()
            .flex_none()
            .flex_col()
            .m_2()
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(self.hairline())
            .bg(gpui::Rgba { a: 0.03, ..fg });
        if s.missing {
            return card.child(self.render_missing(agent, cx));
        }
        if s.error.is_none() && s.loaded_at.is_none() {
            return card.child(self.account_skeleton(agent, s.usage_open, cx));
        }
        let status = match &s.error {
            Some(_) => "Couldn't load account".to_string(),
            None => s.account.clone().unwrap_or_else(|| "Not signed in".into()),
        };
        let avatar = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(30.))
            .rounded(px(8.))
            .bg(gpui::Rgba { a: 0.14, ..gpui::rgba(agent.palette().accent) })
            .child(agent.color_logo(18.));
        // Collapsed: quota becomes one row of mini bars under the header, email stays whole in the header.
        let summary = (!s.usage_open && s.error.is_none() && !s.limits.is_empty()).then(|| {
            div().flex().gap_3().mt(px(10.)).children(s.limits.iter().map(|l| {
                let percent = l.percent_at(now);
                let bar = match percent >= 90. {
                    true => div().bg(error),
                    false => crate::agent_view::accent_bar(div(), agent.palette()),
                };
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .child(div().flex_none().text_color(muted).child(short_limit_label(l)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(16.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(self.hairline())
                            .child(bar.h_full().rounded_full().w(relative((percent / 100.).clamp(0., 1.) as f32))),
                    )
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(if percent >= 90. { error } else { fg }).child(format!("{percent:.0}%")))
            }))
        });
        let header = div()
            .id("sessions-account")
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .child(avatar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child(agent.name()))
                    .child(div().text_size(px(11.)).text_color(muted).truncate().child(status)),
            )
            .child(icon(if s.usage_open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., muted))
            .on_click(cx.listener(move |this, _, _, cx| {
                let s = this.sessions_mut(agent);
                s.usage_open = !s.usage_open;
                cx.notify();
            }));
        let body = s.usage_open.then(|| {
            let body = div().flex().flex_col().gap(px(10.)).pt(px(12.)).mt(px(10.)).border_t_1().border_color(self.hairline());
            if let Some(e) = &s.error {
                return body.text_size(px(12.)).text_color(error).child(e.clone());
            }
            if s.loaded_at.is_some() && s.limits.is_empty() {
                return body.text_size(px(12.)).text_color(muted).child(match agent {
                    Agent::Gemini => "Type /usage in the chat to see your quota.",
                    _ => "No plan usage limits for this account.",
                });
            }
            let reduce = cx.reduce_motion();
            let limits = s.limits.iter().enumerate().map(|(i, l)| {
                // A reset time already passed shows 0% right away, before new data arrives.
                let percent = l.percent_at(now);
                let bar = match percent >= 90. {
                    true => div().bg(error),
                    false => crate::agent_view::accent_bar(div(), agent.palette()),
                };
                let resets = l.resets_at.filter(|_| percent > 0.).map(|at| format!("Resets {}", crate::agent_view::reset_time(at, now)));
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(12.))
                            .child(div().flex_1().min_w_0().truncate().child(limit_label(l)))
                            .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(if percent >= 90. { error } else { fg }).child(format!("{percent:.0}%"))),
                    )
                    .child(div().h(px(5.)).w_full().rounded_full().bg(self.hairline()).child(usage_fill(bar, (percent / 100.).clamp(0., 1.) as f32, i, s.shine, reduce)))
                    .children(resets.map(|r| div().text_size(px(11.)).text_color(muted).child(r)))
            });
            // ponytail: the usage page is only for Claude subscriptions; Codex has no link until
            // there is a stable official URL.
            let details = (agent == Agent::Claude).then(|| {
                div()
                    .id("claude-usage-details")
                    .self_start()
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(self.color("textLink.foreground"))
                    .hover(|s| s.underline())
                    .child("View usage details")
                    .on_click(cx.listener(|_, _, _, cx| cx.open_url(USAGE_URL)))
            });
            body.children(limits).children(details)
        });
        card.child(header).children(summary).children(body)
    }

    /// Saved tab: bookmarked responses in this folder, newest first. Click = open its session and
    /// scroll to that response; buttons on hover: copy and remove bookmark.
    fn render_saved(&self, agent: Agent, query: &str, list: gpui::Stateful<gpui::Div>, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let s = self.sessions(agent);
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let hover = self.color("list.hoverBackground");
        let accent = icons::color(agent.palette().accent);
        let needle = query.trim().to_lowercase();
        let marks: Vec<_> = crate::bookmarks::for_folder(agent.key(), &self.claude_cwd(), cx)
            .into_iter()
            .filter(|b| needle.is_empty() || b.text.to_lowercase().contains(&needle))
            .collect();
        if marks.is_empty() {
            let text = match needle.is_empty() {
                true => "No saved responses yet. Hover a response in the chat and click the bookmark to save it.".to_string(),
                false => format!("No saved responses match \u{201c}{}\u{201d}.", query.trim()),
            };
            return list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_6()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(icon(Icon::Bookmark, 20., muted))
                    .child(div().text_center().child(text)),
            );
        }
        let small = |id: SharedString, glyph: Icon, tip: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(icon(glyph, 13., muted))
                .tooltip(self.tooltip(tip.into()))
        };
        let rows = marks.into_iter().enumerate().map(|(i, mark)| {
            let session = s.history.iter().chain(&s.archived).find(|h| h.id == mark.session).map(|h| h.title.clone());
            let snippet: String = mark.text.lines().map(str::trim).filter(|l| !l.is_empty()).skip(1).take(2).collect::<Vec<_>>().join(" ");
            let group = SharedString::from(format!("saved-{i}"));
            let (copy_text, remove, open) = (mark.text.clone(), mark.clone(), mark.clone());
            // Floats in the right corner on hover, so it doesn't eat into the title width.
            let actions = div()
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .flex()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(6.))
                .bg(self.color("sideBar.background"))
                .border_1()
                .border_color(self.hairline())
                .opacity(0.)
                .group_hover(group.clone(), |s| s.opacity(1.))
                .child(small(format!("saved-copy-{i}").into(), Icon::Copy, "Copy").on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text.clone()));
                })))
                .child(small(format!("saved-remove-{i}").into(), Icon::X, "Remove bookmark").on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if let Err(e) = crate::bookmarks::toggle(&remove.agent, &remove.session, &remove.cwd, &remove.text, cx) {
                        this.show_message(e, cx);
                    }
                })));
            div()
                .id(("saved-response", i))
                .group(group)
                .relative()
                .flex()
                .flex_none()
                .gap(px(8.))
                .mx_1()
                .px_2()
                .py(px(7.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(div().flex_none().pt(px(2.)).child(icon(Icon::BookmarkFilled, 13., accent)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().min_w_0().truncate().text_color(fg).child(mark.title()))
                                .child(div().flex_none().text_size(px(11.)).text_color(muted).child(crate::agent_view::ago(mark.time()))),
                        )
                        .when(!snippet.is_empty(), |d| d.child(div().text_size(px(12.)).text_color(muted).line_clamp(2).child(snippet)))
                        .children(session.map(|t| {
                            div().flex().items_center().gap_1().text_size(px(11.)).text_color(muted).child(icon(Icon::History, 11., muted)).child(div().min_w_0().truncate().child(t))
                        })),
                )
                .child(actions)
                .on_click(cx.listener(move |this, _, window, cx| this.open_session(agent, &open.session, Some(open.text.clone()), window, cx)))
        });
        list.child(div().flex().flex_col().gap(px(2.)).pt_2().children(rows.collect::<Vec<_>>()))
    }

    /// One skeleton block `h` tall.
    fn bone(&self, h: f32) -> gpui::Div {
        div().flex_none().h(px(h)).rounded(px((h / 2.).min(5.))).bg(gpui::Rgba { a: 0.09, ..self.color("foreground") })
    }

    /// Skeleton pulsing slowly in unison (`anim::looped` clock); still under reduce motion.
    fn shimmer(&self, id: &'static str, agent: Agent, body: gpui::Div, cx: &Context<Self>) -> AnyElement {
        if cx.reduce_motion() {
            return body.into_any_element();
        }
        let id = gpui::ElementId::Name(format!("{id}-{}", agent.name()).into());
        body.with_animation(id, anim::looped(Duration::from_millis(1400)), |d, t| {
            d.opacity(0.5 + 0.5 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos()))
        })
        .into_any_element()
    }

    /// Account card while the account and quota are being read: same shape as the card that will appear.
    fn account_skeleton(&self, agent: Agent, open: bool, cx: &Context<Self>) -> AnyElement {
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(self.bone(30.).w(px(30.)).rounded(px(8.)))
            .child(div().flex().flex_col().flex_1().gap(px(6.)).child(self.bone(11.).w(px(92.))).child(self.bone(9.).w(relative(0.75))));
        let limit = || {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().flex().justify_between().child(self.bone(10.).w(relative(0.4))).child(self.bone(10.).w(px(26.))))
                .child(self.bone(5.).w_full())
                .child(self.bone(8.).w(px(110.)))
        };
        let body = open.then(|| div().flex().flex_col().gap(px(12.)).pt(px(12.)).mt(px(10.)).border_t_1().border_color(self.hairline()).child(limit()).child(limit()));
        self.shimmer("account-skeleton", agent, div().flex().flex_col().child(header).children(body), cx)
    }

    /// Session list while history is being read: headings and rows with varying title widths.
    fn list_skeleton(&self, agent: Agent, cx: &Context<Self>) -> AnyElement {
        const WIDTHS: [f32; 8] = [0.72, 0.55, 0.8, 0.6, 0.68, 0.5, 0.76, 0.58];
        let row = |w: f32| div().flex().flex_none().items_center().justify_between().h(px(28.)).px_2().child(self.bone(10.).w(relative(w))).child(self.bone(8.).w(px(20.)));
        let body = div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(div().px_2().pt_3().pb(px(8.)).child(self.bone(8.).w(px(48.))))
            .children(WIDTHS[..3].iter().map(|w| row(*w)))
            .child(div().px_2().pt_3().pb(px(8.)).child(self.bone(8.).w(px(86.))))
            .children(WIDTHS[3..].iter().map(|w| row(*w)));
        self.shimmer("list-skeleton", agent, body, cx)
    }

    /// New session button + search (turns into a search box), then the Recent/Archived tabs.
    fn render_toolbar(&self, agent: Agent, window: &Window, cx: &Context<Self>) -> gpui::Div {
        let s = self.sessions(agent);
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let hover = self.color("list.hoverBackground");
        let accent = icons::color(agent.palette().accent);
        let query = s.search.read(cx).text();
        // The search box stays open while focused or non-empty; empty + blur = back to the icon.
        let searching = s.search_open && (s.search.focus_handle(cx).is_focused(window) || !query.trim().is_empty());
        let toolbar = div().flex().flex_none().items_center().gap_1().h(px(40.)).px_2();
        // A just-closed search box (Esc, the × button, or blur while empty) is still
        // drawn briefly while shrinking into the search icon.
        if s.was_searching.replace(searching) && !searching {
            s.search_closed.set(Some(Instant::now()));
        }
        let closing = match searching || cx.reduce_motion() {
            true => None,
            false => s.search_closed.get().and_then(|at| anim::exit_progress(at.elapsed(), anim::EXIT)),
        };
        if closing.is_some() {
            self.animate(window);
        }
        let toolbar = if let Some(t) = closing {
            let ghost = div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(28.))
                .pl(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(accent.opacity(0.3))
                .bg(self.color("input.background"))
                .child(icon(Icon::Search, 13., accent))
                .w(relative(0.15 + 0.85 * t))
                .opacity(t);
            toolbar.child(div().flex().flex_1().min_w_0().justify_end().child(ghost))
        } else if searching {
            let focused = s.search.focus_handle(cx).is_focused(window);
            let close = div()
                .id("claude-search-close")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(icon(Icon::X, 11., muted))
                .tooltip(self.tooltip("Close search (Esc)".into()))
                .on_click(cx.listener(move |this, _, _, cx| this.close_search(agent, cx)));
            // The agent's color, like the search button it grows out of.
            let (idle, ring) = (gpui::Rgba::from(accent.opacity(0.3)), gpui::Rgba::from(accent));
            let field = div()
                .id("claude-search-field")
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .h(px(28.))
                .pl(px(8.))
                .pr(px(4.))
                .rounded(px(6.))
                .border_1()
                .bg(self.color("input.background"))
                .cursor_text()
                .child(icon(Icon::Search, 13., accent))
                .child(div().flex_1().min_w_0().h(px(19.)).overflow_hidden().child(s.search.clone()))
                .child(close)
                // Click outside: empty = back to the icon, non-empty = blur but keep the filter.
                .on_mouse_down_out(cx.listener(move |this, _, window, cx| {
                    // Clicks in this input's context menu don't blur it.
                    if !this.menu_open.get() && this.sessions(agent).search.focus_handle(cx).is_focused(window) {
                        window.blur(cx);
                        cx.notify();
                    }
                }))
                .with_spring(
                    "claude-search-focus",
                    SpringAnimation::new(anim::SPRING).to(focused),
                    move |d, phase| {
                        let t = phase.0.clamp(0., 1.);
                        d.border_color(anim::mix(idle, ring, 0.8 * t)).shadow(vec![BoxShadow {
                            color: accent.opacity(0.18 * t),
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(6. * t),
                            spread_radius: px(1. * t),
                            inset: false,
                        }])
                    },
                );
            // The box extends from the icon position (right) to the left while fading in. Not `flex_1`: that would
            // ignore the animated width.
            let input = div().flex().flex_none().child(field).with_animation(
                "claude-search-in",
                Animation::new(Duration::from_millis(240)).with_easing(anim::ease_out_cubic),
                |d, t| d.w(relative(0.15 + 0.85 * t)).opacity(t),
            );
            toolbar.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_search(agent, cx);
                        }
                    }))
                    .child(input),
            )
        } else {
            // Bright pill in the agent's gradient color (dark `on_accent` text, AA contrast) glowing underneath;
            // the glow strengthens on hover.
            let p = agent.palette();
            let ring = p.spectrum.is_some();
            let (white, ink) = (icons::color(0xFFFFFFFF), if ring { self.color("foreground").into() } else { icons::color(p.on_accent) });
            let glow = icons::color(p.accent);
            let halo = move |a: f32, blur: f32| {
                vec![BoxShadow { color: glow.opacity(a), offset: point(px(0.), px(4.)), blur_radius: px(blur), spread_radius: px(-2.), inset: false }]
            };
            let new_session = div()
                .id("claude-new-session")
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .h(px(32.))
                .px_3()
                .relative()
                .rounded_full()
                .cursor_pointer()
                .bg(crate::agent_view::button_gradient(p))
                .children(crate::agent_view::button_ring(p, self.color("sideBar.background")))
                // Glass sheen on the top half; the button contents are drawn afterwards, so on top. Full
                // height with the same radius (the gradient fades out), so its corners follow the pill's curve:
                // a shorter layer gets a smaller radius and pokes out at the corners.
                .child(
                    div().absolute().top_0().bottom_0().left_0().right_0().rounded_full().bg(gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(white.opacity(0.2), 0.),
                        gpui::linear_color_stop(white.opacity(0.), 0.55),
                    )),
                )
                // An occasional shine sweeps the button (woken by `shine_tick` in the `Workspace` render).
                .overflow_hidden()
                .children(crate::anim::shine().0.filter(|_| !cx.reduce_motion()).map(|t| crate::anim::shine_band(t, 32.)))
                .border_1()
                .border_color(white.opacity(0.16))
                .shadow(halo(0.4, 18.))
                .text_color(ink)
                .font_weight(FontWeight::SEMIBOLD)
                .hover(move |s| s.shadow(halo(0.7, 26.)).border_color(white.opacity(0.32)))
                .active(|s| s.opacity(0.88))
                .child(icon(Icon::Plus, 14., ink))
                .child(div().truncate().child("New session"))
                .on_click(cx.listener(move |this, _, window, cx| this.new_session(agent, window, cx)));
            let round = |id: &'static str, glyph: Icon, on: bool| {
                div()
                    .id(id)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(32.))
                    .rounded_full()
                    .border_1()
                    .border_color(accent.opacity(if on { 0.8 } else { 0.3 }))
                    .bg(accent.opacity(if on { 0.24 } else { 0.06 }))
                    .cursor_pointer()
                    .hover(move |s| s.bg(accent.opacity(0.16)).border_color(accent.opacity(0.6)))
                    .child(icon(glyph, 14., accent))
            };
            let filter = round("claude-filter", Icon::Filter, s.filter != Filter::of(agent))
                .tooltip(self.tooltip("Filter sessions".into()))
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    this.open_context_menu(Target::SessionFilter(agent), e.position, cx)
                }));
            let search = round("claude-search", Icon::Search, false)
                .tooltip(self.tooltip("Search sessions".into()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.sessions_mut(agent).search_open = true;
                    window.focus(&this.sessions(agent).search.focus_handle(cx), cx);
                    cx.notify();
                }));
            // Reappears with a fade after the search box closes.
            toolbar.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .child(new_session)
                    .child(filter)
                    .child(search)
                    .with_animation("claude-toolbar-in", Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), |d, t| d.opacity(t)),
            )
        };
        let palette = agent.palette();
        // Tab track styled as a segmented control: one pill tinted with the agent gradient sliding
        // under the labels, clickable or draggable (snaps to the nearest side on release).
        let target = s.tab as f32;
        let now = Instant::now();
        let pos = match s.tab_press {
            Some((_, Some(drag))) => drag,
            _ if s.tab_pos.target() == target => {
                if s.tab_pos.is_running(now) {
                    self.animate(window);
                }
                s.tab_pos.value_at(now)
            }
            _ => target,
        };
        let pill = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(pos / TABS as f32))
            .w(relative(1. / TABS as f32))
            .rounded_full()
            .border_1()
            .border_color(accent.opacity(0.4))
            .bg(crate::agent_view::accent_gradient(palette, 90., 0.22))
            .when(s.tab_press.is_some_and(|p| p.1.is_some()), |d| {
                d.shadow(vec![BoxShadow { color: accent.opacity(0.35), offset: point(px(0.), px(2.)), blur_radius: px(8.), spread_radius: px(0.), inset: false }])
            });
        let label = |text: &'static str, count: Option<usize>, on: bool| {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .text_color(if on { fg } else { muted })
                .when(on, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(text)
                .children(count.filter(|n| *n > 0).map(|n| div().text_size(px(11.)).text_color(muted).child(n.to_string())))
        };
        let track = s.tab_track.clone();
        let x_of = |e: gpui::Point<gpui::Pixels>| f32::from(e.x);
        let tabs = div()
            .id("sessions-tabs")
            .relative()
            .flex_none()
            .mx_2()
            .mt_1()
            .h(px(32.))
            .p(px(3.))
            .rounded_full()
            .border_1()
            .border_color(self.hairline())
            .bg(self.hairline())
            .cursor_pointer()
            .when(s.tab_press.is_some_and(|p| p.1.is_some()), |d| d.child(crate::hold_cursor(gpui::CursorStyle::ClosedHand)))
            .text_size(px(12.))
            .child(
                div()
                    .relative()
                    .size_full()
                    .child(gpui::canvas(move |bounds, _, _| track.set(bounds), |_, _, _, _| {}).absolute().size_full())
                    .child(pill)
                    .child({
                        let saved = crate::bookmarks::for_folder(agent.key(), &self.claude_cwd(), cx).len();
                        let on = |i: usize| (pos - i as f32).abs() < 0.5;
                        div()
                            .relative()
                            .size_full()
                            .flex()
                            .child(label("Recent", None, on(TAB_RECENT)))
                            .child(label("Archived", Some(s.archived.len()), on(TAB_ARCHIVED)))
                            .child(label("Saved", Some(saved), on(TAB_SAVED)))
                    }),
            )
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                this.sessions_mut(agent).tab_press = Some((x_of(e.position), None));
                cx.notify();
            }))
            .on_mouse_move(cx.listener(move |this, e: &gpui::MouseMoveEvent, _, cx| {
                let s = this.sessions_mut(agent);
                let Some((start, _)) = s.tab_press else { return };
                if e.pressed_button != Some(gpui::MouseButton::Left) {
                    return;
                }
                let (x, b) = (x_of(e.position), s.tab_track.get());
                // Small threshold so a click that moves slightly is still a click.
                if (x - start).abs() > 3. || s.tab_press.is_some_and(|p| p.1.is_some()) {
                    s.tab_press = Some((start, Some(tab_position(x, f32::from(b.left()), f32::from(b.size.width)))));
                    cx.notify();
                }
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseUpEvent, _, cx| {
                this.release_tab(agent, x_of(e.position), cx);
            }))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseUpEvent, _, cx| {
                this.release_tab(agent, x_of(e.position), cx);
            }));
        div().flex().flex_none().flex_col().child(toolbar).child(tabs)
    }

    /// Session list per group: open in the editor, then per day.
    fn render_session_list(&self, agent: Agent, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let s = self.sessions(agent);
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let hover = self.color("list.hoverBackground");
        let accent = icons::color(agent.palette().accent);
        let open: Vec<OpenSession> = self
            .claude_views()
            .iter()
            .filter_map(|v| {
                let v = v.read(cx);
                let id = v.session_id().filter(|_| v.agent() == agent)?.to_string();
                Some(OpenSession { id, title: v.full_title().unwrap_or(agent.name()).to_string(), busy: v.is_busy() })
            })
            .collect();
        let list = div().id("claude-sessions").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().px_1().pb_2();
        if !s.lists_loaded {
            return list.child(self.list_skeleton(agent, cx));
        }
        let query = s.search.read(cx).text();
        if s.tab == TAB_SAVED {
            return self.render_saved(agent, &query, list, cx);
        }
        let mut rows = match s.tab {
            TAB_ARCHIVED => session_rows(&s.archived, &[], &query, agent),
            _ => session_rows(&s.history, &open, &query, agent),
        };
        let branch = s.branch.as_ref().filter(|_| s.filter.branch_only);
        rows.retain(|r| r.modified.is_none() || branch.is_none_or(|b| r.branch.as_ref() == Some(b)));
        let more = rows.len().saturating_sub(s.shown);
        rows.truncate(s.shown);
        let empty = if !rows.is_empty() {
            None
        } else if s.tab == TAB_ARCHIVED && s.archived.is_empty() {
            Some((Icon::Archive, "No archived sessions. Right-click a session to archive it.".to_string()))
        } else if !query.trim().is_empty() {
            Some((Icon::Search, format!("No sessions match \u{201c}{}\u{201d}.", query.trim())))
        } else if let Some(branch) = branch {
            Some((Icon::Filter, format!("No sessions on branch {branch}.")))
        } else {
            Some((Icon::History, if s.filter.scope == Scope::All { "No conversations yet." } else { "No conversations yet in this folder." }.to_string()))
        };
        let current = self.current_session(agent, cx);
        let own = self.claude_cwd();
        let mut index = 0usize;
        let offset = platform::utc_offset_seconds();
        let groups = group_rows(rows, unix_now(), offset).into_iter().map(|(group, rows)| {
            let count = (group == Group::Open).then(|| div().text_color(muted).child(rows.len().to_string()));
            let heading = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px_2()
                .pt_3()
                .pb_1()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(group.label())
                .children(count);
            let items = rows.into_iter().map(|row| {
                index += 1;
                let selected = current.as_deref() == Some(row.id.as_str());
                let marker = row.open.then(|| {
                    let d = div().size(px(7.)).rounded_full();
                    match row.busy {
                        true => d.bg(accent),
                        false => d.border_1().border_color(accent),
                    }
                });
                let when = match (row.busy, row.modified) {
                    (true, _) => div().text_color(accent).child("working"),
                    (false, None) => div().text_color(muted).child("now"),
                    (false, Some(t)) if group <= Group::Yesterday => div().text_color(muted).child(crate::agent_view::ago(t)),
                    (false, Some(t)) => {
                        let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                        div().text_color(muted).child(day_label(secs, offset, group))
                    }
                };
                let bar = div().absolute().left_0().top(px(7.)).bottom(px(7.)).w(px(2.)).rounded_full().bg(accent);
                let tip = row_tip(&row, offset);
                // Titles alone don't tell the projects apart. `agy` leaves out the folder it runs in.
                let folder = row.cwd.as_ref().filter(|c| s.filter.scope != Scope::Project && (agent != Agent::Gemini || !same_project(&own, c, &[]))).and_then(|c| Some(c.file_name()?.to_string_lossy().into_owned()));
                let id = row.id;
                div()
                    .id(("claude-session", index))
                    .tooltip(self.tooltip(tip.into()))
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(self.color("list.inactiveSelectionBackground")).child(bar))
                    .hover(move |s| s.bg(hover))
                    // Only the "In editor" group has markers; other titles align with the heading.
                    .children(marker.map(|m| div().flex().flex_none().w(px(9.)).justify_center().child(m)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if selected || row.open || row.unread { fg } else { anim::mix(fg, muted, 0.35) })
                            .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(row.title),
                    )
                    .children(folder.map(|f| div().flex_none().max_w(px(90.)).truncate().text_size(px(11.)).text_color(muted).child(f)))
                    .when(row.unread, |d| d.child(div().flex_none().size(px(6.)).rounded_full().bg(accent)))
                    .child(when.flex_none().text_size(px(11.)))
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener({
                        let id = id.clone();
                        move |this, e: &gpui::MouseDownEvent, _, cx| this.open_context_menu(Target::ClaudeSession(agent, id.clone()), e.position, cx)
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_session(agent, &id, None, window, cx)))
            });
            div().flex().flex_col().gap(px(1.)).child(heading).children(items.collect::<Vec<_>>())
        });
        let empty = empty.map(|(glyph, text)| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .px_4()
                .py_6()
                .text_size(px(12.))
                .text_color(muted)
                .child(icon(glyph, 20., muted))
                .child(div().text_center().child(text))
        });
        let more = (more > 0).then(|| {
            div()
                .id("sessions-more")
                .flex()
                .flex_none()
                .justify_center()
                .my_2()
                .py(px(5.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .text_size(px(12.))
                .text_color(muted)
                .child(format!("Show older sessions ({more})"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sessions_mut(agent).shown += PAGE;
                    cx.notify();
                }))
        });
        list.children(groups.collect::<Vec<_>>())
            .children(more)
            .children(empty)
    }

    /// Finished pressing the Recent/Archived tab: the pill animates from its current position to the target side.
    fn release_tab(&mut self, agent: Agent, x: f32, cx: &mut Context<Self>) {
        let s = self.sessions_mut(agent);
        let Some((_, dragged)) = s.tab_press.take() else { return };
        let b = s.tab_track.get();
        let tab = tab_release(dragged, x, f32::from(b.left()), f32::from(b.size.width));
        let now = Instant::now();
        let from = dragged.unwrap_or(s.tab as f32);
        s.tab_pos = anim::Tween::new(from, Duration::from_millis(260));
        s.tab_pos.set(tab as f32, now);
        s.tab = tab;
        cx.notify();
    }

    fn close_search(&mut self, agent: Agent, cx: &mut Context<Self>) {
        self.sessions_mut(agent).search_open = false;
        self.sessions(agent).search.update(cx, |v, cx| v.set_text("", cx));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(id: &str, title: &str) -> SessionInfo {
        SessionInfo::new(id, title, UNIX_EPOCH)
    }

    #[test]
    fn rows_merge_open_sessions_and_filter() {
        let history = [saved("a", "Fix login bug"), saved("b", "Add dark theme")];
        let open = [
            OpenSession { id: "b".into(), title: "Add dark theme toggle".into(), busy: true },
            OpenSession { id: "c".into(), title: "New chat".into(), busy: false },
        ];
        let rows = session_rows(&history, &open, "", Agent::Claude);
        let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b"], "new unsaved session on top");
        assert_eq!((rows[0].modified, rows[0].open), (None, true));
        assert_eq!((rows[2].title.as_str(), rows[2].busy), ("Add dark theme toggle", true), "latest title from the view");
        assert!(!rows[1].open);

        let mut history = history;
        (history[1].branch, history[1].cwd) = (Some("feat/theme".into()), Some("D:/shop".into()));
        history[1].first_message = Some("paint it blue".into());
        let found = |query: &str, agent: Agent| session_rows(&history, &open, query, agent).into_iter().map(|r| r.id).collect::<Vec<_>>().concat();
        assert_eq!((found("  LOGIN ", Agent::Claude), found("feat", Agent::Claude)), ("a".into(), "b".into()));
        assert_eq!((found("shop", Agent::Claude), found("shop", Agent::Codex)), ("".into(), "b".into()));
        assert_eq!((found("Blue", Agent::Claude), found("Blue", Agent::Codex)), ("".into(), "b".into()));
        assert_eq!((found("shop", Agent::Gemini), found("title: SHOP", Agent::Gemini), found("title:dark", Agent::Gemini)), ("b".into(), "".into(), "b".into()));
        history[1].unread = true;
        let marked = |open: &[OpenSession]| session_rows(&history, open, "", Agent::Codex).iter().filter(|r| r.unread).count();
        assert_eq!((marked(&[]), marked(&[OpenSession { id: "b".into(), title: "B".into(), busy: false }])), (1, 0), "an open one is being read");
    }

    #[test]
    fn sessions_of_other_projects_do_not_go_on_here() {
        let trees = ["C:/repo", "C:/repo-wt"].map(PathBuf::from);
        let same = |cwd: &str, dir: &str, trees: &[PathBuf]| same_project(Path::new(cwd), Path::new(dir), trees);
        assert!(same("C:/repo", "C:/repo-wt/src", &trees) && !same("C:/repo", "C:/other", &trees));
        let folders = |cwd: &str| same_folder_in(&trees, Path::new(cwd));
        let cwd = "c:/Repo/src".replace('/', std::path::MAIN_SEPARATOR_STR);
        assert_eq!(folders(&cwd), ["C:/repo/src", "C:/repo-wt/src"].map(PathBuf::from));
        assert!(folders("C:/other").is_empty());
        assert!(same("C:/plain", "c:/Plain", &[]) && !same("C:/plain", "C:/plain/sub", &[]) && !same("C:/plain/sub", "C:/plain", &[]));
    }

    #[test]
    fn rows_group_by_local_day_with_open_first() {
        let day = 86400;
        // 2026-01-10 01:00 at UTC+7 = 2026-01-09 18:00 UTC.
        let (offset, now) = (7 * 3600, 20_462 * day + 18 * 3600);
        let row = |id: &str, secs: Option<i64>, open: bool| Row {
            id: id.into(),
            title: id.into(),
            modified: secs.map(|s| UNIX_EPOCH + Duration::from_secs(s as u64)),
            open,
            busy: false,
            cwd: None,
            branch: None,
            first_message: None,
            unread: false,
        };
        let rows = vec![
            row("new", None, true),
            row("today", Some(now - 3600), false),
            // 23:30 yesterday local time, even though in UTC it is still the same day.
            row("yesterday", Some(now - 2 * 3600), false),
            row("open-old", Some(now - 40 * day), true),
            row("week", Some(now - 5 * day), false),
            row("month", Some(now - 20 * day), false),
            row("older", Some(now - 90 * day), false),
        ];
        let groups: Vec<(Group, Vec<String>)> =
            group_rows(rows, now, offset).into_iter().map(|(g, rows)| (g, rows.into_iter().map(|r| r.id).collect())).collect();
        let expect = |g, ids: &[&str]| (g, ids.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(groups, [
            expect(Group::Open, &["new", "open-old"]),
            expect(Group::Today, &["today"]),
            expect(Group::Yesterday, &["yesterday"]),
            expect(Group::Week, &["week"]),
            expect(Group::Month, &["month"]),
            expect(Group::Older, &["older"]),
        ]);
    }

    #[test]
    fn row_tooltip_has_the_whole_title_and_time() {
        let row = |title: &str, busy| Row { id: "a".into(), title: title.into(), modified: Some(UNIX_EPOCH + Duration::from_secs(1_796_551_500)), open: busy, busy, cwd: None, branch: None, first_message: None, unread: false };
        assert_eq!(row_tip(&row("A long title", false), 7 * 3600), "A long title\nLast active Dec 6, 17:05");
        assert_eq!(row_tip(&row("A", true), 0), "A\nWorking now");
        assert_eq!(row_tip(&Row { modified: None, ..row("New", false) }, 0), "New");
        assert!(row_tip(&row(&"é".repeat(301), false), 0).starts_with(&format!("{}…\n", "é".repeat(300))));
    }

    #[test]
    fn old_rows_show_weekday_or_date() {
        // 2026-12-06 10:00 UTC (Sunday); at UTC+7 still the same date.
        let secs = 1_796_551_200;
        assert_eq!(day_label(secs, 7 * 3600, Group::Week), "Sun");
        assert_eq!(day_label(secs, 7 * 3600, Group::Month), "Dec 6");
        assert_eq!(day_label(951_782_400, 0, Group::Older), "Feb 29", "leap year");
        // 23:30 UTC Dec 31 = Jan 1 at UTC+7.
        assert_eq!(day_label(1_798_759_800, 7 * 3600, Group::Older), "Jan 1");
    }

    #[test]
    fn tab_pill_follows_mouse_and_snaps() {
        // 300 px track starting at x=10, three pills @100 px; the pill center follows the mouse.
        assert_eq!(tab_position(60., 10., 300.), 0., "center of the first pill");
        assert_eq!(tab_position(160., 10., 300.), 1.);
        assert_eq!(tab_position(260., 10., 300.), 2., "center of the last pill");
        assert_eq!(tab_position(110., 10., 300.), 0.5);
        assert_eq!((tab_position(-50., 10., 300.), tab_position(500., 10., 300.)), (0., 2.), "clamped");
        assert_eq!((tab_release(Some(0.4), 0., 10., 300.), tab_release(Some(1.6), 0., 10., 300.)), (0, 2), "drag: nearest tab");
        assert_eq!((tab_release(None, 100., 10., 300.), tab_release(None, 120., 10., 300.), tab_release(None, 309., 10., 300.)), (0, 1, 2), "click: the clicked tab");
    }

    #[test]
    fn limit_labels() {
        let limit = |kind: &str, model: Option<&str>| Limit { kind: kind.into(), model: model.map(Into::into), percent: 0., resets_at: None };
        assert_eq!(limit_label(&limit("session", None)), "Session (5hr)");
        assert_eq!(limit_label(&limit("weekly_all", None)), "Weekly (7 day)");
        assert_eq!(limit_label(&limit("weekly_scoped", Some("Fable"))), "Fable limit");
        assert_eq!(limit_label(&limit("monthly_extra", None)), "Monthly extra");
        let short: Vec<_> = [limit("session", None), limit("weekly_all", None), limit("weekly_scoped", Some("Fable"))].iter().map(short_limit_label).collect();
        assert_eq!(short, ["5h", "Week", "Fable"]);
    }
}
