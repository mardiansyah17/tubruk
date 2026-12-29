//! Git in the workspace: repo status (explorer colors, branch in the status bar), Source Control view
//! like VS Code (Repositories section, Changes with stage/unstage/discard/commit, and commit history
//! Graph), index version as the base of the editor's gutter diff, and blame of the active line.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use git::{Branch, Change, Commit, CommitOptions, Entry, FileChange, GraphRow, LineChange, Operation, RefKind, Repo, Stash, Status};
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, BorderStyle, ClickEvent, Context, Entity, EntityId, Focusable, FontWeight, Hsla, MouseButton, MouseDownEvent, PathBuilder,
    Pixels, PromptLevel, Rgba, SharedString, Task, WeakEntity, Window, canvas, deferred, div, point, prelude::*, px,
    quad, size, uniform_list,
};

use super::chrome::{MenuEntry, MenuRun, item};
use super::context_menu::Target;
use super::{Item, Workspace};
use crate::EditorView;
use crate::editor_view::{CollapseCursors, InsertLineAfter, MoveDown, MoveUp, Newline};
use crate::icons::{Icon, file_icon, icon};

mod hosting;

/// Maximum number of commits in the graph.
const LOG_LIMIT: usize = 500;
/// Spacing between graph lanes (px).
const LANE: f32 = 12.;

/// Git operations that touch a remote.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Remote {
    Fetch,
    Pull,
    Push,
    /// Pull then push.
    Sync,
    /// Push a branch that has no upstream yet and make it its upstream.
    Publish,
}

impl Remote {
    fn busy_label(self) -> &'static str {
        match self {
            Remote::Fetch => "Fetching…",
            Remote::Pull => "Pulling…",
            Remote::Push => "Pushing…",
            Remote::Sync => "Synchronizing…",
            Remote::Publish => "Publishing…",
        }
    }
}

/// Contents of the branch picker.
#[derive(Clone, Copy)]
pub(super) enum BranchPick {
    /// Switch branch (local, or create a local one tracking a remote branch), or create a new branch.
    Checkout,
    /// Delete a local branch other than the active one.
    Delete,
}

/// Blame item in the status bar.
pub(super) struct BlameStatus {
    pub(super) text: String,
    pub(super) tooltip: String,
    /// Commit of that line (`None` = not committed yet) in repo `root`.
    pub(super) hash: Option<String>,
    pub(super) root: PathBuf,
}

/// Commit menu action in the graph: (workspace, repo, commit hash, ...).
type CommitRun = Box<dyn Fn(&mut Workspace, Repo, String, &mut Window, &mut Context<Workspace>)>;

/// Action on the selected stash.
#[derive(Clone, Copy)]
pub(super) enum StashAction {
    Apply,
    Pop,
    Drop,
    View,
}

impl StashAction {
    fn title(self) -> &'static str {
        match self {
            StashAction::Apply => "Pick a stash to apply",
            StashAction::Pop => "Pick a stash to pop",
            StashAction::Drop => "Pick a stash to drop",
            StashAction::View => "Pick a stash to view",
        }
    }
}

/// Contents of `file` before (`parent`, old path if renamed) and after `rev`; a side that doesn't exist
/// is empty. Read on a background thread.
fn commit_file_texts(repo: &Repo, rev: &str, parent: Option<&str>, file: &FileChange) -> (String, String) {
    let old_path = file.orig.as_ref().unwrap_or(&file.path);
    let before = parent.filter(|_| file.change != Change::Added).and_then(|p| repo.file_at(p, old_path));
    let after = (file.change != Change::Deleted).then(|| repo.file_at(rev, &file.path)).flatten();
    (before.unwrap_or_default(), after.unwrap_or_default())
}

/// Run `op` in `repo` (background thread). `branch` = active branch, for Publish.
fn remote_job(repo: &Repo, op: Remote, branch: &str) -> Result<(), String> {
    match op {
        Remote::Fetch => repo.fetch(),
        Remote::Pull => repo.pull(),
        Remote::Push => repo.push(),
        Remote::Sync => repo.pull().and_then(|_| repo.push()),
        Remote::Publish => {
            let remotes = repo.remotes()?;
            // ponytail: several remotes → `origin`, or the first one if there's none; VS Code
            // shows a remote picker. Add a picker if someone needs it.
            let remote = remotes
                .iter()
                .find(|r| *r == "origin")
                .or(remotes.first())
                .ok_or("This repository has no remotes to publish to. Use Publish to GitHub / Publish to GitLab, or add one with Git: Add Remote.")?;
            repo.publish(remote, branch)
        }
    }
}

/// `main` from `origin/main`.
fn local_name(remote_branch: &str) -> &str {
    remote_branch.split_once('/').map_or(remote_branch, |(_, name)| name)
}

/// Branch name from input: spaces become `-` (like VS Code's `git.branchWhitespaceChar`);
/// `None` if empty or starting with `-` (git would read it as an option).
fn branch_name(input: &str) -> Option<String> {
    let name = input.split_whitespace().collect::<Vec<_>>().join("-");
    (!name.is_empty() && !name.starts_with('-')).then_some(name)
}

/// Toast message for a git error: only the first line if it's long (e.g. hook output); the full one
/// is in Output.
fn git_failure(e: &str) -> String {
    // Askpass prompt closed by the user (Escape).
    if e.contains("unable to read askpass response") {
        return "Git: authentication was cancelled".into();
    }
    let mut lines = e.lines().filter(|l| !l.trim().is_empty());
    let first = lines.next().unwrap_or("git failed");
    match lines.next() {
        Some(_) => format!("Git: {first} (see Git: Show Output for details)"),
        None => format!("Git: {first}"),
    }
}

/// `git.optimisticUpdate`: estimated status after stage/unstage of `paths` (files/folders relative
/// to the repo, `.` = all), shown before git finishes; the refresh afterwards corrects it.
fn optimistic(entries: &mut Vec<Entry>, paths: &[PathBuf], stage: bool) {
    let hit = |e: &Entry| paths.iter().any(|p| p.as_os_str() == "." || e.path.starts_with(p));
    for e in entries.iter_mut().filter(|e| hit(e)) {
        match stage {
            true => {
                let Some(c) = e.unstaged.take() else { continue };
                e.staged = match (e.staged, c) {
                    (Some(Change::Added), Change::Deleted) => None,
                    (Some(Change::Added), _) | (_, Change::Untracked) => Some(Change::Added),
                    (_, Change::Conflict) => Some(Change::Modified),
                    (_, c) => Some(c),
                };
            }
            // An unstaged rename becomes two entries (deleted + new): left alone until refresh.
            false if e.orig.is_none() => {
                let Some(c) = e.staged.take() else { continue };
                e.unstaged = match (c, e.unstaged) {
                    (Change::Added, _) => Some(Change::Untracked),
                    (_, Some(u)) => Some(u),
                    (c, None) => Some(c),
                };
            }
            false => {}
        }
    }
    entries.retain(|e| e.staged.is_some() || e.unstaged.is_some());
}

/// `git.inputValidation` warning for line `line` of the commit message: the subject (line 0) is limited
/// to `subject` characters, other lines to `body`.
fn validate_message(text: &str, line: usize, subject: usize, body: usize) -> Option<String> {
    let limit = if line == 0 { subject } else { body };
    let len = text.split('\n').nth(line)?.chars().count();
    (limit > 0 && len > limit).then(|| format!("{} characters over {limit} in current line", len - limit))
}

/// File history (`Repo::file_history`, newest first) → the file's change in each commit: the path in
/// the older commit is the path before the rename.
pub(super) fn history_changes(history: Vec<(Commit, PathBuf)>) -> Vec<(Commit, FileChange)> {
    let paths: Vec<PathBuf> = history.iter().map(|(_, p)| p.clone()).collect();
    history
        .into_iter()
        .enumerate()
        .map(|(i, (commit, path))| {
            let orig = paths.get(i + 1).filter(|p| **p != path).cloned();
            let change = if commit.parents.is_empty() { Change::Added } else if orig.is_some() { Change::Renamed } else { Change::Modified };
            (commit, FileChange { change, path, orig })
        })
        .collect()
}

/// Commit message history browsable with ↑/↓ in the message input, stored in
/// `<config>/commit-history.json` so it survives closing the editor.
// ponytail: one history for all repos and windows (last writer wins); VS Code
// stores it per repo in workspace storage.
#[derive(Default)]
struct MessageHistory {
    /// Oldest first.
    entries: Vec<String>,
    /// Entry currently shown; `None` = the user's draft.
    pos: Option<usize>,
    draft: String,
}

/// Number of messages kept.
const HISTORY_MAX: usize = 50;

impl MessageHistory {
    fn file() -> Option<PathBuf> {
        platform::config_dir().map(|d| d.join("commit-history.json"))
    }

    fn load(file: Option<PathBuf>) -> Self {
        let entries = file.and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { entries, ..Default::default() }
    }

    fn save(&self, file: Option<PathBuf>) {
        let Some(file) = file else { return };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        // Failing to write the history shouldn't disturb a commit that already succeeded.
        serde_json::to_vec(&self.entries).ok().map(|json| platform::write_atomic(&file, &json));
    }

    fn push(&mut self, message: String) {
        self.entries.retain(|m| *m != message);
        self.entries.push(message);
        let over = self.entries.len().saturating_sub(HISTORY_MAX);
        self.entries.drain(..over);
        self.pos = None;
    }

    /// Previous message; `current` is saved as the draft when browsing starts.
    fn prev(&mut self, current: &str) -> Option<String> {
        let pos = match self.pos {
            None => {
                self.draft = current.to_string();
                self.entries.len().checked_sub(1)?
            }
            Some(p) => p.checked_sub(1)?,
        };
        self.pos = Some(pos);
        Some(self.entries[pos].clone())
    }

    /// Next message, then the draft; `None` if not browsing.
    fn next(&mut self) -> Option<String> {
        let pos = self.pos?;
        self.pos = (pos + 1 < self.entries.len()).then_some(pos + 1);
        Some(self.pos.map_or_else(|| self.draft.clone(), |p| self.entries[p].clone()))
    }
}

/// One row of the tree view: a folder (repo-relative path, label; chains of single folders are merged
/// like `scm.compactFolders`) or a file (item index).
#[derive(Clone, Debug, PartialEq)]
enum TreeItem {
    Dir(PathBuf, String),
    File(usize),
}

/// Arrange `files` (index, relative path) into a tree: folders first then files, each sorted by name.
fn tree_rows(files: &[(usize, &Path)]) -> Vec<(usize, TreeItem)> {
    fn walk(prefix: &Path, depth: usize, files: &[(usize, &Path)], out: &mut Vec<(usize, TreeItem)>) {
        let mut dirs: std::collections::BTreeMap<std::ffi::OsString, Vec<(usize, &Path)>> = Default::default();
        let mut leaves = Vec::new();
        for &(i, path) in files {
            let mut rest = path.strip_prefix(prefix).unwrap_or(path).components();
            let first = rest.next().map(|c| c.as_os_str().to_os_string()).unwrap_or_default();
            match rest.next() {
                Some(_) => dirs.entry(first).or_default().push((i, path)),
                None => leaves.push((i, path)),
            }
        }
        for (name, sub) in dirs {
            let mut dir = prefix.join(name);
            // Merge as long as all of the folder's contents are in the same single subfolder.
            loop {
                let next: Vec<_> = sub
                    .iter()
                    .map(|(_, p)| {
                        let mut rest = p.strip_prefix(&dir).unwrap_or(p).components();
                        let first = rest.next();
                        rest.next().and(first)
                    })
                    .collect();
                match next.first() {
                    Some(Some(c)) if next.iter().all(|n| n == &Some(*c)) => dir.push(c),
                    _ => break,
                }
            }
            let label = dir.strip_prefix(prefix).unwrap_or(&dir).to_string_lossy().replace('\\', "/");
            out.push((depth, TreeItem::Dir(dir.clone(), label)));
            walk(&dir, depth + 1, &sub, out);
        }
        leaves.sort_by_key(|(_, p)| p.file_name().map(|n| n.to_os_string()));
        out.extend(leaves.into_iter().map(|(i, _)| (depth, TreeItem::File(i))));
    }
    let mut out = Vec::new();
    walk(Path::new(""), 0, files, &mut out);
    out
}

#[derive(Clone, Copy)]
enum Section {
    Repos,
    Changes,
    Graph,
}

/// Files just committed, flying from the change list to the new commit at the top of the graph.
struct Flight {
    /// (path, change, row bounds) in window coordinates.
    files: Vec<(PathBuf, Change, Bounds<Pixels>)>,
    /// Number of this flight, for animation ids; `None` until the new commit is in the graph.
    landing: Option<usize>,
}

/// Bounds from the last frame of the Source Control view, for [`Flight`].
#[derive(Default)]
struct ScmBounds {
    view: Bounds<Pixels>,
    graph: Option<Bounds<Pixels>>,
    /// Visible file rows: (path, staged side).
    files: HashMap<(PathBuf, bool), Bounds<Pixels>>,
}

const FLIGHT: Duration = Duration::from_millis(620);
/// The new commit's row glows as the files arrive, then fades.
const LANDING: Duration = Duration::from_millis(1300);

/// Progress 0..1 of file `i` of `n` at time `t` of the flight: they leave shortly after each other.
fn flight_progress(i: usize, n: usize, t: f32) -> f32 {
    let delay = 0.4 * i as f32 / n.max(1) as f32;
    let t = ((t - delay) / 0.6).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

pub(super) struct GitState {
    flight: Option<Flight>,
    flights: usize,
    bounds: Rc<RefCell<ScmBounds>>,
    /// All repos in the project folder with their status, in `Repo::discover_all` order.
    repos: Vec<(Repo, Status)>,
    /// Root of the repo selected in the Source Control view (changes, commit, graph).
    selected: Option<PathBuf>,
    /// History of the selected repo.
    commits: Vec<Commit>,
    graph: Vec<GraphRow>,
    /// Most important change per absolute path; folders also mark changes inside them.
    decorations: HashMap<PathBuf, Change>,
    /// Commit message input.
    pub(super) message: Entity<EditorView>,
    refresh: Option<Task<()>>,
    /// Collapsed sections, in `Section` order.
    collapsed: [bool; 3],
    commit_menu: bool,
    /// Last `MERGE_MSG` filled into the commit message input (once per message, so it
    /// doesn't come back if the user deletes it).
    merge_prefill: Option<String>,
    /// Label of the remote operation in progress (status bar); one per window.
    pub(super) busy: Option<&'static str>,
    history: MessageHistory,
    /// Files selected in the change list (relative path, staged side) for multi-file actions
    /// (Ctrl/Shift+click), and the file where Shift+click started.
    selection: Vec<(PathBuf, bool)>,
    anchor: Option<(PathBuf, bool)>,
    /// Collapsed folders in the tree view.
    collapsed_dirs: Vec<(Group, PathBuf)>,
    rows: RefCell<RowsMemo>,
    /// Tree/list view chosen with the button; `None` = `scm.defaultViewMode`.
    tree: Option<bool>,
    /// The repo list is searched again on the next refresh (startup, Refresh, a `.git` folder changed).
    pub(super) rediscover: bool,
    /// (repo root, ref signature) of the history currently shown.
    log_key: Option<(PathBuf, String)>,
    /// Last index blob id per absolute path of open documents.
    index_ids: HashMap<PathBuf, String>,
    /// Per gitignored top-level folder seen changing (`target/`, ...): whether git tracks files inside it
    /// anyway. Asked once in the background, forgotten when git state changes (see `git_untouched_by`).
    pub(super) tracked_in: HashMap<PathBuf, bool>,
    /// Repos already notified about exceeding `git.statusLimit`.
    limit_warned: Vec<PathBuf>,
    /// Last `git status` error already shown: refresh runs on every file change, the same
    /// error (e.g. `safe.directory`) doesn't need to appear again.
    status_error: Option<String>,
    /// Commit opened in the graph (hash) with the files it changed.
    expanded: Option<(String, Vec<FileChange>)>,
    /// Blame of the active line for the status bar (`git.blame.statusBarItem.enabled`).
    pub(super) blame_status: Option<BlameStatus>,
    /// (view, line, version) whose blame is being requested/shown.
    blame_key: Option<(EntityId, usize, u64)>,
    blame_view: Option<WeakEntity<EditorView>>,
    blame_task: Option<Task<()>>,
    /// The graph shows all branches, not just HEAD and its upstream.
    all_branches: bool,
    /// Repo roots opened via Open Repository (may be outside the project folder), and repos
    /// closed via Close Repository (excluded from repo discovery results).
    opened: Vec<PathBuf>,
    closed: Vec<PathBuf>,
    /// Repos owned by the GitHub/GitLab account for the Clone picker; loaded once each time the picker opens.
    host_repos: Option<Vec<git::hosting::RemoteRepo>>,
}

impl GitState {
    pub(super) fn new(message: Entity<EditorView>) -> Self {
        Self {
            flight: None,
            flights: 0,
            bounds: Default::default(),
            repos: Vec::new(),
            selected: None,
            commits: Vec::new(),
            graph: Vec::new(),
            decorations: HashMap::new(),
            message,
            refresh: None,
            collapsed: [false; 3],
            commit_menu: false,
            merge_prefill: None,
            busy: None,
            history: MessageHistory::load(MessageHistory::file()),
            selection: Vec::new(),
            anchor: None,
            collapsed_dirs: Vec::new(),
            rows: RefCell::default(),
            tree: None,
            expanded: None,
            rediscover: true,
            log_key: None,
            index_ids: HashMap::new(),
            tracked_in: HashMap::new(),
            limit_warned: Vec::new(),
            status_error: None,
            host_repos: None,
            blame_status: None,
            blame_key: None,
            blame_view: None,
            blame_task: None,
            all_branches: false,
            opened: Vec::new(),
            closed: Vec::new(),
        }
    }

    pub(super) fn decoration(&self, path: &Path) -> Option<Change> {
        self.decorations.get(path).copied()
    }

    /// The selected repo with its status.
    pub(super) fn current(&self) -> Option<&(Repo, Status)> {
        self.repos.iter().find(|(r, _)| self.selected.as_ref() == Some(&r.root))
    }

    pub(super) fn repo(&self) -> Option<&Repo> {
        self.current().map(|(r, _)| r)
    }

    /// Status of the selected repo (empty if there's no repo).
    pub(super) fn status(&self) -> &Status {
        static EMPTY: Status = Status { branch: None, upstream: None, ahead: 0, behind: 0, unborn: false, operation: None, merge_message: None, entries: Vec::new() };
        self.current().map_or(&EMPTY, |(_, s)| s)
    }

    /// Innermost repo containing `path` (a nested repo wins over its parent).
    pub(super) fn repo_for(&self, path: &Path) -> Option<&(Repo, Status)> {
        deepest(&self.repos, path)
    }

    /// Number of changed files across all repos (activity bar badge).
    pub(super) fn change_count(&self) -> usize {
        self.repos.iter().map(|(_, s)| s.entries.len()).sum()
    }

    /// Change list rows of the selected repo (see `change_rows`) with the order of their files,
    /// rebuilt only when something they are made from differs from the last call.
    /// `untracked` = `git.untrackedChanges`.
    fn rows(&self, untracked: &str, tree: bool) -> ChangeList {
        self.rows.borrow_mut().get(self.selected.as_deref(), &self.status().entries, untracked, tree, &self.collapsed_dirs)
    }

    /// Indices of the selected repo's entries that belong to group `group` (`untracked` = `git.untrackedChanges`).
    fn group_entries(&self, group: Group, untracked: &str) -> Vec<usize> {
        group_of(&self.status().entries, group, untracked)
    }

    /// Paths staged by "Stage All Changes" of group `group`: `.` if that means all files of
    /// that group, otherwise its file list (conflicted files are staged via the Merge Changes group,
    /// which checks their conflict markers).
    fn stage_all_paths(&self, group: Group, untracked: &str) -> Vec<PathBuf> {
        match group == Group::Changes && untracked == "mixed" && self.group_entries(Group::Merge, untracked).is_empty() {
            true => vec![".".into()],
            false => self.group_entries(group, untracked).into_iter().map(|i| self.status().entries[i].path.clone()).collect(),
        }
    }

    /// Entries affected by an action on file `path` (side `staged`): all selected files on the same
    /// side if `path` is part of the selection, otherwise just `path`.
    fn targets(&self, path: &Path, staged: bool) -> Vec<usize> {
        let entries = &self.status().entries;
        let selected = self.selection.len() > 1 && self.selection.iter().any(|(p, s)| p == path && *s == staged);
        (0..entries.len())
            .filter(|&i| match selected {
                true => self.selection.iter().any(|(p, s)| *p == entries[i].path && *s == staged),
                false => entries[i].path == path,
            })
            .collect()
    }

    /// Paths for stage/unstage of `entries` (a rename's old path is included when unstaging).
    fn target_paths(&self, entries: &[usize], staged: bool) -> Vec<PathBuf> {
        entries.iter().filter_map(|&i| self.status().entries.get(i)).flat_map(|e| entry_paths(e, staged)).collect()
    }
}

/// Change list group, in display order like VS Code.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Group {
    /// Conflicted files (not staged yet).
    Merge,
    Staged,
    Changes,
    /// Untracked files, if `git.untrackedChanges` = `separate`.
    Untracked,
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// (group, file count)
    Header(Group, usize),
    /// (entry index, staged, tree depth)
    File(usize, bool, usize),
    /// Folder in the tree view: (group, repo-relative path, label, depth, open)
    Folder(Group, PathBuf, String, usize, bool),
}

/// Change list rows: group title then its files (flat, or a tree if `tree`).
/// `untracked` = `git.untrackedChanges`, `collapsed` = folders closed in the tree.
fn change_rows(entries: &[Entry], untracked: &str, tree: bool, collapsed: &[(Group, PathBuf)]) -> Vec<Row> {
    let mut rows = Vec::new();
    for group in [Group::Merge, Group::Staged, Group::Changes, Group::Untracked] {
        let staged = group == Group::Staged;
        let members = group_of(entries, group, untracked);
        if members.is_empty() {
            continue;
        }
        rows.push(Row::Header(group, members.len()));
        if !tree {
            rows.extend(members.into_iter().map(|i| Row::File(i, staged, 0)));
            continue;
        }
        let files: Vec<(usize, &Path)> = members.iter().map(|&i| (i, entries[i].path.as_path())).collect();
        // Contents of collapsed folders are skipped.
        let mut folded: Option<PathBuf> = None;
        for (depth, item) in tree_rows(&files) {
            let path = match &item {
                TreeItem::Dir(dir, _) => dir.as_path(),
                TreeItem::File(i) => entries[*i].path.as_path(),
            };
            if folded.as_ref().is_some_and(|f| path.starts_with(f)) {
                continue;
            }
            folded = None;
            rows.push(match item {
                TreeItem::Dir(dir, label) => {
                    let open = !collapsed.iter().any(|(g, d)| *g == group && *d == dir);
                    if !open {
                        folded = Some(dir.clone());
                    }
                    Row::Folder(group, dir, label, depth, open)
                }
                TreeItem::File(i) => Row::File(i, staged, depth),
            });
        }
    }
    rows
}

/// Change list rows, and the displayed files in order (path, staged side) for Shift+click.
type ChangeList = (Rc<Vec<Row>>, Rc<Vec<(PathBuf, bool)>>);

/// The change list as last built, with everything it was built from: Source Control is drawn on
/// every `Workspace` render, the tree of a large change list is not cheap to arrange, and comparing
/// the inputs can't go stale the way invalidating at every place that touches them could.
#[derive(Default)]
struct RowsMemo {
    root: Option<PathBuf>,
    entries: Vec<Entry>,
    untracked: String,
    tree: bool,
    collapsed: Vec<(Group, PathBuf)>,
    rows: Rc<Vec<Row>>,
    /// Displayed files in order (path, staged side), for Shift+click.
    order: Rc<Vec<(PathBuf, bool)>>,
}

impl RowsMemo {
    fn get(&mut self, root: Option<&Path>, entries: &[Entry], untracked: &str, tree: bool, collapsed: &[(Group, PathBuf)]) -> ChangeList {
        let same = self.root.as_deref() == root && self.entries == entries && self.untracked == untracked && self.tree == tree && self.collapsed == collapsed;
        if !same {
            let rows = change_rows(entries, untracked, tree, collapsed);
            let order = rows
                .iter()
                .filter_map(|r| match r {
                    Row::File(i, staged, _) => Some((entries[*i].path.clone(), *staged)),
                    _ => None,
                })
                .collect();
            *self = Self {
                root: root.map(Path::to_path_buf),
                entries: entries.to_vec(),
                untracked: untracked.to_string(),
                tree,
                collapsed: collapsed.to_vec(),
                rows: Rc::new(rows),
                order: Rc::new(order),
            };
        }
        (self.rows.clone(), self.order.clone())
    }
}

/// Indices of `entries` that belong to group `group` (`untracked` = `git.untrackedChanges`).
fn group_of(entries: &[Entry], group: Group, untracked: &str) -> Vec<usize> {
    (0..entries.len())
        .filter(|&i| match (group, entries[i].unstaged) {
            (Group::Staged, _) => entries[i].staged.is_some(),
            (Group::Merge, c) => c == Some(Change::Conflict),
            (Group::Changes, Some(Change::Untracked)) => untracked == "mixed",
            (Group::Changes, c) => c.is_some_and(|c| c != Change::Conflict),
            (Group::Untracked, c) => untracked == "separate" && c == Some(Change::Untracked),
        })
        .collect()
}

/// Paths for stage/unstage of folder `dir` in group `group`: only that group's files inside it, not
/// the whole folder contents (which may hold files of other groups, e.g. untracked or conflicted).
fn folder_paths(entries: &[Entry], group: Group, dir: &Path, untracked: &str) -> Vec<PathBuf> {
    let staged = group == Group::Staged;
    group_of(entries, group, untracked).into_iter().filter(|&i| entries[i].path.starts_with(dir)).flat_map(|i| entry_paths(&entries[i], staged)).collect()
}

fn deepest<'a, T>(repos: &'a [(Repo, T)], path: &Path) -> Option<&'a (Repo, T)> {
    repos.iter().filter(|(r, _)| path.starts_with(&r.root)).max_by_key(|(r, _)| r.root.components().count())
}

/// Explorer decorations: each changed file, and its parent folders with their most important change.
/// Like VS Code, a deleted file doesn't mark its folders: the explorer has no row that would explain the color.
fn decorate(decorations: &mut HashMap<PathBuf, Change>, root: &Path, entries: &[Entry]) {
    for entry in entries {
        let Some(change) = entry.change() else { continue };
        let mut path = root.join(&entry.path);
        while path != root && path.starts_with(root) {
            let slot = decorations.entry(path.clone()).or_insert(change);
            *slot = (*slot).min(change);
            if change == Change::Deleted {
                break;
            }
            path.pop();
        }
    }
}

fn side(entry: &Entry, staged: bool) -> Option<Change> {
    if staged { entry.staged } else { entry.unstaged }
}

/// Paths touched on unstage: the old path is included so a rename is undone completely.
fn entry_paths(entry: &Entry, staged: bool) -> Vec<PathBuf> {
    let orig = if staged { entry.orig.clone() } else { None };
    std::iter::once(entry.path.clone()).chain(orig).collect()
}

/// Draw the lane lines and commit dot of one graph row.
/// `merge` = `Some(commit merge)` draws the commit dot; `None` only the lane lines (file row
/// of the opened commit).
fn paint_graph(bounds: Bounds<Pixels>, row: &GraphRow, colors: &[Hsla], merge: Option<bool>, background: Hsla, window: &mut Window) {
    let color = |lane: usize| colors[lane % colors.len()];
    let x = |lane: usize| bounds.left() + px(8. + LANE * lane as f32);
    let (top, bottom) = (bounds.top(), bounds.bottom());
    let mid = top + bounds.size.height / 2.;
    let mut segment = |from: gpui::Point<Pixels>, to: gpui::Point<Pixels>, ctrl: gpui::Point<Pixels>, c: Hsla| {
        let mut path = PathBuilder::stroke(px(1.5));
        path.move_to(from);
        if from.x == to.x { path.line_to(to) } else { path.curve_to(to, ctrl) }
        if let Ok(path) = path.build() {
            window.paint_path(path, c);
        }
    };
    for &(a, b) in &row.top {
        segment(point(x(a), top), point(x(b), mid), point(x(a), mid), color(a));
    }
    for &(a, b) in &row.bottom {
        segment(point(x(a), mid), point(x(b), bottom), point(x(b), mid), color(b));
    }
    // A merge commit is drawn as a ring.
    let Some(merge) = merge else { return };
    let r = px(4.);
    let dot = Bounds::new(point(x(row.lane) - r, mid - r), size(r * 2., r * 2.));
    let c = color(row.lane);
    let (fill, border) = if merge { (background, px(1.5)) } else { (c, px(0.)) };
    window.paint_quad(quad(dot, r, fill, border, c, BorderStyle::Solid));
}

/// Result of re-reading git on a background thread.
struct GitScan {
    repos: Vec<(Repo, Result<Status, String>)>,
    /// Root of the selected repo.
    selected: PathBuf,
    /// (ref signature, history) of the selected repo; `None` = refs unchanged, the old history is kept.
    log: Option<(String, Vec<Commit>)>,
    /// Index contents per view; `None` = its index blob id is the same as before (not re-read).
    bases: Vec<Option<Option<String>>>,
    /// Index blob id per view path (`""` = not in the index).
    ids: Vec<(PathBuf, String)>,
}

impl Workspace {
    /// Re-read git status, history, and the index version of open documents, in the background,
    /// after `delay` (a new request within that delay replaces the old one). To stay cheap in
    /// big repos: the repo list is only searched again when needed (`GitState::rediscover`), `git log`
    /// only if the ref signature (`show-ref --head`) changed, and index contents only for files whose
    /// index blob id changed.
    // ponytail: every burst of file changes in the project (including gitignored folders,
    // e.g. `target/` during a build) triggers `git status` in all repos; the delay makes it run once
    // at the end of the burst. If a folder with dozens of repos feels slow, refresh only the repos
    // whose changed paths are inside them.
    pub(super) fn refresh_git(&mut self, delay: Duration, cx: &mut Context<Self>) {
        // `git status` runs programs named in `.git/config`. Without repositories nothing else here runs Git either.
        let Some(project) = self.project.as_ref().filter(|_| self.trusted) else { return };
        let root = project.root.clone();
        let (depth, selected) = (self.settings.git_scan_depth, self.git.selected.clone());
        let known_repos: Option<Vec<Repo>> =
            (!self.git.rediscover && !self.git.repos.is_empty()).then(|| self.git.repos.iter().map(|(r, _)| r.clone()).collect());
        self.git.rediscover = false;
        let (opened, closed) = (self.git.opened.clone(), self.git.closed.clone());
        let log_key = self.git.log_key.clone();
        let all = self.git.all_branches;
        let old_ids = self.git.index_ids.clone();
        let views: Vec<(Entity<EditorView>, PathBuf)> =
            self.views().into_iter().filter_map(|v| Some((v.clone(), v.read(cx).editor.path()?))).collect();
        let paths: Vec<PathBuf> = views.iter().map(|(_, p)| p.clone()).collect();
        self.git.refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let result = cx
                .background_executor()
                .spawn(async move {
                    let repos = known_repos.unwrap_or_else(|| {
                        let mut repos = Repo::discover_all(&root, depth);
                        repos.retain(|r| !closed.contains(&r.root));
                        for root in opened {
                            if repos.iter().all(|r| r.root != root) {
                                repos.push(Repo { root });
                            }
                        }
                        repos
                    });
                    let repos: Vec<_> = repos.into_iter().map(|r| {
                        let status = r.status();
                        (r, status)
                    }).collect();
                    let selected = selected.filter(|s| repos.iter().any(|(r, _)| &r.root == s)).or_else(|| Some(repos.first()?.0.root.clone()))?;
                    let log = repos.iter().find(|(r, _)| r.root == selected).and_then(|(r, _)| {
                        // The graph mode is part of the signature so switching modes re-reads the history.
                        let signature = format!("{all}
{}", r.refs_signature());
                        let unchanged = log_key.as_ref().is_some_and(|(root, sig)| *root == selected && *sig == signature);
                        (!unchanged).then(|| (signature, r.log(LOG_LIMIT, all).unwrap_or_default()))
                    });
                    // Index blob ids of all open files, one `ls-files` per repo.
                    let mut ids: Vec<(PathBuf, String)> = Vec::new();
                    for (repo, _) in &repos {
                        let rels: Vec<PathBuf> =
                            paths.iter().filter(|p| deepest(&repos, p).is_some_and(|(r, _)| r == repo)).filter_map(|p| repo.relative(p)).collect();
                        if rels.is_empty() {
                            continue;
                        }
                        let found = repo.index_ids(&rels).unwrap_or_default();
                        ids.extend(rels.into_iter().map(|rel| {
                            let id = found.iter().find(|(p, _)| *p == rel).map(|(_, id)| id.clone()).unwrap_or_default();
                            (repo.root.join(rel), id)
                        }));
                    }
                    let bases = paths
                        .iter()
                        .map(|p| {
                            let id = ids.iter().find(|(q, _)| q == p).map(|(_, id)| id.as_str());
                            if id.is_some() && old_ids.get(p).map(String::as_str) == id {
                                return None;
                            }
                            Some(deepest(&repos, p).and_then(|(repo, _)| repo.index_text(&repo.relative(p)?)))
                        })
                        .collect();
                    Some(GitScan { repos, selected, log, bases, ids })
                })
                .await;
            this.update(cx, |this, cx| this.set_git_state(result, views, cx)).ok();
        }));
    }

    fn set_git_state(&mut self, result: Option<GitScan>, views: Vec<(Entity<EditorView>, PathBuf)>, cx: &mut Context<Self>) {
        self.flush_git_log();
        self.git.decorations.clear();
        let Some(GitScan { repos, selected, log, bases, ids }) = result else {
            self.git.repos.clear();
            self.git.selected = None;
            self.git.commits.clear();
            self.git.graph.clear();
            self.git.log_key = None;
            self.git.index_ids.clear();
            for (view, _) in views {
                view.update(cx, |v, cx| v.set_diff_base(None, cx));
            }
            return cx.notify();
        };
        let mut error = None;
        let limit = self.settings.git_status_limit;
        let mut over_limit = Vec::new();
        self.git.repos = repos
            .into_iter()
            .map(|(repo, status)| {
                let mut status = status.unwrap_or_else(|e| {
                    error.get_or_insert(format!("git status failed in {}: {e}", repo.root.display()));
                    Status::default()
                });
                // `git.statusLimit`: the list is truncated so the view stays light.
                if limit > 0 && status.entries.len() > limit {
                    status.entries.truncate(limit);
                    if !self.git.limit_warned.contains(&repo.root) {
                        over_limit.push(repo.root.clone());
                    }
                }
                (repo, status)
            })
            .collect();
        for root in over_limit {
            self.show_message(
                format!("The git repository at \"{}\" has too many active changes, only the first {limit} are shown (git.statusLimit).", root.display()),
                cx,
            );
            self.git.limit_warned.push(root);
        }
        self.git.selected = Some(selected.clone());
        if error != self.git.status_error {
            self.git.status_error = error.clone();
            if let Some(e) = error {
                self.show_message(e, cx);
            }
        }
        for (repo, status) in &self.git.repos {
            decorate(&mut self.git.decorations, &repo.root, &status.entries);
        }
        if let Some((signature, log)) = log {
            // Refs changed (commit, checkout, ...): the file history in Timeline is re-read too.
            self.timeline.generation += 1;
            self.git.graph = git::graph(&log);
            self.git.commits = log;
            self.git.log_key = Some((selected, signature));
            self.start_flight(cx);
        }
        self.git.index_ids = ids.into_iter().collect();
        let known: Vec<EntityId> = views.iter().map(|(v, _)| v.entity_id()).collect();
        for ((view, _), base) in views.into_iter().zip(bases) {
            if let Some(base) = base {
                view.update(cx, |v, cx| v.set_diff_base(base, cx));
            }
        }
        let branch = self.git.status().branch.clone().unwrap_or_default();
        self.git.message.update(cx, |m, cx| m.set_placeholder(format!("Message ({}Enter to commit on \"{branch}\")", crate::secondary_prefix()), cx));
        if let Some(message) = self.git.status().merge_message.clone()
            && self.git.merge_prefill.as_ref() != Some(&message)
            && self.git.message.read(cx).text().trim().is_empty()
        {
            // Cursor at the start so the beginning of the message is visible.
            self.git.message.update(cx, |m, cx| {
                m.set_text(&message, cx);
                m.select_range(0..0, cx);
            });
            self.git.merge_prefill = Some(message);
        }
        // Views opened while the status was being read don't have a diff base yet.
        for view in self.views().into_iter().filter(|v| !known.contains(&v.entity_id())) {
            self.load_diff_base(&view, cx);
        }
        cx.notify();
    }

    /// Gutter diff base for a newly created view (repo already known).
    pub(super) fn load_diff_base(&self, view: &Entity<EditorView>, cx: &mut Context<Self>) {
        let Some(path) = view.read(cx).editor.path() else { return };
        let Some((repo, _)) = self.git.repo_for(&path) else { return };
        let (Some(rel), repo) = (repo.relative(&path), repo.clone()) else { return };
        let view = view.downgrade();
        cx.spawn(async move |_, cx| {
            let base = cx.background_executor().spawn(async move { repo.index_text(&rel) }).await;
            view.update(cx, |v, cx| v.set_diff_base(base, cx)).ok();
        })
        .detach();
    }

    /// Run a git operation in the selected repo (background), report errors, then refresh the status.
    /// Resolves `true` on success.
    fn run_git(&mut self, cx: &mut Context<Self>, op: impl FnOnce(&Repo) -> Result<(), String> + Send + 'static) -> Task<bool> {
        let repo = self.git.repo().cloned();
        self.run_git_in(repo, cx, op)
    }

    fn run_git_in(
        &mut self,
        repo: Option<Repo>,
        cx: &mut Context<Self>,
        op: impl FnOnce(&Repo) -> Result<(), String> + Send + 'static,
    ) -> Task<bool> {
        let Some(repo) = repo else {
            self.show_message("This folder is not a git repository".into(), cx);
            return Task::ready(false);
        };
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { op(&repo) }).await;
            this.update(cx, |this, cx| {
                this.flush_git_log();
                if let Err(e) = &result {
                    this.show_message(git_failure(e), cx);
                }
                this.refresh_git(Duration::ZERO, cx);
            })
            .ok();
            result.is_ok()
        })
    }

    /// Graph: all branches ↔ HEAD and its upstream.
    pub(super) fn toggle_graph_branches(&mut self, cx: &mut Context<Self>) {
        self.git.all_branches = !self.git.all_branches;
        self.refresh_git(Duration::ZERO, cx);
    }

    /// Refresh from the user: the repo list is searched again too.
    pub(super) fn force_refresh_git(&mut self, cx: &mut Context<Self>) {
        self.git.rediscover = true;
        self.refresh_git(Duration::ZERO, cx);
    }

    /// Files in the project changed: a `.git` folder appearing/disappearing outside known repos (e.g.
    /// `git init`/`git clone` from the terminal) makes the repo list be searched again.
    pub(super) fn git_paths_changed(&mut self, paths: &[PathBuf]) {
        let known = |root: &Path| self.git.repos.iter().any(|(r, _)| r.root == root);
        self.git.rediscover |= paths.iter().any(|p| {
            p.ancestors().any(|a| a.file_name().is_some_and(|n| n == ".git") && a.parent().is_some_and(|root| !known(root) || !a.exists()))
        });
    }

    /// Changes confined to the gitignored top-level folders `dirs` (a build writing `target/`) can't
    /// alter any status: no repo lives inside them and git tracks nothing there. A folder not asked
    /// about yet counts as touching git this time, and is looked up in the background for the next.
    pub(super) fn git_untouched_by(&mut self, dirs: &[PathBuf], cx: &mut Context<Self>) -> bool {
        let mut untouched = true;
        for dir in dirs {
            if self.git.repos.iter().any(|(r, _)| r.root.starts_with(dir)) {
                return false;
            }
            let Some((repo, _)) = self.git.repo_for(dir) else { continue };
            match self.git.tracked_in.get(dir) {
                Some(tracked) => untouched &= !tracked,
                None => {
                    untouched = false;
                    let (repo, dir) = (repo.clone(), dir.clone());
                    cx.spawn(async move |this, cx| {
                        let Ok(rel) = dir.strip_prefix(&repo.root).map(Path::to_path_buf) else { return };
                        // On failure the folder stays unknown: its changes keep refreshing git.
                        let Ok(tracked) = cx.background_executor().spawn(async move { repo.tracks_any(&rel) }).await else { return };
                        this.update(cx, |this, _| _ = this.git.tracked_in.insert(dir, tracked)).ok();
                    })
                    .detach();
                }
            }
        }
        untouched
    }

    /// Move the git command log to the Output tab.
    fn flush_git_log(&mut self) {
        for line in git::take_log() {
            self.panel.log(&line);
        }
    }

    /// `git.showOutput`: Output tab with the git command log.
    pub(super) fn show_git_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_git_log();
        self.show_panel(super::panel::PanelTab::Output, window, cx);
    }

    pub(super) fn stage_paths(&mut self, paths: Vec<PathBuf>, stage: bool, cx: &mut Context<Self>) {
        if self.settings.git_optimistic
            && let Some((_, status)) = self.git.repos.iter_mut().find(|(r, _)| self.git.selected.as_ref() == Some(&r.root))
        {
            optimistic(&mut status.entries, &paths, stage);
            cx.notify();
        }
        self.run_git(cx, move |repo| if stage { repo.stage(&paths) } else { repo.unstage(&paths) }).detach();
    }

    /// Select repo `root` in the Source Control view.
    fn select_repo(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.git.selected.as_ref() == Some(&root) {
            return;
        }
        self.git.selected = Some(root);
        // The old repo's graph isn't shown while the new repo's history is being read.
        self.git.commits.clear();
        self.git.graph.clear();
        self.git.log_key = None;
        let branch = self.git.status().branch.clone().unwrap_or_default();
        self.git.message.update(cx, |m, cx| m.set_placeholder(format!("Message ({}Enter to commit on \"{branch}\")", crate::secondary_prefix()), cx));
        self.refresh_git(Duration::ZERO, cx);
        cx.notify();
    }

    /// Repo of the active file (may be a nested repo), or the selected repo in Source Control: its branch
    /// shows in the status bar and git commands from the palette act on it.
    pub(super) fn active_git(&self, cx: &App) -> Option<&(Repo, Status)> {
        let active = self.active_view().and_then(|v| v.read(cx).editor.path());
        active.and_then(|p| self.git.repo_for(&p)).or(self.git.current())
    }

    /// Repo rooted at `root`, or `active_git` if `None`; no repo → message to the user.
    fn git_repo(&mut self, root: Option<&Path>, cx: &mut Context<Self>) -> Option<(Repo, Status)> {
        let found = match root {
            Some(root) => self.git.repos.iter().find(|(r, _)| r.root == root),
            None => self.active_git(cx),
        };
        let found = found.cloned();
        if found.is_none() {
            self.show_message("This folder is not a git repository".into(), cx);
        }
        found
    }

    /// Fetch/pull/push/sync/publish in repo `root` (see `git_repo`). Push and Sync of a branch
    /// without an upstream become Publish, like VS Code.
    pub(super) fn git_remote(&mut self, op: Remote, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, status)) = self.git_repo(root.as_deref(), cx) else { return };
        if self.git.busy.is_some() {
            return self.show_message("Another git operation is still running".into(), cx);
        }
        let branch = status.branch.clone().filter(|b| b != "HEAD").unwrap_or_default();
        let op = match op {
            Remote::Push | Remote::Sync if status.upstream.is_none() => Remote::Publish,
            op => op,
        };
        if op == Remote::Publish && branch.is_empty() {
            return self.show_message("Check out a branch before publishing".into(), cx);
        }
        if op == Remote::Publish && status.unborn {
            return self.show_message("Commit something before publishing the branch".into(), cx);
        }
        let run = move |this: &mut Self, cx: &mut Context<Self>| {
            this.git.busy = Some(op.busy_label());
            cx.notify();
            let task = this.run_git_in(Some(repo), cx, move |repo| remote_job(repo, op, &branch));
            cx.spawn(async move |this, cx| {
                task.await;
                this.update(cx, |this, cx| {
                    this.git.busy = None;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        };
        if op != Remote::Sync || !self.settings.git_confirm_sync {
            return run(self, cx);
        }
        let upstream = status.upstream.unwrap_or_default();
        let message = format!("This action will pull and push commits from and to \"{upstream}\".");
        let answer = window.prompt(PromptLevel::Info, &message, None, &["OK", "OK, Don't Ask Again", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| match answer {
                Ok(0) => run(this, cx),
                Ok(1) => {
                    this.update_setting("git.confirmSync", false.into(), cx);
                    run(this, cx)
                }
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Branch picker for repo `root` (the list is read in the background first).
    pub(super) fn pick_branch(&mut self, pick: BranchPick, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let list = repo.clone();
            let branches = cx.background_executor().spawn(async move { list.branches() }).await;
            this.update_in(cx, |this, window, cx| match branches {
                Ok(branches) => this.show_branch_picker(repo, branches, pick, window, cx),
                Err(e) => this.show_message(git_failure(&e), cx),
            })
            .ok();
        })
        .detach();
    }

    fn show_branch_picker(&mut self, repo: Repo, branches: Vec<Branch>, pick: BranchPick, window: &mut Window, cx: &mut Context<Self>) {
        let locals: Vec<String> = branches.iter().filter(|b| !b.remote).map(|b| b.name.clone()).collect();
        let mut actions: Vec<(Icon, String, String, MenuRun)> = Vec::new();
        let title = match pick {
            BranchPick::Checkout => {
                let r = repo.clone();
                let create: MenuRun = Box::new(move |this, window, cx| this.input_branch_name(r.clone(), None, window, cx));
                actions.push((Icon::Plus, "Create new branch…".into(), String::new(), create));
                for b in branches {
                    let detail = match (b.head, b.remote) {
                        (true, _) => format!("Current • {} • {}", b.hash, b.subject),
                        (_, true) => format!("Remote branch at {} • {}", b.hash, b.subject),
                        _ => format!("{} • {}", b.hash, b.subject),
                    };
                    // A remote branch that already has a local branch of the same name: switch to the local one.
                    let has_local = locals.iter().any(|l| l == local_name(&b.name));
                    let (track, target) = match b.remote {
                        true if !has_local => (true, b.name.clone()),
                        true => (false, local_name(&b.name).to_string()),
                        false => (false, b.name.clone()),
                    };
                    let r = repo.clone();
                    let run: MenuRun = Box::new(move |this, _, cx| {
                        let target = target.clone();
                        this.run_git_in(Some(r.clone()), cx, move |repo| match track {
                            true => repo.checkout_tracking(&target),
                            false => repo.checkout(&target),
                        })
                        .detach();
                    });
                    actions.push((Icon::Git, b.name, detail, run));
                }
                "Select a branch to checkout"
            }
            BranchPick::Delete => {
                for b in branches.into_iter().filter(|b| !b.remote && !b.head) {
                    let (r, name) = (repo.clone(), b.name.clone());
                    let run: MenuRun = Box::new(move |this, window, cx| this.delete_branch(r.clone(), name.clone(), window, cx));
                    actions.push((Icon::Git, b.name, format!("{} • {}", b.hash, b.subject), run));
                }
                if actions.is_empty() {
                    return self.show_message("There are no other local branches to delete".into(), cx);
                }
                "Select a branch to delete"
            }
        };
        self.show_action_picker(title, Icon::Git, actions, window, cx);
    }

    /// Delete local branch `name`; an unmerged one is force-deleted after confirmation.
    fn delete_branch(&mut self, repo: Repo, name: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (r, n) = (repo.clone(), name.clone());
            let result = cx.background_executor().spawn(async move { r.delete_branch(&n, false) }).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.refresh_git(Duration::ZERO, cx),
                Err(e) if e.contains("not fully merged") => {
                    let message = format!("The branch \"{name}\" is not fully merged. Delete anyway?");
                    let answer = window.prompt(PromptLevel::Warning, &message, None, &["Delete Branch", "Cancel"], cx);
                    cx.spawn(async move |this, cx| {
                        if answer.await == Ok(0) {
                            this.update(cx, |this, cx| this.run_git_in(Some(repo), cx, move |r| r.delete_branch(&name, true)).detach()).ok();
                        }
                    })
                    .detach();
                }
                Err(e) => this.show_message(git_failure(&e), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Branch name input: new (from HEAD, then switch to it), or a new name for the active
    /// branch `current`.
    fn input_branch_name(&mut self, repo: Repo, current: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let renaming = current.is_some();
        let title = if renaming { "Rename Branch" } else { "New Branch Name" };
        let run = Box::new(move |this: &mut Self, input: String, _: &mut Window, cx: &mut Context<Self>| {
            let Some(name) = branch_name(&input) else { return this.show_message("Enter a valid branch name".into(), cx) };
            this.run_git_in(Some(repo.clone()), cx, move |r| if renaming { r.rename_branch(&name) } else { r.create_branch(&name, None) }).detach();
        });
        self.show_text_input(title, current.as_deref().unwrap_or(""), run, window, cx);
    }

    /// Create a new branch (`root`: see `git_repo`).
    pub(super) fn new_branch(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((repo, _)) = self.git_repo(root.as_deref(), cx) {
            self.input_branch_name(repo, None, window, cx);
        }
    }

    /// Rename the active branch (`root`: see `git_repo`).
    pub(super) fn rename_branch(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, status)) = self.git_repo(root.as_deref(), cx) else { return };
        match status.branch.filter(|b| b != "HEAD") {
            Some(branch) => self.input_branch_name(repo, Some(branch), window, cx),
            None => self.show_message("Check out a branch before renaming it".into(), cx),
        }
    }

    /// Repo menu in the Repositories section (right click / More button).
    pub(super) fn scm_repo_menu(&self, root: &Path) -> Vec<MenuEntry> {
        let unpublished = self.git.repos.iter().find(|(r, _)| r.root == root).is_some_and(|(_, s)| s.upstream.is_none());
        let remote = |label: &'static str, op: Remote| {
            let root = root.to_path_buf();
            item(label, None, move |this, window, cx| this.git_remote(op, Some(root.clone()), window, cx))
        };
        let branch = |label: &'static str, run: fn(&mut Workspace, Option<PathBuf>, &mut Window, &mut Context<Workspace>)| {
            let root = root.to_path_buf();
            item(label, None, move |this, window, cx| run(this, Some(root.clone()), window, cx))
        };
        let mut entries = vec![remote("Pull", Remote::Pull), remote("Push", Remote::Push), remote("Fetch", Remote::Fetch)];
        entries.push(if unpublished { remote("Publish Branch", Remote::Publish) } else { remote("Sync", Remote::Sync) });
        entries.extend([
            None,
            branch("Checkout to…", |this, root, window, cx| this.pick_branch(BranchPick::Checkout, root, window, cx)),
            branch("Create Branch…", Workspace::new_branch),
            branch("Rename Branch…", Workspace::rename_branch),
            branch("Delete Branch…", |this, root, window, cx| this.pick_branch(BranchPick::Delete, root, window, cx)),
            None,
            branch("Stash", |this, root, window, cx| this.stash_save(false, false, root, window, cx)),
            branch("Stash (Include Untracked)", |this, root, window, cx| this.stash_save(true, false, root, window, cx)),
            branch("Stash Staged", |this, root, window, cx| this.stash_save(false, true, root, window, cx)),
            branch("Apply Latest Stash", |this, root, window, cx| this.pick_stash(StashAction::Apply, true, root, window, cx)),
            branch("Apply Stash…", |this, root, window, cx| this.pick_stash(StashAction::Apply, false, root, window, cx)),
            branch("Pop Latest Stash", |this, root, window, cx| this.pick_stash(StashAction::Pop, true, root, window, cx)),
            branch("Pop Stash…", |this, root, window, cx| this.pick_stash(StashAction::Pop, false, root, window, cx)),
            branch("Drop Stash…", |this, root, window, cx| this.pick_stash(StashAction::Drop, false, root, window, cx)),
            branch("View Stash…", |this, root, window, cx| this.pick_stash(StashAction::View, false, root, window, cx)),
            None,
            branch("Create Tag…", Workspace::create_tag),
            branch("Delete Tag…", Workspace::delete_tag),
            branch("Push Tags", |this, root, _, cx| this.push_tags(root, cx)),
            branch("Add Remote…", Workspace::add_remote),
            branch("Remove Remote…", Workspace::remove_remote),
            branch("Create Worktree…", Workspace::create_worktree),
            branch("Open Worktree…", |this, root, window, cx| this.pick_worktree(false, root, window, cx)),
            branch("Delete Worktree…", |this, root, window, cx| this.pick_worktree(true, root, window, cx)),
            None,
            branch("Close Repository", |this, root, _, cx| this.git_close_repository(root, cx)),
            item("Show Git Output", None, |this, window, cx| this.show_git_output(window, cx)),
        ]);
        entries
    }

    /// Git hunk menu at line `line` of editor `view`: click on a change bar in the gutter, or part
    /// of the gutter's right-click menu. Empty if that line isn't changed.
    pub(super) fn hunk_menu(&self, view: &Entity<EditorView>, line: usize, window: &Window, cx: &Context<Self>) -> Vec<MenuEntry> {
        let Some(hunk) = view.read(cx).hunk_at(line) else { return Vec::new() };
        let (stage_view, revert_view, staged) = (view.clone(), view.clone(), hunk.clone());
        vec![
            item("Stage Change", self.shortcut(window, &super::GitStageSelectedRanges), move |this, _, cx| {
                this.stage_hunks(&stage_view, vec![staged.clone()], cx)
            }),
            item("Revert Change", self.shortcut(window, &super::GitRevertSelectedRanges), move |_, _, cx| {
                revert_view.update(cx, |v, cx| v.revert_hunks(std::slice::from_ref(&hunk), cx))
            }),
        ]
    }

    /// Stage `hunks` (in line order) from the contents of editor `view`; the rest of the file in the index stays.
    fn stage_hunks(&mut self, view: &Entity<EditorView>, hunks: Vec<LineChange>, cx: &mut Context<Self>) {
        let v = view.read(cx);
        let Some(path) = v.editor.path() else { return };
        let Some((repo, _)) = self.git.repo_for(&path) else {
            return self.show_message("The active file is not in a git repository".into(), cx);
        };
        let (repo, Some(rel), Some(base)) = (repo.clone(), repo.relative(&path), v.diff_base()) else { return };
        if hunks.is_empty() {
            return self.show_message("There are no changes to stage in the selection".into(), cx);
        }
        let current = v.editor.text();
        let mut index = base.to_string();
        // From the back so line numbers of earlier hunks stay valid.
        for c in hunks.iter().rev() {
            let (range, text) = git::splice_lines(&current, &c.lines, &index, &c.base);
            index.replace_range(range, &text);
        }
        let contents = v.editor.buffer().format_like(&index);
        self.run_git_in(Some(repo), cx, move |repo| repo.stage_text(&rel, &contents)).detach();
    }

    /// `git.stageSelectedRanges`: stage hunks that intersect the active editor's selection.
    pub(super) fn stage_selected_ranges(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let hunks = view.read(cx).selected_hunks();
        self.stage_hunks(&view, hunks, cx);
    }

    /// `git.revertSelectedRanges`: revert hunks that intersect the selection to the index contents.
    pub(super) fn revert_selected_ranges(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        view.update(cx, |v, cx| {
            let hunks = v.selected_hunks();
            v.revert_hunks(&hunks, cx)
        });
    }

    /// Jump to the next/previous git change in the active editor.
    pub(super) fn go_to_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(Item::Diff(diff)) = self.pane(self.active).active_item().cloned() {
            return diff.update(cx, |d, cx| d.go_to_change(forward, cx));
        }
        if let Some(view) = self.active_view() {
            view.update(cx, |v, cx| v.go_to_change(forward, cx));
        }
    }

    /// Stage conflicted files (`paths` relative to the selected repo); those still containing conflict markers
    /// are confirmed first, like VS Code.
    fn stage_resolved(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.git.repo().cloned() else { return };
        let unresolved: Vec<&PathBuf> = paths
            .iter()
            .filter(|p| {
                std::fs::read_to_string(repo.root.join(p))
                    .is_ok_and(|text| !editor::conflict::conflicts(&editor::Buffer::from_text(&text)).is_empty())
            })
            .collect();
        let message = match unresolved.as_slice() {
            [] => return self.stage_paths(paths, true, cx),
            [one] => format!("Are you sure you want to stage {} with merge conflicts?", one.display()),
            many => format!("Are you sure you want to stage {} files with merge conflicts?", many.len()),
        };
        let answer = window.prompt(PromptLevel::Warning, &message, None, &["Stage", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.stage_paths(paths, true, cx)).ok();
            }
        })
        .detach();
    }

    /// `git.stageAllMerge`: stage all conflicted files of the selected repo.
    pub(super) fn stage_all_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.git.stage_all_paths(Group::Merge, &self.settings.git_untracked);
        if paths.is_empty() {
            return self.show_message("There are no merge changes to stage".into(), cx);
        }
        self.stage_resolved(paths, window, cx);
    }

    /// Abort the merge/rebase/cherry-pick/revert in progress in repo `root` (see `git_repo`)
    /// after confirmation.
    pub(super) fn abort_operation(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, status)) = self.git_repo(root.as_deref(), cx) else { return };
        let Some(op) = status.operation else {
            return self.show_message("There is no merge or rebase in progress".into(), cx);
        };
        let message = format!("Abort the {} in progress?", op.label().to_lowercase());
        let detail = "The repository returns to the state before it started; conflict resolutions are lost.";
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), &[&format!("Abort {}", op.label()), "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.run_git_in(Some(repo), cx, move |r| r.abort(op)).detach()).ok();
            }
        })
        .detach();
    }

    /// Continue the stopped operation in the selected repo with the message from the input (pre-filled
    /// with git's prepared message; empty = git's message).
    fn continue_operation(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.git.status().operation else { return };
        let message = self.git.message.read(cx).text();
        let task = self.run_git(cx, move |r| r.continue_operation(op, &message));
        cx.spawn(async move |this, cx| {
            if task.await {
                this.update(cx, |this, cx| this.git.message.update(cx, |m, cx| m.set_text("", cx))).ok();
            }
        })
        .detach();
    }

    /// Row above the commit message while a merge/rebase/... is in progress: description, Continue, Abort.
    fn render_operation_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let op = self.git.status().operation?;
        let conflicts = self.git.group_entries(Group::Merge, "").len();
        let text = match conflicts {
            0 => format!("{}: conflicts resolved", op.label()),
            1 => format!("{}: 1 conflict", op.label()),
            n => format!("{}: {n} conflicts", op.label()),
        };
        let root = self.git.selected.clone();
        Some(
            div()
                .id("scm-operation")
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .pl(px(18.))
                .pr_2()
                .pb_1()
                .text_size(px(12.))
                .child(icon(Icon::Warning, 13., self.color("editorWarning.foreground")))
                .child(div().flex_1().min_w_0().truncate().text_color(self.color("descriptionForeground")).child(text.clone()))
                .tooltip(self.tooltip(format!("{text}. Stage the resolved files, then commit or continue.").into()))
                .child(self.row_button("scm-op-continue", Icon::Check, &format!("Continue {}", op.label()), cx, |this, _, cx| {
                    this.continue_operation(cx)
                }))
                .child(self.row_button("scm-op-abort", Icon::X, &format!("Abort {}", op.label()), cx, move |this, window, cx| {
                    this.abort_operation(root.clone(), window, cx)
                }))
                .into_any_element(),
        )
    }

    /// Stage/unstage the file in the active editor, in the repo that contains it.
    pub(super) fn stage_active(&mut self, stage: bool, cx: &mut Context<Self>) {
        let path = self.active_view().and_then(|v| v.read(cx).editor.path());
        let found = path.and_then(|p| {
            let (repo, status) = self.git.repo_for(&p)?;
            let rel = repo.relative(&p)?;
            let orig = status.entries.iter().find(|e| e.path == rel).and_then(|e| e.orig.clone());
            Some((repo.clone(), rel, orig))
        });
        let Some((repo, rel, orig)) = found else {
            return self.show_message("The active file is not in a git repository".into(), cx);
        };
        let paths: Vec<PathBuf> = std::iter::once(rel).chain(orig.filter(|_| !stage)).collect();
        self.run_git_in(Some(repo), cx, move |repo| if stage { repo.stage(&paths) } else { repo.unstage(&paths) }).detach();
    }

    /// Discard unstaged changes of `entries` (indices) after confirmation.
    fn discard(&mut self, entries: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let entries: Vec<&Entry> = entries
            .iter()
            .filter_map(|&i| self.git.status().entries.get(i))
            .filter(|e| e.unstaged.is_some_and(|c| c != Change::Conflict))
            .collect();
        let (untracked, tracked): (Vec<&Entry>, Vec<&Entry>) =
            entries.iter().partition(|e| e.unstaged == Some(Change::Untracked));
        let untracked: Vec<PathBuf> = untracked.iter().map(|e| e.path.clone()).collect();
        let tracked: Vec<PathBuf> = tracked.iter().map(|e| e.path.clone()).collect();
        let message = match (entries.as_slice(), untracked.is_empty()) {
            ([], _) => return,
            ([e], false) => format!("Delete untracked file {}?", e.path.display()),
            ([e], true) => format!("Discard changes in {}?", e.path.display()),
            (all, _) => format!("Discard changes in {} files?", all.len()),
        };
        let detail = match untracked.is_empty() {
            true => "Unstaged changes will be lost and cannot be recovered.",
            false => "Untracked files are deleted permanently; other changes cannot be recovered.",
        };
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), &["Discard Changes", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.run_git(cx, move |repo| repo.discard(&tracked, &untracked)).detach()).ok();
            }
        })
        .detach();
    }

    // ---------- repo, file history, tags, remotes, worktrees ----------

    /// All changes of commit `hash` in repo `root` (e.g. from blame in the status bar).
    pub(super) fn open_commit_by_hash(&mut self, root: PathBuf, hash: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git.repos.iter().find(|(r, _)| r.root == root).cloned() else { return };
        cx.spawn_in(window, async move |this, cx| {
            let r = repo.clone();
            let commit = cx.background_executor().spawn(async move { r.commit_info(&hash) }).await;
            this.update_in(cx, |this, window, cx| match commit {
                Ok(c) => {
                    let label = format!("{} — {}", &c.hash[..c.hash.len().min(7)], c.subject);
                    this.open_commit_changes(repo, c.hash, c.parents.first().cloned(), label, window, cx)
                }
                Err(e) => this.show_message(git_failure(&e), cx),
            })
            .ok();
        })
        .detach();
    }

    /// `git.viewFileHistory`: commits that changed `path` (the active file if `None`); picking one
    /// opens that file's diff in that commit.
    pub(super) fn file_history(&mut self, path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = path.or_else(|| self.active_view().and_then(|v| v.read(cx).editor.path())) else {
            return self.show_message("Open a file to view its history".into(), cx);
        };
        let Some((repo, rel)) = self.git.repo_for(&path).and_then(|(r, _)| Some((r.clone(), r.relative(&path)?))) else {
            return self.show_message("The file is not in a git repository".into(), cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let r = repo.clone();
            let history = cx.background_executor().spawn(async move { r.file_history(&rel, 500) }).await;
            this.update_in(cx, |this, window, cx| {
                let history = match history {
                    Ok(h) if h.is_empty() => return this.show_message("The file has no commit history yet".into(), cx),
                    Ok(h) => h,
                    Err(e) => return this.show_message(git_failure(&e), cx),
                };
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                let actions = history_changes(history)
                    .into_iter()
                    .map(|(commit, file)| {
                        let parent = commit.parents.first().cloned();
                        let (r, hash) = (repo.clone(), commit.hash.clone());
                        let detail = format!("{} • {} • {}", &commit.hash[..commit.hash.len().min(7)], commit.author, git::relative_time(now - commit.time));
                        let run: MenuRun = Box::new(move |this, window, cx| this.open_commit_file(r.clone(), hash.clone(), parent.clone(), file.clone(), window, cx));
                        (Icon::History, commit.subject.clone(), detail, run)
                    })
                    .collect();
                this.show_action_picker("Select a commit to compare", Icon::History, actions, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `git.init`: new repo in the project folder.
    pub(super) fn git_init(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else {
            return self.show_message("Open a folder to initialize a repository".into(), cx);
        };
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { Repo::init(&root) }).await;
            this.update(cx, |this, cx| {
                this.flush_git_log();
                if let Err(e) = result {
                    this.show_message(git_failure(&e), cx);
                }
                this.refresh_git(Duration::ZERO, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Editor of document `path` already open in any pane.
    fn view_for(&self, path: &Path, cx: &App) -> Option<Entity<EditorView>> {
        self.views().into_iter().find(|v| v.read(cx).editor.path().as_deref() == Some(path))
    }

    /// New editor for the new side of the diff tab for `path`: shares a document that's already open (tab or
    /// another diff), otherwise read from disk. `None` if the file can't be read as UTF-8.
    fn diff_document(&mut self, path: &Path, cx: &mut Context<Self>) -> Option<Entity<crate::editor_view::EditorView>> {
        let is_path = |v: &Entity<crate::editor_view::EditorView>| v.read(cx).editor.path().as_deref() == Some(path);
        let shared = self.views().into_iter().chain(self.diff_editors(cx)).find(is_path);
        let editor = match shared {
            Some(view) => view.read(cx).editor.new_view(),
            None => editor::Editor::new(editor::Buffer::from_text(&std::fs::read_to_string(path).ok()?), Some(path.to_path_buf())),
        };
        Some(self.new_view(editor, cx))
    }

    /// Open the diff's working file (double click / Open File) at line `line`: an editor in another pane
    /// that already holds it is activated, otherwise it opens in a new pane beside it (same document
    /// if already open), so the diff stays visible and follows the file while it's edited
    /// (`sync_diffs`).
    pub(super) fn open_beside_diff(&mut self, path: PathBuf, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let is_path = |i: &super::Item| i.editor().is_some_and(|v| v.read(cx).editor.path().as_deref() == Some(path.as_path()));
        let elsewhere = self.panes.iter().filter(|p| p.id != self.active).find_map(|p| Some((p.id, p.items.iter().position(is_path)?)));
        match elsewhere {
            Some((pane, i)) => self.activate(pane, Some(i), window, cx),
            None => self.open_to_side(path.clone(), window, cx),
        }
        if let Some(view) = self.active_view().filter(|v| v.read(cx).editor.path().as_deref() == Some(path.as_path())) {
            view.update(cx, |v, cx| {
                let offset = v.editor.buffer().line_start(line.min(v.editor.buffer().len_lines().saturating_sub(1)));
                v.select_range(offset..offset, cx);
            });
        }
    }

    /// Revert Block / Stage Block in a working-file diff; a file not open yet is opened beside it
    /// (revert changes go into the editor, unsaved, like VS Code).
    pub(super) fn diff_block(&mut self, diff: &Entity<crate::diff_view::DiffView>, e: &crate::diff_view::BlockAction, window: &mut Window, cx: &mut Context<Self>) {
        let own = diff.read(cx).editor();
        if own.is_none() && self.view_for(&e.path, cx).is_none() {
            self.open_to_side(e.path.clone(), window, cx);
        }
        let Some(view) = own.or_else(|| self.view_for(&e.path, cx)) else { return };
        let hunk = view.update(cx, |v, cx| {
            // A freshly opened editor doesn't have a diff base yet (read in the background).
            if v.diff_base().is_none() {
                v.set_diff_base(Some(e.base.clone()), cx);
            }
            v.refresh_diff();
            v.hunk_at(e.line)
        });
        let Some(hunk) = hunk else { return self.show_message("There is no change at this line".into(), cx) };
        match e.stage {
            true => self.stage_hunks(&view, vec![hunk], cx),
            false => view.update(cx, |v, cx| v.revert_hunks(&[hunk], cx)),
        }
    }

    /// Open working-file diffs follow the contents and diff base of their document's editor (every render).
    pub(super) fn sync_diffs(&mut self, cx: &mut Context<Self>) {
        let diffs: Vec<Entity<crate::diff_view::DiffView>> =
            self.panes.iter().flat_map(|p| &p.items).filter_map(|i| if let super::Item::Diff(d) = i { Some(d.clone()) } else { None }).collect();
        for diff in diffs {
            let Some((path, synced)) = diff.read(cx).following().map(|(p, s)| (p.to_path_buf(), s)) else { continue };
            let Some(view) = diff.read(cx).editor().or_else(|| self.view_for(&path, cx)) else { continue };
            let v = view.read(cx);
            let key = v.diff_key();
            let Some(base) = v.diff_base().filter(|_| synced != Some(key)) else { continue };
            let (base, text) = (base.to_string(), v.editor.text());
            diff.update(cx, |d, cx| d.follow(key, &base, &text, cx));
        }
    }

    /// Askpass prompt from git/ssh (username, password, key passphrase): input in the picker,
    /// masked for secret answers. Escape or another picker replacing it =
    /// cancelled (the answer sender is dropped too).
    fn ask_credential(&mut self, request: git::askpass::Request, window: &mut Window, cx: &mut Context<Self>) {
        // HTTPS username/password for a connected GitHub/GitLab account instance is answered automatically.
        if let Some(answer) = git::hosting::credential_answer(&hosting::accounts(), &request.prompt) {
            request.reply.send(answer).ok();
            return;
        }
        let secret = request.is_secret();
        let reply = std::cell::RefCell::new(Some(request.reply));
        let run: super::picker::InputRun = Box::new(move |_, text, _, _| {
            if let Some(reply) = reply.borrow_mut().take() {
                reply.send(text).ok();
            }
        });
        self.show_text_input("Git Authentication", "", run, window, cx);
        if let Some(p) = &self.picker {
            p.input.update(cx, |input, cx| {
                input.set_masked(secret);
                input.set_placeholder(request.prompt, cx);
            });
        }
    }

    /// `git.openRepository`: add a repo from any folder (also outside the project folder)
    /// to Source Control.
    pub(super) fn git_open_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Some("Open Repository".into());
        let folder = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: false, prompt });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = folder.await else { return };
            let Some(dir) = paths.pop() else { return };
            let repo = cx.background_executor().spawn(async move { Repo::discover(&dir) }).await;
            this.update(cx, |this, cx| {
                let Some(repo) = repo else {
                    return this.show_message("The selected folder is not a git repository".into(), cx);
                };
                this.git.closed.retain(|c| *c != repo.root);
                if !this.git.opened.contains(&repo.root) {
                    this.git.opened.push(repo.root.clone());
                }
                this.git.selected = Some(repo.root);
                this.force_refresh_git(cx);
            })
            .ok();
        })
        .detach();
    }

    /// `git.close`: remove the selected repo from Source Control until it's opened again.
    pub(super) fn git_close_repository(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = root.or_else(|| self.git.selected.clone()) else { return };
        self.git.opened.retain(|o| *o != root);
        self.git.closed.push(root.clone());
        if self.git.selected.as_ref() == Some(&root) {
            self.git.selected = None;
        }
        self.force_refresh_git(cx);
    }

    /// Ask how to open folder `dir` (cloned repo, new worktree).
    fn offer_open(&mut self, dir: PathBuf, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        let detail = dir.display().to_string();
        let answer = window.prompt(PromptLevel::Info, message, Some(&detail), &["Open", "Open in New Window", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(0) => this.open_folder(dir, window, cx),
                Ok(1) => {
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

    /// `git.createTag`: name then message (empty = lightweight tag) at HEAD of repo `root`.
    pub(super) fn create_tag(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        let run: super::picker::InputRun = Box::new(move |this, name, window, cx| {
            let Some(name) = branch_name(&name) else { return this.show_message("Enter a valid tag name".into(), cx) };
            let repo = repo.clone();
            let run: super::picker::InputRun = Box::new(move |this, message, _, cx| {
                let (repo, name) = (repo.clone(), name.clone());
                this.run_git_in(Some(repo), cx, move |r| r.create_tag(&name, "HEAD", &message)).detach();
            });
            this.show_text_input("Tag Message (optional)", "", run, window, cx);
        });
        self.show_text_input("Tag Name", "", run, window, cx);
    }

    /// `git.deleteTag`: pick a tag of repo `root` then delete it.
    pub(super) fn delete_tag(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let r = repo.clone();
            let tags = cx.background_executor().spawn(async move { r.tags() }).await;
            this.update_in(cx, |this, window, cx| match tags {
                Err(e) => this.show_message(git_failure(&e), cx),
                Ok(t) if t.is_empty() => this.show_message("This repository has no tags".into(), cx),
                Ok(t) => {
                    let actions = t
                        .into_iter()
                        .map(|(name, subject)| {
                            let (r, n) = (repo.clone(), name.clone());
                            let run: MenuRun = Box::new(move |this, _, cx| {
                                let n = n.clone();
                                this.run_git_in(Some(r.clone()), cx, move |r| r.delete_tag(&n)).detach()
                            });
                            (Icon::Hash, name, subject, run)
                        })
                        .collect();
                    this.show_action_picker("Select a tag to delete", Icon::Hash, actions, window, cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// `git.pushTags`.
    pub(super) fn push_tags(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        self.run_git_in(Some(repo), cx, |r| r.push_tags()).detach();
    }

    /// `git.addRemote`: URL then remote name.
    pub(super) fn add_remote(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        let run: super::picker::InputRun = Box::new(move |this, url, window, cx| {
            let url = url.trim().to_string();
            if url.is_empty() || url.starts_with('-') {
                return this.show_message("Enter a valid remote URL".into(), cx);
            }
            let repo = repo.clone();
            let run: super::picker::InputRun = Box::new(move |this, name, _, cx| {
                let Some(name) = branch_name(&name) else { return this.show_message("Enter a valid remote name".into(), cx) };
                let url = url.clone();
                this.run_git_in(Some(repo.clone()), cx, move |r| r.add_remote(&name, &url)).detach();
            });
            this.show_text_input("Remote Name", "origin", run, window, cx);
        });
        self.show_text_input("Remote URL", "", run, window, cx);
    }

    /// `git.removeRemote`: pick a remote then remove it.
    pub(super) fn remove_remote(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let r = repo.clone();
            let remotes = cx.background_executor().spawn(async move { r.remotes() }).await;
            this.update_in(cx, |this, window, cx| match remotes {
                Err(e) => this.show_message(git_failure(&e), cx),
                Ok(list) if list.is_empty() => this.show_message("This repository has no remotes".into(), cx),
                Ok(list) => {
                    let actions = list
                        .into_iter()
                        .map(|name| {
                            let (r, n) = (repo.clone(), name.clone());
                            let run: MenuRun = Box::new(move |this, _, cx| {
                                let n = n.clone();
                                this.run_git_in(Some(r.clone()), cx, move |r| r.remove_remote(&n)).detach()
                            });
                            (Icon::Git, name, String::new(), run)
                        })
                        .collect();
                    this.show_action_picker("Select a remote to remove", Icon::Git, actions, window, cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// `git.createWorktree`: branch name (new or existing) → worktree at
    /// `<repo>.worktrees/<branch>` next to the repo, like VS Code; then offer to open it.
    pub(super) fn create_worktree(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        let run: super::picker::InputRun = Box::new(move |this, input, window, cx| {
            let Some(branch) = branch_name(&input) else { return this.show_message("Enter a valid branch name".into(), cx) };
            let name = repo.root.file_name().map_or_else(|| "repo".into(), |n| n.to_string_lossy().into_owned());
            let dir = repo.root.with_file_name(format!("{name}.worktrees")).join(branch.replace('/', "-"));
            let (r, d) = (repo.clone(), dir.clone());
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let exists = r.branches()?.iter().any(|b| !b.remote && b.name == branch);
                        r.add_worktree(&d, &branch, !exists)
                    })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.flush_git_log();
                    match result {
                        Ok(()) => this.offer_open(dir, "Would you like to open the created worktree?", window, cx),
                        Err(e) => this.show_message(git_failure(&e), cx),
                    }
                })
                .ok();
            })
            .detach();
        });
        self.show_text_input("Worktree Branch Name", "", run, window, cx);
    }

    /// `git.openWorktree` / `git.deleteWorktree`: pick another worktree of repo `root`.
    pub(super) fn pick_worktree(&mut self, delete: bool, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let r = repo.clone();
            let list = cx.background_executor().spawn(async move { r.worktrees() }).await;
            this.update_in(cx, |this, window, cx| {
                let list: Vec<git::Worktree> = match list {
                    Ok(l) => l.into_iter().filter(|w| !w.main).collect(),
                    Err(e) => return this.show_message(git_failure(&e), cx),
                };
                if list.is_empty() {
                    return this.show_message("This repository has no other worktrees".into(), cx);
                }
                let actions = list
                    .into_iter()
                    .map(|w| {
                        let (r, path) = (repo.clone(), w.path.clone());
                        let run: MenuRun = Box::new(move |this, window, cx| match delete {
                            true => this.delete_worktree(r.clone(), path.clone(), window, cx),
                            false => this.offer_open(path.clone(), "Open the worktree?", window, cx),
                        });
                        (Icon::Folder, w.branch.unwrap_or_else(|| "(detached)".into()), w.path.display().to_string(), run)
                    })
                    .collect();
                let title = if delete { "Select a worktree to delete" } else { "Select a worktree to open" };
                this.show_action_picker(title, Icon::Folder, actions, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Delete worktree `path`; one with changes is force-deleted after confirmation.
    fn delete_worktree(&mut self, repo: Repo, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (r, p) = (repo.clone(), path.clone());
            let result = cx.background_executor().spawn(async move { r.remove_worktree(&p, false) }).await;
            this.update_in(cx, |this, window, cx| {
                this.flush_git_log();
                match result {
                    Ok(()) => this.refresh_git(Duration::ZERO, cx),
                    Err(e) if e.contains("--force") => {
                        let message = format!("The worktree at {} contains modified or untracked files. Delete anyway?", path.display());
                        let answer = window.prompt(PromptLevel::Warning, &message, None, &["Delete Worktree", "Cancel"], cx);
                        cx.spawn(async move |this, cx| {
                            if answer.await == Ok(0) {
                                this.update(cx, |this, cx| this.run_git_in(Some(repo), cx, move |r| r.remove_worktree(&path, true)).detach()).ok();
                            }
                        })
                        .detach();
                    }
                    Err(e) => this.show_message(git_failure(&e), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    // ---------- stash ----------

    /// `git.stash`, `git.stashIncludeUntracked`, `git.stashStaged`: save the changes of repo `root`
    /// (see `git_repo`) to a new stash, with an optional message.
    pub(super) fn stash_save(&mut self, untracked: bool, staged: bool, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, status)) = self.git_repo(root.as_deref(), cx) else { return };
        let has_changes = status.entries.iter().any(|e| match staged {
            true => e.staged.is_some(),
            false => untracked || e.staged.is_some() || e.unstaged.is_some_and(|c| c != Change::Untracked),
        });
        if !has_changes {
            let message = if staged { "There are no staged changes to stash." } else { "There are no changes to stash." };
            return self.show_message(message.into(), cx);
        }
        let run: super::picker::InputRun = Box::new(move |this, message, _, cx| {
            this.run_git_in(Some(repo.clone()), cx, move |r| r.stash(&message, untracked, staged)).detach();
        });
        self.show_text_input("Stash Message (optional)", "", run, window, cx);
    }

    /// Pick a stash of repo `root` then run `action`; `latest` uses the newest stash directly.
    pub(super) fn pick_stash(&mut self, action: StashAction, latest: bool, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repo, _)) = self.git_repo(root.as_deref(), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let list = repo.clone();
            let stashes = cx.background_executor().spawn(async move { list.stashes() }).await;
            this.update_in(cx, |this, window, cx| match stashes {
                Err(e) => this.show_message(git_failure(&e), cx),
                Ok(s) if s.is_empty() => this.show_message("There are no stashes in the repository.".into(), cx),
                Ok(s) if latest => this.stash_action(repo, s[0].clone(), action, window, cx),
                Ok(s) => {
                    let actions = s
                        .into_iter()
                        .map(|stash| {
                            let (r, label, detail) = (repo.clone(), stash.message.clone(), stash.rev());
                            let run: MenuRun = Box::new(move |this, window, cx| this.stash_action(r.clone(), stash.clone(), action, window, cx));
                            (Icon::Archive, label, detail, run)
                        })
                        .collect();
                    this.show_action_picker(action.title(), Icon::Archive, actions, window, cx)
                }
            })
            .ok();
        })
        .detach();
    }

    fn stash_action(&mut self, repo: Repo, stash: Stash, action: StashAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            StashAction::Apply | StashAction::Pop => {
                let pop = matches!(action, StashAction::Pop);
                self.run_git_in(Some(repo), cx, move |r| r.stash_apply(&stash, pop)).detach();
            }
            StashAction::View => {
                let rev = stash.rev();
                let label = format!("{rev}: {}", stash.message);
                self.open_commit_changes(repo, rev.clone(), Some(format!("{rev}^1")), label, window, cx);
            }
            StashAction::Drop => {
                let message = format!("Are you sure you want to drop the stash: {}?", stash.message);
                let answer = window.prompt(PromptLevel::Warning, &message, None, &["Drop Stash", "Cancel"], cx);
                cx.spawn_in(window, async move |this, cx| {
                    if answer.await == Ok(0) {
                        this.update(cx, |this, cx| this.run_git_in(Some(repo), cx, move |r| r.stash_drop(&stash)).detach()).ok();
                    }
                })
                .detach();
            }
        }
    }

    // ---------- commit history ----------

    /// Close the diff tab with key `key` if any (replaced by a new version).
    fn close_diff_tab(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.panes.iter().find_map(|p| {
            let item = p.items.iter().find(|i| matches!(i, Item::Diff(d) if d.read(cx).key == key))?;
            Some((p.id, item.clone()))
        });
        if let Some((pane, item)) = open {
            self.remove_item(pane, &item, window, cx);
        }
    }

    /// All changes of `rev` compared with `parent` (`None` = first commit) in one diff tab.
    fn open_commit_changes(&mut self, repo: Repo, rev: String, parent: Option<String>, label: String, window: &mut Window, cx: &mut Context<Self>) {
        let key = format!("git-rev:{}:{rev}", repo.root.display());
        let root = repo.root.clone();
        let task = cx.background_executor().spawn(async move {
            let mut files: Vec<(String, FileChange)> = repo.commit_files(&rev, parent.as_deref())?.into_iter().map(|f| (rev.clone(), f)).collect();
            // A `-u` stash stores untracked files in its third parent.
            let untracked = format!("{rev}^3");
            if rev.starts_with("stash@") && let Ok(extra) = repo.commit_files(&untracked, None) {
                files.extend(extra.into_iter().map(|f| (untracked.clone(), f)));
            }
            Ok::<_, String>(
                files
                    .into_iter()
                    .map(|(rev, f)| {
                        let (before, after) = commit_file_texts(&repo, &rev, parent.as_deref(), &f);
                        let note = match (&f.change, &f.orig) {
                            (Change::Added, _) => Some("new file".to_string()),
                            (Change::Deleted, _) => Some("deleted".into()),
                            (_, Some(orig)) => Some(format!("renamed from {}", orig.display())),
                            _ => None,
                        };
                        crate::diff_view::PreviewFile { path: repo.root.join(&f.path), before, after, note }
                    })
                    .collect::<Vec<_>>(),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let files = task.await;
            this.update_in(cx, |this, window, cx| match files {
                Err(e) => this.show_message(git_failure(&e), cx),
                Ok(files) if files.is_empty() => this.show_message("There are no changes to show.".into(), cx),
                Ok(files) => {
                    this.close_diff_tab(&key, window, cx);
                    let view = cx.new(|cx| crate::diff_view::DiffView::changes(key, &label, files, Some(root), &this.settings, &this.theme, cx));
                    this.add_diff(view, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Diff of one file of commit `rev` (compared with `parent`).
    pub(super) fn open_commit_file(&mut self, repo: Repo, rev: String, parent: Option<String>, file: FileChange, window: &mut Window, cx: &mut Context<Self>) {
        let abs = repo.root.join(&file.path);
        let key = format!("git-rev:{rev}:{}", abs.display());
        let short = |r: &str| r[..r.len().min(7)].to_string();
        let (label, old_label) = (short(&rev), parent.as_deref().map_or_else(|| "empty".into(), short));
        let texts = cx.background_executor().spawn(async move { commit_file_texts(&repo, &rev, parent.as_deref(), &file) });
        cx.spawn_in(window, async move |this, cx| {
            let (before, after) = texts.await;
            this.update_in(cx, |this, window, cx| {
                this.close_diff_tab(&key, window, cx);
                let view = cx.new(|cx| {
                    crate::diff_view::DiffView::new(key, abs, &before, &after, &label, &this.settings, &this.theme, cx).with_old_label(old_label)
                });
                this.add_diff(view, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Click on commit `hash` in the graph: show/hide the files it changed. By hash, not
    /// row number: the history may have been re-read (new commit on top) between render and click.
    fn toggle_commit(&mut self, hash: &str, cx: &mut Context<Self>) {
        let (Some(commit), Some(repo)) = (self.git.commits.iter().find(|c| c.hash == hash), self.git.repo().cloned()) else { return };
        if self.git.expanded.as_ref().is_some_and(|(h, _)| *h == commit.hash) {
            self.git.expanded = None;
            return cx.notify();
        }
        let (hash, parent) = (commit.hash.clone(), commit.parents.first().cloned());
        cx.spawn(async move |this, cx| {
            let h = hash.clone();
            let files = cx.background_executor().spawn(async move { repo.commit_files(&h, parent.as_deref()) }).await;
            this.update(cx, |this, cx| {
                match files {
                    Ok(files) => this.git.expanded = Some((hash, files)),
                    Err(e) => this.show_message(git_failure(&e), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Right-click menu of commit `hash` in the graph (above Copy Commit Hash/Message).
    pub(super) fn commit_menu(&self, hash: &str) -> Vec<MenuEntry> {
        let (Some(commit), Some(repo)) = (self.git.commits.iter().find(|c| c.hash == hash), self.git.repo().cloned()) else {
            return Vec::new();
        };
        let head = commit.refs.iter().any(|r| r.kind == RefKind::Head);
        let (h, parent, subject) = (hash.to_string(), commit.parents.first().cloned(), commit.subject.clone());
        let with = |label: &'static str, run: CommitRun| {
            let (repo, h) = (repo.clone(), h.clone());
            item(label, None, move |this, window, cx| run(this, repo.clone(), h.clone(), window, cx))
        };
        let input = |title: &'static str, tag: bool| -> CommitRun {
            Box::new(move |this, repo, h, window, cx| {
                let run: super::picker::InputRun = Box::new(move |this, input, _, cx| {
                    let Some(name) = branch_name(&input) else { return this.show_message("Enter a valid name".into(), cx) };
                    let h = h.clone();
                    this.run_git_in(Some(repo.clone()), cx, move |r| if tag { r.create_tag(&name, &h, "") } else { r.create_branch(&name, Some(&h)) }).detach();
                });
                this.show_text_input(title, "", run, window, cx);
            })
        };
        let mut entries = vec![
            with("Open Changes", Box::new(move |this, repo, h, window, cx| {
                let label = format!("{} — {subject}", &h[..h.len().min(7)]);
                this.open_commit_changes(repo, h, parent.clone(), label, window, cx)
            })),
            None,
            with("Checkout (Detached)", Box::new(|this, repo, h, _, cx| this.run_git_in(Some(repo), cx, move |r| r.checkout_detached(&h)).detach())),
            with("Create Branch…", input("New Branch Name", false)),
            with("Create Tag…", input("Tag Name", true)),
        ];
        if !head {
            entries.push(with("Cherry Pick", Box::new(|this, repo, h, _, cx| this.run_git_in(Some(repo), cx, move |r| r.cherry_pick(&h)).detach())));
        }
        if head {
            entries.extend([None, with("Undo Last Commit", Box::new(|this, repo, _, _, cx| this.undo_last_commit(Some(repo), cx)))]);
        }
        entries
    }

    /// `git.undoCommit`: undo the last commit; its changes go back to staged and its message
    /// goes into the commit message input.
    pub(super) fn undo_last_commit(&mut self, repo: Option<Repo>, cx: &mut Context<Self>) {
        let Some(repo) = repo.or_else(|| self.git.repo().cloned()) else {
            return self.show_message("This folder is not a git repository".into(), cx);
        };
        if self.git.repos.iter().any(|(r, s)| *r == repo && s.unborn) {
            return self.show_message("There are no commits to undo".into(), cx);
        }
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { repo.undo_last_commit() }).await;
            this.update(cx, |this, cx| {
                this.flush_git_log();
                match result {
                    Ok(message) => this.git.message.update(cx, |m, cx| {
                        m.set_text(&message, cx);
                        m.select_range(0..0, cx);
                    }),
                    Err(e) => this.show_message(git_failure(&e), cx),
                }
                this.refresh_git(Duration::ZERO, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Right-click menu of a change group title.
    pub(super) fn scm_group_menu(&self, group: Group) -> Vec<MenuEntry> {
        match group {
            Group::Merge => vec![item("Stage All Merge Changes", None, |this, window, cx| this.stage_all_merge(window, cx))],
            Group::Staged => vec![item("Unstage All Changes", None, |this, _, cx| this.stage_paths(vec![".".into()], false, cx))],
            Group::Changes | Group::Untracked => vec![
                item("Stage All Changes", None, move |this, _, cx| {
                    let paths = this.git.stage_all_paths(group, &this.settings.git_untracked);
                    this.stage_paths(paths, true, cx)
                }),
                item("Discard All Changes", None, move |this, window, cx| {
                    let all = this.git.group_entries(group, &this.settings.git_untracked);
                    this.discard(all, window, cx)
                }),
            ],
        }
    }

    /// Right-click menu of file `path` (repo-relative) in the staged or unstaged group. Its actions apply
    /// to all selected files if `path` is part of the selection.
    pub(super) fn scm_file_menu(&self, path: &Path, staged: bool) -> Vec<MenuEntry> {
        let (Some(repo), Some(index)) = (self.git.repo(), self.git.status().entries.iter().position(|e| e.path == path)) else {
            return Vec::new();
        };
        let entry = &self.git.status().entries[index];
        let change = side(entry, staged).unwrap_or(Change::Modified);
        let abs = repo.root.join(path);
        let targets = self.git.targets(path, staged);
        let paths = self.git.target_paths(&targets, staged);
        let rel = path.to_path_buf();
        let mut entries = vec![item("Open Changes", None, move |this, window, cx| this.open_changes(rel.clone(), staged, window, cx))];
        if change != Change::Deleted {
            let open = abs.clone();
            entries.push(item("Open File", None, move |this, window, cx| this.open_path(open.clone(), window, cx)));
        }
        if !matches!(change, Change::Untracked | Change::Added) {
            let history = abs.clone();
            entries.push(item("Open File History", None, move |this, window, cx| this.file_history(Some(history.clone()), window, cx)));
        }
        entries.push(None);
        match staged {
            true => entries.push(item("Unstage Changes", None, move |this, _, cx| this.stage_paths(paths.clone(), false, cx))),
            false => {
                let conflict = change == Change::Conflict;
                let stage = paths.clone();
                entries.push(item("Stage Changes", None, move |this, window, cx| match conflict {
                    true => this.stage_resolved(stage.clone(), window, cx),
                    false => this.stage_paths(stage.clone(), true, cx),
                }));
                if !conflict {
                    let discard = targets.clone();
                    entries.push(item("Discard Changes", None, move |this, window, cx| this.discard(discard.clone(), window, cx)));
                    let ignore: Vec<PathBuf> = targets.iter().filter_map(|&i| self.git.status().entries.get(i)).map(|e| e.path.clone()).collect();
                    entries.push(item("Add to .gitignore", None, move |this, _, cx| {
                        let ignore = ignore.clone();
                        this.run_git(cx, move |repo| repo.ignore(&ignore)).detach()
                    }));
                }
            }
        }
        entries.push(None);
        entries.extend(self.path_items(&abs));
        if change != Change::Deleted {
            entries.push(None);
            entries.extend(self.reveal_items(&abs));
        }
        entries
    }

    /// Side-by-side diff of the changes of `path` (repo-relative): HEAD ↔ index for staged,
    /// index ↔ file on disk for unstaged. The old tab for the same file and side is replaced.
    fn open_changes(&mut self, path: PathBuf, staged: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.git.repo().cloned() else { return };
        let abs = repo.root.join(&path);
        let disk = abs.clone();
        // A staged rename: its HEAD version is at the old path.
        let head_path = self.git.status().entries.iter().find(|e| e.path == path && e.staged.is_some()).and_then(|e| e.orig.clone()).unwrap_or_else(|| path.clone());
        let texts = cx.background_executor().spawn(async move {
            match staged {
                true => (repo.head_text(&head_path), repo.index_text(&path)),
                false => {
                    let text = std::fs::read_to_string(&disk).ok().map(|t| t.strip_prefix('\u{feff}').unwrap_or(&t).replace("\r\n", "\n"));
                    (repo.index_text(&path).or_else(|| repo.head_text(&path)), text)
                }
            }
        });
        let (old_label, label) = if staged { ("HEAD", "Index") } else { ("Index", "Working Tree") };
        let key = format!("git:{label}:{}", abs.display());
        cx.spawn_in(window, async move |this, cx| {
            let (before, after) = texts.await;
            this.update_in(cx, |this, window, cx| {
                this.close_diff_tab(&key, window, cx);
                // A working file that still exists: its new side is that document's editor, editable directly.
                let document = after.as_ref().filter(|_| !staged).and_then(|_| this.diff_document(&abs, cx));
                let (before, after) = (before.unwrap_or_default(), after.unwrap_or_default());
                let view = cx.new(|cx| {
                    let view = crate::diff_view::DiffView::new(key, abs.clone(), &before, &after, label, &this.settings, &this.theme, cx)
                        .with_old_label(old_label.into());
                    let mut view = if staged { view } else { view.with_open_path(abs) };
                    if let Some(document) = document {
                        view.attach(document, &this.settings, &this.theme, cx);
                    }
                    view
                });
                this.add_diff(view, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Commit the staged changes with the message from the input. If nothing is staged yet,
    /// offer to stage everything first (like VS Code).
    pub(super) fn git_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_action(false, CommitOptions::default(), window, cx);
    }

    fn commit_action(&mut self, stage_all: bool, opts: CommitOptions, window: &mut Window, cx: &mut Context<Self>) {
        if self.git.repo().is_none() {
            return self.show_message("This folder is not a git repository".into(), cx);
        }
        // During a rebase, the Commit button continues the rebase (like VS Code).
        let operation = self.git.status().operation;
        if operation == Some(Operation::Rebase) && !opts.amend {
            return self.continue_operation(cx);
        }
        // Staging everything (smart commit, Stage All & Commit) would also stage conflict markers.
        if !self.git.group_entries(Group::Merge, "").is_empty() {
            self.show_sidebar(super::SidebarView::Git, cx);
            return self.show_message("Resolve and stage all merge conflicts before committing".into(), cx);
        }
        let message = self.git.message.read(cx).text().trim().to_string();
        // Amend without a message uses the old commit message (like VS Code).
        if message.is_empty() && !opts.amend {
            self.show_sidebar(super::SidebarView::Git, cx);
            window.focus(&self.git.message.focus_handle(cx), cx);
            return self.show_message("Write a commit message first".into(), cx);
        }
        let entries = &self.git.status().entries;
        // A merge whose conflicts were all resolved identical to HEAD still needs to be committed.
        if entries.is_empty() && !opts.amend && !opts.empty && operation.is_none() {
            return self.show_message("No changes to commit".into(), cx);
        }
        let smart = self.settings.git_smart_commit;
        if stage_all || opts.amend || opts.empty || smart || entries.iter().any(|e| e.staged.is_some()) {
            let stage_all = stage_all || (smart && !opts.amend && !entries.iter().any(|e| e.staged.is_some()));
            return self.commit_with(message, stage_all, opts, cx);
        }
        let answer = window.prompt(
            PromptLevel::Info,
            "There are no staged changes to commit.",
            Some("Would you like to stage all your changes and commit them directly?"),
            &["Yes", "Always", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                if answer == Ok(1) {
                    this.update_setting("git.enableSmartCommit", true.into(), cx);
                }
                if matches!(answer, Ok(0 | 1)) {
                    this.commit_with(message, true, opts, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn commit_with(&mut self, message: String, stage_all: bool, opts: CommitOptions, cx: &mut Context<Self>) {
        let committed = message.clone();
        let files = self.committed_rows(stage_all, cx);
        let task = self.run_git(cx, move |repo| {
            if stage_all {
                repo.stage(&[PathBuf::from(".")])?;
            }
            repo.commit(&message, opts)
        });
        cx.spawn(async move |this, cx| {
            if task.await {
                this.update(cx, |this, cx| {
                    this.git.flight = (!files.is_empty()).then_some(Flight { files, landing: None });
                    if !committed.is_empty() {
                        this.git.history.push(committed);
                        this.git.history.save(MessageHistory::file());
                    }
                    this.git.message.update(cx, |m, cx| m.set_text("", cx))
                })
                .ok();
            }
        })
        .detach();
    }

    /// Rows on screen of the files a commit is about to take; empty when there is nothing to animate.
    fn committed_rows(&self, stage_all: bool, cx: &App) -> Vec<(PathBuf, Change, Bounds<Pixels>)> {
        let bounds = self.git.bounds.borrow();
        if cx.reduce_motion() || !self.sidebar_visible || self.sidebar_view != super::SidebarView::Git || bounds.graph.is_none() {
            return Vec::new();
        }
        let entries = &self.git.status().entries;
        let mut files: Vec<_> = bounds
            .files
            .iter()
            .filter(|((_, staged), _)| *staged || stage_all)
            .filter_map(|((path, staged), b)| Some((path.clone(), side(entries.iter().find(|e| e.path == *path)?, *staged)?, *b)))
            .collect();
        // The row closest to the graph leaves first.
        files.sort_by(|a, b| b.2.top().partial_cmp(&a.2.top()).unwrap_or(std::cmp::Ordering::Equal));
        files
    }

    /// The history was re-read: if that was because of a commit, its files take off.
    fn start_flight(&mut self, cx: &mut Context<Self>) {
        let Some(flight) = self.git.flight.as_mut().filter(|f| f.landing.is_none()) else { return };
        self.git.flights += 1;
        let number = self.git.flights;
        flight.landing = Some(number);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LANDING).await;
            // Removed, so it doesn't play again when the view is opened later.
            this.update(cx, |this, cx| {
                if this.git.flights == number {
                    this.git.flight = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The flying file rows, over the whole Source Control view.
    fn render_flight(&self) -> Vec<AnyElement> {
        let Some((flight, number)) = self.git.flight.as_ref().and_then(|f| Some((f, f.landing?))) else { return Vec::new() };
        let bounds = self.git.bounds.borrow();
        let Some(graph) = bounds.graph else { return Vec::new() };
        let (origin, n) = (bounds.view.origin, flight.files.len());
        let target = f32::from(graph.top() - origin.y);
        let files = flight.files.iter().enumerate().map(|(i, (path, change, row))| {
            let (from, height) = (f32::from(row.top() - origin.y), f32::from(row.size.height));
            let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            div()
                .absolute()
                .left_0()
                .right_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(36.))
                .whitespace_nowrap()
                .bg(self.color("list.hoverBackground"))
                .child(file_icon(path).element(self.sidebar_icon()))
                .child(div().text_color(self.change_color(*change)).child(name))
                .with_animation(("scm-flight", number * 1000 + i), Animation::new(FLIGHT), move |d, t| {
                    let p = flight_progress(i, n, t);
                    // Folds flat on the way and dissolves just before arriving.
                    d.top(px(from + (target - from) * p)).h(px(height * (1. - 0.6 * p))).opacity(((1. - p) * 3.).min(1.))
                })
                .into_any_element()
        });
        files.collect()
    }

    /// ↑ at the start / ↓ at the end of the message input (like VS Code's `scmInputIsInFirstPosition`, so
    /// wrapped lines can still be navigated with the cursor): browse the commit message history.
    /// `true` if its contents were replaced.
    fn browse_message_history(&mut self, back: bool, cx: &mut Context<Self>) -> bool {
        let m = self.git.message.read(cx);
        let text = m.text();
        let at_edge = if back { m.cursor() == 0 } else { m.cursor() == text.chars().count() };
        if !at_edge {
            return false;
        }
        let Some(next) = (if back { self.git.history.prev(&text) } else { self.git.history.next() }) else { return false };
        self.git.message.update(cx, |m, cx| {
            m.set_text(&next, cx);
            // Cursor at the edge that makes the next ↑/↓ keep browsing right away.
            let at = if back { 0 } else { next.chars().count() };
            m.select_range(at..at, cx);
        });
        true
    }

    /// Request blame for the active editor's cursor line if the line/its contents changed (called every render).
    pub(super) fn sync_blame(&mut self, cx: &mut Context<Self>) {
        let (decoration, status_bar) = (self.settings.git_blame, self.settings.git_blame_status);
        let target = self.active_view().filter(|_| decoration || status_bar).and_then(|view| {
            let editor = &view.read(cx).editor;
            let path = editor.path()?;
            let (repo, status) = self.git.repo_for(&path)?;
            let rel = repo.relative(&path)?;
            // Untracked files have no history.
            let untracked = status.entries.iter().any(|e| e.path == rel && e.unstaged == Some(Change::Untracked));
            let line = editor.buffer().char_to_line(editor.primary().head);
            (!untracked).then(|| (repo.clone(), view.clone(), rel, line, editor.version()))
        });
        let key = target.as_ref().map(|(_, view, _, line, version)| (view.entity_id(), *line, *version));
        if key == self.git.blame_key {
            return;
        }
        // The old text stays shown while the same line is still being edited, so it doesn't flicker.
        let same_line = matches!((key, self.git.blame_key), (Some(a), Some(b)) if a.0 == b.0 && a.1 == b.1);
        self.git.blame_key = key;
        self.git.blame_task = None;
        if !same_line {
            self.git.blame_status = None;
            if let Some(old) = self.git.blame_view.take().and_then(|v| v.upgrade()) {
                old.update(cx, |v, cx| v.set_blame(None, cx));
            }
        }
        let Some((repo, view, rel, line, _)) = target else { return };
        let (template, status_template) = (self.settings.git_blame_template.clone(), self.settings.git_blame_status_template.clone());
        let root = repo.root.clone();
        let contents = view.read(cx).editor.buffer().to_text();
        let weak = view.downgrade();
        self.git.blame_view = Some(weak.clone());
        self.git.blame_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let blame = cx.background_executor().spawn(async move { repo.blame_line(&rel, line, &contents) }).await.ok();
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            if decoration {
                let text = blame.as_ref().map(|b| (line, b.format(&template, now)));
                weak.update(cx, |v, cx| v.set_blame(text, cx)).ok();
            }
            this.update(cx, |this, cx| {
                this.git.blame_status = blame.filter(|_| status_bar).map(|b| {
                    let tooltip = b.format("${authorName} <${authorEmail}>, ${authorDateAgo} (${authorDate})\n\n${subject}\n\n${hashShort} — click to open the commit", now);
                    let tooltip = if b.committed { tooltip } else { "Not Committed Yet".into() };
                    BlameStatus { text: b.format(&status_template, now), tooltip, hash: b.committed.then_some(b.hash), root }
                });
                cx.notify();
            })
            .ok();
        }));
    }

    // ---------- render ----------

    pub(super) fn change_color(&self, change: Change) -> Rgba {
        self.color(match change {
            Change::Modified => "gitDecoration.modifiedResourceForeground",
            Change::Added => "gitDecoration.addedResourceForeground",
            Change::Untracked => "gitDecoration.untrackedResourceForeground",
            Change::Deleted => "gitDecoration.deletedResourceForeground",
            Change::Renamed => "gitDecoration.renamedResourceForeground",
            Change::Conflict => "gitDecoration.conflictingResourceForeground",
        })
    }

    /// Small icon button in a row; its click doesn't reach the row.
    pub(super) fn row_button(
        &self,
        id: impl Into<gpui::ElementId>,
        glyph: Icon,
        tooltip: &str,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(20.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(icon(glyph, 14., self.color("icon.foreground")))
            .tooltip(self.tooltip(tooltip.to_string().into()))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_click(this, window, cx);
            }))
            .into_any_element()
    }

    /// Collapsible section title, with action buttons on the right.
    fn section_header(&self, section: Section, title: &'static str, actions: Vec<AnyElement>, cx: &Context<Self>) -> impl IntoElement {
        let i = section as usize;
        let open = !self.git.collapsed[i];
        div()
            .id(("scm-section", i))
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(self.sidebar_row()))
            .pl_1()
            .pr_2()
            .cursor_pointer()
            .font_weight(FontWeight::BOLD)
            .child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., self.color("icon.foreground")))
            .child(div().flex_1().child(title))
            .when(open, |d| d.child(div().flex().gap(px(2.)).children(actions)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.git.collapsed[i] = !this.git.collapsed[i];
                cx.notify();
            }))
    }

    /// Section container: open ones share the remaining height, collapsed ones show only the title.
    fn section(&self, section: Section, header: impl IntoElement, body: impl FnOnce() -> AnyElement) -> gpui::Div {
        let open = !self.git.collapsed[section as usize];
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .map(|d| if open { d.flex_1() } else { d.flex_none() })
            .child(header)
            .when(open, |d| d.child(body()))
    }

    pub(super) fn render_scm(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let muted = self.color("descriptionForeground");
        let note = |text: &'static str| div().px_4().pt_2().text_color(muted).child(text).into_any_element();
        if self.project.is_none() {
            return note("Open a folder to use source control.");
        }
        if self.git.repos.is_empty() {
            let button = |id: &'static str, label: &'static str, run: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
                let (bg, hover, fg) = (self.color("button.background"), self.color("button.hoverBackground"), self.color("button.foreground"));
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(28.))
                    .rounded_md()
                    .bg(bg)
                    .text_color(fg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
            };
            let page = div().flex().flex_col().gap_2().px_4().pt_2();
            if !self.trusted {
                return page
                    .child(div().text_color(muted).child("Source control is off in Restricted Mode, because Git can run code from this folder."))
                    .child(button("scm-trust", "Trust Folder…", |this, window, cx| this.ask_trust(window, cx)))
                    .into_any_element();
            }
            return page
                .child(div().text_color(muted).child("The folder currently open doesn't have a git repository. You can initialize a repository which will enable source control features powered by git."))
                .child(button("scm-init", "Initialize Repository", |this, _, cx| this.git_init(cx)))
                .child(div().pt_2().text_color(muted).child("You can directly publish this folder to a new repository on GitHub or GitLab."))
                .child(button("scm-publish-github", "Publish to GitHub", |this, window, cx| this.publish_to_host(git::hosting::Provider::GitHub, window, cx)))
                .child(button("scm-publish-gitlab", "Publish to GitLab", |this, window, cx| this.publish_to_host(git::hosting::Provider::GitLab, window, cx)))
                .child(div().pt_2().text_color(muted).child("You can also clone a repository from GitHub, GitLab, or a URL."))
                .child(button("scm-clone", "Clone Repository", |this, window, cx| this.git_clone(window, cx)))
                .into_any_element();
        }
        // Refilled while this frame is laid out; rows scrolled away or gone must not linger.
        let flying = self.render_flight();
        *self.git.bounds.borrow_mut() = ScmBounds::default();
        let recorder = |record: fn(&mut ScmBounds, Bounds<Pixels>)| {
            let bounds = self.git.bounds.clone();
            canvas(move |b, _, _| record(&mut bounds.borrow_mut(), b), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
        };
        let refresh = |id: &'static str| {
            self.row_button(id, Icon::Refresh, "Refresh", cx, |this, _, cx| this.force_refresh_git(cx))
        };

        // Repositories: one row per repo (folder name, branch, reload button); clicking selects
        // the repo whose changes and graph are shown below.
        let repos = self.section(
            Section::Repos,
            self.section_header(Section::Repos, "Repositories", Vec::new(), cx),
            || {
                div()
                    .id("scm-repos")
                    .flex_none()
                    .max_h(px(self.sidebar_row() * 8.))
                    .overflow_y_scroll()
                    .children(self.git.repos.iter().enumerate().map(|(i, (repo, status))| self.render_repo_row(i, repo, status, cx)))
                    .into_any_element()
            },
        )
        .flex_none();

        let tree = self.scm_tree();
        let changes_actions = vec![
            self.row_button("scm-view-mode", if tree { Icon::ListFlat } else { Icon::ListTree }, if tree { "View as List" } else { "View as Tree" }, cx, move |this, _, cx| {
                this.git.tree = Some(!tree);
                cx.notify();
            }),
            self.row_button("scm-commit-action", Icon::Check, "Commit", cx, |this, window, cx| this.git_commit(window, cx)),
            refresh("scm-changes-refresh"),
        ];
        let changes = self.section(
            Section::Changes,
            self.section_header(Section::Changes, "Changes", changes_actions, cx),
            || {
                let (rows, order) = self.git.rows(&self.settings.git_untracked, tree);
                let list = uniform_list(
                    "scm-changes",
                    rows.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range.map(|i| this.render_scm_row(rows[i].clone(), i, &order, cx)).collect()
                    }),
                )
                .flex_1();
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_commit_bar(window, cx))
                    .child(list)
                    .into_any_element()
            },
        );

        let graph = self.section(
            Section::Graph,
            self.section_header(
                Section::Graph,
                "Graph",
                vec![
                    self.row_button(
                        "scm-graph-branches",
                        Icon::Git,
                        if self.git.all_branches { "Show Current Branch Only" } else { "Show All Branches" },
                        cx,
                        |this, _, cx| this.toggle_graph_branches(cx),
                    ),
                    refresh("scm-graph-refresh"),
                ],
                cx,
            ),
            || {
                if self.git.commits.is_empty() {
                    return div().px_4().pt_1().text_color(muted).child("No commit history yet.").into_any_element();
                }
                // Files of the opened commit are inserted below its commit row.
                let open = self.git.expanded.as_ref().and_then(|(h, files)| Some((self.git.commits.iter().position(|c| c.hash == *h)?, files.len())));
                let count = self.git.commits.len() + open.map_or(0, |(_, n)| n);
                let list = uniform_list(
                    "scm-graph",
                    count,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range
                            .map(|i| match open {
                                Some((c, n)) if i > c && i <= c + n => this.render_commit_file_row(c, i - c - 1, i, cx),
                                Some((c, n)) if i > c + n => this.render_graph_row(i - n, cx),
                                _ => this.render_graph_row(i, cx),
                            })
                            .collect()
                    }),
                )
                .flex_1();
                div().relative().flex_1().min_h_0().flex().flex_col().child(recorder(|b, graph| b.graph = Some(graph))).child(list).into_any_element()
            },
        )
        .border_t_1()
        .border_color(self.hairline());

        div().relative().size_full().flex().flex_col().child(recorder(|b, view| b.view = view)).child(repos).child(changes).child(graph).children(flying).into_any_element()
    }

    /// One row of the Repositories section. Repos in subfolders are given their parent path (project-relative).
    fn render_repo_row(&self, i: usize, repo: &Repo, status: &Status, cx: &Context<Self>) -> AnyElement {
        let name = repo.root.file_name().map_or_else(|| repo.root.display().to_string(), |n| n.to_string_lossy().into_owned());
        let parent = self
            .project
            .as_ref()
            .and_then(|p| repo.root.parent()?.strip_prefix(&p.root).ok())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let branch = status.branch.clone().unwrap_or_default();
        let dirty = if status.entries.is_empty() { "" } else { "*" };
        let selected = self.git.selected.as_ref() == Some(&repo.root);
        let root = repo.root.clone();
        div()
            .id(("scm-repo", i))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(self.sidebar_row()))
            .mx_1()
            .pl(px(18.))
            .pr_1()
            .rounded(px(4.))
            .cursor_pointer()
            .map(|d| match selected {
                true => d.bg(self.color("list.inactiveSelectionBackground")),
                false => d.hover(|s| s.bg(self.color("list.hoverBackground"))),
            })
            .child(icon(Icon::Folder, 14., self.color("icon.foreground")))
            .child(div().flex_none().child(name))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(self.color("descriptionForeground")).child(parent))
            .child(
                // Click on the branch: pick a branch to check out (like in the status bar).
                div()
                    .id(("scm-repo-branch", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .rounded(px(3.))
                    .hover(|s| s.bg(self.color("toolbar.hoverBackground")))
                    .text_size(px(12.))
                    .child(icon(Icon::Git, 13., self.color("icon.foreground")))
                    .child(format!("{branch}{dirty}"))
                    .tooltip(self.tooltip(format!("{branch} — Checkout Branch…").into()))
                    .on_click(cx.listener({
                        let root = root.clone();
                        move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.pick_branch(BranchPick::Checkout, Some(root.clone()), window, cx);
                        }
                    })),
            )
            .child(self.row_button(("scm-repo-refresh", i), Icon::Refresh, "Refresh", cx, |this, _, cx| this.force_refresh_git(cx)))
            .child(self.row_button(("scm-repo-more", i), Icon::More, "More Actions…", cx, {
                let root = root.clone();
                move |this, window, cx| this.open_context_menu(Target::ScmRepo(root.clone()), window.mouse_position(), cx)
            }))
            .on_mouse_down(MouseButton::Right, cx.listener({
                let root = root.clone();
                move |this, e: &MouseDownEvent, _, cx| this.open_context_menu(Target::ScmRepo(root.clone()), e.position, cx)
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.select_repo(root.clone(), cx)))
            .into_any_element()
    }

    /// Commit message input and Commit button with a commit options dropdown.
    fn render_commit_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let button_bg = self.color("button.background");
        let button_hover = self.color("button.hoverBackground");
        let button_fg = self.color("button.foreground");
        let status = self.git.status();
        let enabled = !status.entries.is_empty() || status.operation.is_some();
        let commit_label = if status.operation == Some(Operation::Rebase) { "Continue" } else { "Commit" };
        let branch = status.branch.clone().unwrap_or_default();
        // Without changes, the Commit button is replaced by Sync Changes / Publish Branch (like
        // VS Code's `git.showActionButton`).
        let action = match &status.upstream {
            _ if enabled || status.unborn || branch.is_empty() || branch == "HEAD" => None,
            None => Some((Icon::ArrowUp, Remote::Publish)),
            Some(_) if status.ahead + status.behind > 0 => Some((Icon::Refresh, Remote::Sync)),
            Some(_) => None,
        };
        let syncing = action.is_some();
        let message = self.git.message.read(cx);
        // ponytail: `scm.inputMaxLineCount` fixed at 10.
        let message_lines = message.row_count(cx).clamp(1, 10);
        let warning = self.settings.git_input_validation.then(|| {
            let line = message.editor.buffer().char_to_line(message.cursor());
            validate_message(&message.text(), line, self.settings.git_subject_length, self.settings.git_line_length)
        });
        let warning = warning.flatten().filter(|_| self.git.message.focus_handle(cx).is_focused(window));
        let (ahead, behind, busy) = (status.ahead, status.behind, self.git.busy.is_some());
        let sync = action.map(|(glyph, op)| {
            let root = self.git.selected.clone();
            div()
                .id("scm-sync")
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .h(px(28.))
                .rounded_md()
                .bg(button_bg)
                .text_color(button_fg)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |s| s.bg(button_hover))
                .when(busy, |d| d.opacity(0.6))
                .child(icon(glyph, 15., button_fg))
                .map(|d| match op {
                    Remote::Publish => d.child("Publish Branch"),
                    _ => d
                        .child("Sync Changes")
                        .child(format!("{behind}"))
                        .child(icon(Icon::ArrowDown, 13., button_fg))
                        .child(format!("{ahead}"))
                        .child(icon(Icon::ArrowUp, 13., button_fg)),
                })
                .tooltip(self.tooltip(match op {
                    Remote::Publish => format!("Publish {branch} to a remote").into(),
                    _ => format!("Pull {behind} and push {ahead} commits").into(),
                }))
                .on_click(cx.listener(move |this, _, window, cx| this.git_remote(op, root.clone(), window, cx)))
        });
        let menu = self.git.commit_menu.then(|| {
            let entry = |label: &'static str, stage_all: bool, opts: CommitOptions| -> MenuEntry {
                Some((
                    label.into(),
                    None,
                    Box::new(move |this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                        this.git.commit_menu = false;
                        this.commit_action(stage_all, opts, window, cx);
                    }),
                ))
            };
            let plain = CommitOptions::default();
            let amend = CommitOptions { amend: true, ..plain };
            let mut entries = vec![
                entry("Commit", false, plain),
                entry("Stage All & Commit", true, plain),
                None,
                entry("Commit (Amend)", false, amend),
                entry("Commit (Signed Off)", false, CommitOptions { signoff: true, ..plain }),
                entry("Commit Empty", false, CommitOptions { empty: true, ..plain }),
            ];
            if self.settings.git_allow_no_verify {
                entries.extend([
                    None,
                    entry("Commit (No Verify)", false, CommitOptions { no_verify: true, ..plain }),
                    entry("Commit (Amend, No Verify)", false, CommitOptions { no_verify: true, ..amend }),
                ]);
            }
            deferred(
                self.menu_list("scm-commit-menu", entries, cx)
                    .absolute()
                    .top(px(30.))
                    .right_0()
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.git.commit_menu = false;
                        cx.notify();
                    })),
            )
            .with_priority(2)
        });
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .pl(px(18.))
            .pr_2()
            .pb_2()
            // Like VS Code: Enter new line, Ctrl+Enter commit, ↑/↓ at the edges browse message history.
            .on_action(cx.listener(|this, _: &Newline, _, cx| {
                this.git.message.update(cx, |m, cx| {
                    let range = m.editor.primary().range();
                    m.replace_range(range, "\n", cx)
                })
            }))
            .on_action(cx.listener(|this, _: &InsertLineAfter, window, cx| this.git_commit(window, cx)))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.browse_message_history(true, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.browse_message_history(false, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.focus_active(window, cx)))
            .children(self.render_operation_bar(cx))
            .child(self.input_box_lines(&self.git.message, message_lines, window, cx))
            .children(warning.map(|w| {
                div().text_size(px(12.)).text_color(self.color("editorWarning.foreground")).child(w)
            }))
            .children(sync)
            .when(!syncing, |d| {
                d.child(
                    div()
                        .relative()
                        .flex()
                        .h(px(28.))
                        .rounded_md()
                        .bg(button_bg)
                        .text_color(button_fg)
                        .font_weight(FontWeight::MEDIUM)
                        .when(!enabled, |d| d.opacity(0.6))
                        .child(
                            div()
                                .id("scm-commit")
                                .flex_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .rounded_l_md()
                                .cursor_pointer()
                                .hover(move |s| s.bg(button_hover))
                                .child(icon(Icon::Check, 15., button_fg))
                                .child(commit_label)
                                .tooltip(self.tooltip(format!("Commit to {branch}").into()))
                                .on_click(cx.listener(|this, _, window, cx| this.git_commit(window, cx))),
                        )
                        .child(div().w(px(1.)).my(px(5.)).bg(button_fg.opacity(0.35)))
                        .child(
                            div()
                                .id("scm-commit-more")
                                .w(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_r_md()
                                .cursor_pointer()
                                .hover(move |s| s.bg(button_hover))
                                .child(icon(Icon::ChevronDown, 14., button_fg))
                                .tooltip(self.tooltip("More Actions…".into()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.git.commit_menu = true;
                                    cx.notify();
                                })),
                        )
                        .children(menu),
                )
            })
    }

    fn render_scm_row(&self, row: Row, i: usize, order: &Rc<Vec<(PathBuf, bool)>>, cx: &Context<Self>) -> AnyElement {
        let muted = self.color("descriptionForeground");
        let pressed = self.color("list.inactiveSelectionBackground");
        let untracked = self.settings.git_untracked.clone();
        let group: SharedString = format!("scm-row-{i}").into();
        let base = div()
            .id(("scm-row", i))
            .group(group.clone())
            .w_full()
            .h(px(self.sidebar_row()))
            .flex()
            .items_center()
            .gap(px(6.))
            .pr_2()
            .relative()
            .whitespace_nowrap()
            .overflow_hidden()
            .hover(|s| s.bg(self.color("list.hoverBackground")));
        // Row action buttons are only visible while the row is hovered, like VS Code.
        let actions = |buttons: Vec<AnyElement>| {
            div().flex().flex_none().gap(px(1.)).opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)).children(buttons)
        };
        match row {
            Row::Header(group, count) => {
                let entries = self.git.group_entries(group, &untracked);
                let buttons = match group {
                    Group::Merge => vec![self.row_button(("scm-all", i), Icon::Plus, "Stage All Merge Changes", cx, |this, window, cx| {
                        this.stage_all_merge(window, cx)
                    })],
                    Group::Staged => vec![self.row_button(("scm-all", i), Icon::Minus, "Unstage All Changes", cx, |this, _, cx| {
                        this.stage_paths(vec![".".into()], false, cx)
                    })],
                    Group::Changes | Group::Untracked => vec![
                        self.row_button(("scm-discard-all", i), Icon::Discard, "Discard All Changes", cx, move |this, window, cx| {
                            this.discard(entries.clone(), window, cx)
                        }),
                        self.row_button(("scm-all", i), Icon::Plus, "Stage All Changes", cx, move |this, _, cx| {
                            let paths = this.git.stage_all_paths(group, &this.settings.git_untracked);
                            this.stage_paths(paths, true, cx)
                        }),
                    ],
                };
                let title = match group {
                    Group::Merge => "Merge Changes",
                    Group::Staged => "Staged Changes",
                    Group::Changes => "Changes",
                    Group::Untracked => "Untracked Changes",
                };
                base.pl(px(18.))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        this.open_context_menu(Target::ScmGroup(group), e.position, cx)
                    }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(icon(Icon::ChevronDown, 14., self.color("icon.foreground")))
                    .child(div().flex_1().child(title))
                    .child(actions(buttons))
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .rounded_full()
                            .text_size(px(11.))
                            .bg(self.color("badge.background"))
                            .text_color(self.color("badge.foreground"))
                            .child(count.to_string()),
                    )
                    .into_any_element()
            }
            Row::Folder(group, dir, label, depth, open) => {
                let staged = group == Group::Staged;
                let path = dir.clone();
                let (glyph, tooltip) = if staged { (Icon::Minus, "Unstage Changes") } else { (Icon::Plus, "Stage Changes") };
                let button = self.row_button(("scm-stage", i), glyph, tooltip, cx, move |this, _, cx| {
                    let paths = folder_paths(&this.git.status().entries, group, &path, &this.settings.git_untracked);
                    this.stage_paths(paths, !staged, cx)
                });
                base.pl(px(18. + 16. * depth as f32))
                    .cursor_pointer()
                    .child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., self.color("icon.foreground")))
                    .child(icon(if open { Icon::FolderOpen } else { Icon::Folder }, 14., self.color("icon.foreground")))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(group != Group::Merge, |d| d.child(actions(vec![button])))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let key = (group, dir.clone());
                        match this.git.collapsed_dirs.iter().position(|k| *k == key) {
                            Some(p) => drop(this.git.collapsed_dirs.remove(p)),
                            None => this.git.collapsed_dirs.push(key),
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::File(index, staged, depth) => {
                let tree = self.scm_tree();
                let entry = &self.git.status().entries[index];
                let change = side(entry, staged).unwrap_or(Change::Modified);
                let color = self.change_color(change);
                let name = entry.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let dir = entry.path.parent().filter(|_| !tree).map_or_else(String::new, |p| p.display().to_string());
                let glyph = file_icon(&entry.path);
                let open = (change != Change::Deleted).then(|| self.git.repo().map(|r| r.root.join(&entry.path))).flatten();
                let key = (entry.path.clone(), staged);
                let selected = self.git.selection.contains(&key);
                let mut buttons = Vec::new();
                if let Some(path) = open.clone() {
                    buttons.push(self.row_button(("scm-open", i), Icon::File, "Open File", cx, move |this, window, cx| {
                        this.open_path(path.clone(), window, cx)
                    }));
                }
                let rel = entry.path.clone();
                match staged {
                    true => buttons.push(self.row_button(("scm-stage", i), Icon::Minus, "Unstage Changes", cx, move |this, _, cx| {
                        let targets = this.git.targets(&rel, true);
                        let paths = this.git.target_paths(&targets, true);
                        this.stage_paths(paths, false, cx)
                    })),
                    false => {
                        if change != Change::Conflict {
                            let rel = rel.clone();
                            buttons.push(self.row_button(("scm-discard", i), Icon::Discard, "Discard Changes", cx, move |this, window, cx| {
                                let targets = this.git.targets(&rel, false);
                                this.discard(targets, window, cx)
                            }));
                        }
                        let conflict = change == Change::Conflict;
                        buttons.push(self.row_button(("scm-stage", i), Icon::Plus, "Stage Changes", cx, move |this, window, cx| {
                            let targets = this.git.targets(&rel, false);
                            let paths = this.git.target_paths(&targets, false);
                            match conflict {
                                true => this.stage_resolved(paths, window, cx),
                                false => this.stage_paths(paths, true, cx),
                            }
                        }));
                    }
                }
                let order = order.clone();
                let menu_key = key.clone();
                let recorder = {
                    let (bounds, key) = (self.git.bounds.clone(), key.clone());
                    canvas(move |b, _, _| _ = bounds.borrow_mut().files.insert(key, b), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
                };
                base.child(recorder)
                    .pl(px(if tree { 36. + 16. * depth as f32 } else { 36. }))
                    .when(selected, |d| d.bg(self.color("list.inactiveSelectionBackground")))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        this.open_context_menu(Target::ScmFile(menu_key.0.clone(), menu_key.1), e.position, cx)
                    }))
                    .cursor_pointer()
                    .active(move |s| s.bg(pressed))
                    .child(glyph.element(self.sidebar_icon()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(color)
                            .when(change == Change::Deleted, |d| d.line_through())
                            .child(name),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_size(px(self.settings.sidebar_metrics().0 - 1.)).text_color(muted).child(dir))
                    // Buttons float above the path (take no space while hidden), like VS Code.
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(26.))
                            .bg(self.color("sideBar.background"))
                            .opacity(0.)
                            .group_hover(group.clone(), |s| s.opacity(1.))
                            .child(div().h_full().flex().items_center().gap(px(1.)).pl_1().bg(self.color("list.hoverBackground")).children(buttons)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(12.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(change.letter()),
                    )
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        let m = e.modifiers();
                        let git = &mut this.git;
                        if m.secondary(cx) {
                            match git.selection.iter().position(|k| *k == key) {
                                Some(p) => drop(git.selection.remove(p)),
                                None => git.selection.push(key.clone()),
                            }
                            git.anchor = Some(key.clone());
                        } else if m.shift {
                            let anchor = git.anchor.clone().unwrap_or_else(|| key.clone());
                            let (a, b) = (order.iter().position(|k| *k == anchor), order.iter().position(|k| *k == key));
                            if let (Some(a), Some(b)) = (a, b) {
                                git.selection = order[a.min(b)..=a.max(b)].to_vec();
                            }
                        } else {
                            git.selection = vec![key.clone()];
                            git.anchor = Some(key.clone());
                            // Like VS Code (`git.openDiffOnClick`): click opens the diff; new and conflicted files are opened as files.
                            match (change, &open) {
                                (Change::Untracked | Change::Conflict, Some(path)) => this.open_path(path.clone(), window, cx),
                                (Change::Untracked | Change::Conflict, None) => {}
                                _ => this.open_changes(key.0.clone(), staged, window, cx),
                            }
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    /// The change list is shown as a tree.
    fn scm_tree(&self) -> bool {
        self.git.tree.unwrap_or(self.settings.scm_view_mode == "tree")
    }

    fn render_graph_row(&self, i: usize, cx: &Context<Self>) -> AnyElement {
        let commit = &self.git.commits[i];
        let row = self.git.graph[i].clone();
        let colors: Vec<Hsla> = (1..=5).map(|n| self.color(&format!("scmGraph.foreground{n}")).into()).collect();
        let background: Hsla = self.color("sideBar.background").into();
        let merge = commit.parents.len() > 1;
        let (hash, message) = (commit.hash.clone(), commit.subject.clone());
        let width = 8. + LANE * row.width() as f32;
        let is_head = commit.refs.iter().any(|r| r.kind == RefKind::Head);
        let expanded = self.git.expanded.as_ref().is_some_and(|(h, _)| *h == commit.hash);
        let badges = commit.refs.iter().map(|r| {
            let key = match r.kind {
                RefKind::Head => "scmGraph.historyItemRefColor",
                RefKind::Remote => "scmGraph.historyItemRemoteRefColor",
                RefKind::Branch | RefKind::Tag => "scmGraph.historyItemBaseRefColor",
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(3.))
                .h(px(16.))
                .px(px(6.))
                .rounded_full()
                .text_size(px(11.))
                .bg(self.color(key))
                .text_color(self.color("activityBarBadge.foreground"))
                .when(r.kind != RefKind::Tag, |d| d.child(icon(Icon::Git, 10., self.color("activityBarBadge.foreground"))))
                .child(r.name.clone())
        });
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let tip = format!(
            "{} • {} • {}\n{}",
            &commit.hash[..commit.hash.len().min(7)],
            commit.author,
            git::relative_time(now - commit.time),
            commit.subject
        );
        let landing = self.git.flight.as_ref().and_then(|f| f.landing).filter(|_| is_head);
        let glow = self.color("focusBorder");
        div()
            .id(("scm-commit-row", i))
            .relative()
            .w_full()
            .h(px(22.))
            .flex()
            .items_center()
            .gap(px(6.))
            .pr_2()
            .whitespace_nowrap()
            .overflow_hidden()
            .hover(|s| s.bg(self.color("list.hoverBackground")))
            .child(
                canvas(|_, _, _| {}, move |bounds, _, window, _| paint_graph(bounds, &row, &colors, Some(merge), background, window))
                    .flex_none()
                    .w(px(width + 4.))
                    .h_full(),
            )
            .child(div().flex_none().max_w(px(260.)).truncate().when(is_head, |d| d.font_weight(FontWeight::BOLD)).child(commit.subject.clone()))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(self.color("descriptionForeground")).child(commit.author.clone()))
            .children(badges)
            .tooltip(self.tooltip(tip.into()))
            .cursor_pointer()
            .when(expanded, |d| d.bg(self.color("list.inactiveSelectionBackground")))
            .children(landing.map(|n| {
                div().absolute().top_0().left_0().size_full().bg(glow).with_animation(("scm-landing", n), Animation::new(LANDING), |d, t| {
                    // Lights up while the files arrive (the flight is the first half), then fades.
                    d.opacity(0.35 * if t < 0.45 { (t - 0.15).max(0.) / 0.3 } else { 1. - (t - 0.45) / 0.55 })
                })
            }))
            .on_click(cx.listener({
                let hash = hash.clone();
                move |this, _, _, cx| this.toggle_commit(&hash, cx)
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.open_context_menu(Target::Commit(hash.clone(), message.clone()), e.position, cx)
            }))
            .into_any_element()
    }

    /// File `j` of commit `c` opened in the graph (list row `i`); click opens its diff.
    fn render_commit_file_row(&self, c: usize, j: usize, i: usize, cx: &Context<Self>) -> AnyElement {
        let (Some(commit), Some((_, files))) = (self.git.commits.get(c), self.git.expanded.as_ref()) else {
            return div().into_any_element();
        };
        let file = files[j].clone();
        let graph = &self.git.graph[c];
        // Lanes continuing below this commit are drawn straight through the file rows.
        let mut lanes: Vec<usize> = graph.bottom.iter().map(|&(_, b)| b).collect();
        lanes.sort_unstable();
        lanes.dedup();
        let row = GraphRow { lane: graph.lane, top: lanes.iter().map(|&l| (l, l)).collect(), bottom: lanes.iter().map(|&l| (l, l)).collect() };
        let width = 8. + LANE * graph.width() as f32;
        let colors: Vec<Hsla> = (1..=5).map(|n| self.color(&format!("scmGraph.foreground{n}")).into()).collect();
        let background: Hsla = self.color("sideBar.background").into();
        let color = self.change_color(file.change);
        let name = file.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let dir = file.path.parent().map_or_else(String::new, |p| p.display().to_string());
        let (rev, parent) = (commit.hash.clone(), commit.parents.first().cloned());
        div()
            .id(("scm-commit-file", i))
            .w_full()
            .h(px(22.))
            .flex()
            .items_center()
            .gap(px(6.))
            .pr_2()
            .whitespace_nowrap()
            .overflow_hidden()
            .cursor_pointer()
            .hover(|s| s.bg(self.color("list.hoverBackground")))
            .child(
                canvas(|_, _, _| {}, move |bounds, _, window, _| paint_graph(bounds, &row, &colors, None, background, window))
                    .flex_none()
                    .w(px(width + 4.))
                    .h_full(),
            )
            .child(file_icon(&file.path).element(self.sidebar_icon()))
            .child(div().flex_none().text_color(color).when(file.change == Change::Deleted, |d| d.line_through()).child(name))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(self.color("descriptionForeground")).child(dir))
            .child(div().flex_none().w(px(12.)).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(color).child(file.change.letter()))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(repo) = this.git.repo().cloned() {
                    this.open_commit_file(repo, rev.clone(), parent.clone(), file.clone(), window, cx);
                }
            }))
            .into_any_element()
    }
}

/// Run the askpass server (once per process) and forward each prompt to the active window, or
/// any workspace window if the editor isn't active.
pub fn start_askpass(cx: &mut App) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut requests = match git::askpass::serve(exe) {
        Ok(rx) => rx,
        Err(e) => return eprintln!("askpass server not started: {e}"),
    };
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some(request) = requests.next().await {
            cx.update(|cx| {
                let windows = cx.active_window().into_iter().chain(cx.windows());
                // Without a window, `request` is dropped: git receives a cancellation.
                let Some(handle) = windows.filter_map(|w| w.downcast::<Workspace>()).next() else { return };
                handle.update(cx, |this, window, cx| this.ask_credential(request, window, cx)).ok();
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    #[test]
    fn committed_files_all_arrive_in_order() {
        for n in [1, 5, 40] {
            assert!((0..n).all(|i| super::flight_progress(i, n, 0.) == 0. && super::flight_progress(i, n, 1.) == 1.), "{n} files");
        }
        assert!(super::flight_progress(0, 5, 0.3) > super::flight_progress(4, 5, 0.3));
    }

    #[test]
    fn branch_names() {
        assert_eq!(super::branch_name("  fix  login bug "), Some("fix-login-bug".into()));
        assert_eq!(super::branch_name("   "), None);
        assert_eq!(super::branch_name("-D"), None);
        assert_eq!(super::local_name("origin/feat/x"), "feat/x");
    }

    #[test]
    fn deleted_files_do_not_mark_folders() {
        use git::{Change::*, Entry};
        use std::path::{Path, PathBuf};
        let root = Path::new("repo");
        let entry = |p: &str, change| Entry { path: PathBuf::from_iter(p.split('/')), orig: None, staged: None, unstaged: Some(change) };
        let entries = [entry("a/x/gone.rs", Deleted), entry("a/x/new.rs", Untracked), entry("a/edit.rs", Modified), entry("b/gone.rs", Deleted)];
        let mut marks = std::collections::HashMap::new();
        super::decorate(&mut marks, root, &entries);
        let mark = |p: &str| marks.get(&root.join(PathBuf::from_iter(p.split('/')))).copied();
        assert_eq!((mark("a"), mark("a/x"), mark("b")), (Some(Modified), Some(Untracked), None));
        assert_eq!((mark("a/x/gone.rs"), marks.get(root)), (Some(Deleted), None));
    }

    #[test]
    fn optimistic_stage_and_unstage() {
        use git::{Change::*, Entry};
        use std::path::PathBuf;
        let entry = |p: &str, staged, unstaged| Entry { path: PathBuf::from_iter(p.split('/')), orig: None, staged, unstaged };
        let mut e = vec![
            entry("src/a.rs", None, Some(Modified)),
            entry("src/new.rs", None, Some(Untracked)),
            entry("b.rs", Some(Added), Some(Deleted)),
            entry("c.rs", Some(Modified), Some(Modified)),
        ];
        super::optimistic(&mut e, &[PathBuf::from("src"), PathBuf::from("b.rs")], true);
        let sides: Vec<_> = e.iter().map(|e| (e.staged, e.unstaged)).collect();
        assert_eq!(sides, [(Some(Modified), None), (Some(Added), None), (Some(Modified), Some(Modified))], "a new file that was deleted again disappears");
        super::optimistic(&mut e, &[PathBuf::from(".")], false);
        let sides: Vec<_> = e.iter().map(|e| (e.staged, e.unstaged)).collect();
        assert_eq!(sides, [(None, Some(Modified)), (None, Some(Untracked)), (None, Some(Modified))]);
    }

    /// Stage/unstage of a folder in the tree only touches that group's files.
    #[test]
    fn folder_paths_stay_in_group() {
        use super::Group;
        use git::{Change::*, Entry};
        use std::path::{Path, PathBuf};
        let entry = |p: &str, orig: Option<&str>, staged, unstaged| Entry { path: PathBuf::from_iter(p.split('/')), orig: orig.map(PathBuf::from), staged, unstaged };
        let e = vec![
            entry("src/a.rs", None, None, Some(Modified)),
            entry("src/new.rs", None, None, Some(Untracked)),
            entry("src/c.rs", None, None, Some(Conflict)),
            entry("src/r.rs", Some("old.rs"), Some(Renamed), None),
            entry("other/b.rs", None, None, Some(Modified)),
        ];
        let paths = |group, untracked| super::folder_paths(&e, group, Path::new("src"), untracked);
        assert_eq!(paths(Group::Changes, "separate"), [PathBuf::from_iter(["src", "a.rs"])], "without untracked and conflicted");
        assert_eq!(paths(Group::Changes, "mixed").len(), 2);
        assert_eq!(paths(Group::Untracked, "separate"), [PathBuf::from_iter(["src", "new.rs"])]);
        assert_eq!(paths(Group::Staged, "mixed"), [PathBuf::from_iter(["src", "r.rs"]), PathBuf::from("old.rs")], "unstaging a rename includes the old path");
    }

    #[test]
    fn git_failures_and_message_validation() {
        assert_eq!(super::git_failure("fatal: nope"), "Git: fatal: nope");
        assert_eq!(
            super::git_failure("error: unable to read askpass response from 'tubruk.exe'\nfatal: could not read Username"),
            "Git: authentication was cancelled"
        );
        assert_eq!(super::git_failure("\nlint failed\n  a.rs:1 error\n"), "Git: lint failed (see Git: Show Output for details)");
        let text = format!("{}\n\n{}", "s".repeat(53), "b".repeat(72));
        assert_eq!(super::validate_message(&text, 0, 50, 72).as_deref(), Some("3 characters over 50 in current line"));
        assert_eq!(super::validate_message(&text, 2, 50, 72), None);
        assert_eq!(super::validate_message(&text, 2, 50, 70).as_deref(), Some("2 characters over 70 in current line"));
        assert_eq!(super::validate_message("ééé", 0, 3, 72), None, "counted per character");
        assert_eq!(super::validate_message("x", 5, 1, 1), None);
    }

    #[test]
    fn message_history_walks_and_restores_draft() {
        let mut h = super::MessageHistory::default();
        assert_eq!(h.prev("draft"), None);
        h.push("one".into());
        h.push("two".into());
        h.push("one".into());
        assert_eq!(h.prev("draft").as_deref(), Some("one"), "newest first, no duplicates");
        assert_eq!(h.prev("one").as_deref(), Some("two"));
        assert_eq!(h.prev("two"), None, "already the oldest");
        assert_eq!(h.next().as_deref(), Some("one"));
        assert_eq!(h.next().as_deref(), Some("draft"));
        assert_eq!(h.next(), None);

        // Saved to disk and capped at `HISTORY_MAX`.
        let file = std::env::temp_dir().join(format!("tubruk-commit-history-{}.json", std::process::id()));
        for i in 0..super::HISTORY_MAX + 5 {
            h.push(format!("message {i}"));
        }
        h.save(Some(file.clone()));
        let mut loaded = super::MessageHistory::load(Some(file.clone()));
        std::fs::remove_file(&file).ok();
        assert_eq!(loaded.entries.len(), super::HISTORY_MAX);
        assert_eq!(loaded.prev("").as_deref(), Some(format!("message {}", super::HISTORY_MAX + 4).as_str()));
    }

    #[test]
    fn history_changes_follow_renames() {
        use git::{Change, Commit};
        use std::path::PathBuf;
        let commit = |hash: &str, parents: &[&str]| Commit {
            hash: hash.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            author: "A".into(),
            time: 0,
            subject: hash.into(),
            refs: Vec::new(),
        };
        let history = vec![
            (commit("c3", &["c2"]), PathBuf::from("new.rs")),
            (commit("c2", &["c1"]), PathBuf::from("old.rs")),
            (commit("c1", &[]), PathBuf::from("old.rs")),
        ];
        let changes: Vec<(Change, Option<PathBuf>)> = super::history_changes(history).into_iter().map(|(_, f)| (f.change, f.orig)).collect();
        assert_eq!(
            changes,
            [(Change::Renamed, Some(PathBuf::from("old.rs"))), (Change::Modified, None), (Change::Added, None)]
        );
    }

    #[test]
    fn change_rows_are_rebuilt_only_when_their_inputs_differ() {
        use super::{Change, Entry, Group, Path, PathBuf, Rc, RowsMemo, change_rows};
        let entry = |path: &str, staged: bool| Entry {
            path: path.into(),
            orig: None,
            staged: staged.then_some(Change::Modified),
            unstaged: (!staged).then_some(Change::Modified),
        };
        let mut entries = vec![entry("src/a.rs", true), entry("src/b.rs", false), entry("c.rs", false)];
        let mut memo = RowsMemo::default();
        let root = Path::new("/repo");
        let (rows, order) = memo.get(Some(root), &entries, "mixed", true, &[]);
        assert_eq!(*rows, change_rows(&entries, "mixed", true, &[]));
        assert_eq!(*order, [("src/a.rs".into(), true), ("src/b.rs".into(), false), ("c.rs".into(), false)]);
        // Same inputs: the same list, not a new one.
        assert!(Rc::ptr_eq(&rows, &memo.get(Some(root), &entries, "mixed", true, &[]).0));
        // Each input on its own gives a new list.
        let collapsed = [(Group::Changes, PathBuf::from("src"))];
        let (folded, order) = memo.get(Some(root), &entries, "mixed", true, &collapsed);
        assert_eq!(*folded, change_rows(&entries, "mixed", true, &collapsed));
        assert_eq!(*order, [("src/a.rs".into(), true), ("c.rs".into(), false)]);
        let flat = memo.get(Some(root), &entries, "mixed", false, &collapsed).0;
        assert_eq!(*flat, change_rows(&entries, "mixed", false, &collapsed));
        entries[2].staged = Some(Change::Modified);
        let staged = memo.get(Some(root), &entries, "mixed", false, &collapsed).0;
        assert_eq!(*staged, change_rows(&entries, "mixed", false, &collapsed));
        assert_ne!(staged, flat);
        assert!(!Rc::ptr_eq(&staged, &memo.get(Some(Path::new("/other")), &entries, "mixed", false, &collapsed).0));
    }

    #[test]
    fn tree_rows_group_and_compact_folders() {
        use super::TreeItem::*;
        use std::path::{Path, PathBuf};
        let paths: Vec<PathBuf> = ["src/ui/a.rs", "src/ui/b.rs", "README.md", "docs/x/y/z.md", "src/lib.rs"]
            .iter()
            .map(|p| p.split('/').collect())
            .collect();
        let files: Vec<(usize, &Path)> = paths.iter().enumerate().map(|(i, p)| (i, p.as_path())).collect();
        let rows = super::tree_rows(&files);
        let dir = |p: &str| PathBuf::from_iter(p.split('/'));
        assert_eq!(
            rows,
            vec![
                (0, Dir(dir("docs/x/y"), "docs/x/y".into())),
                (1, File(3)),
                (0, Dir(dir("src"), "src".into())),
                (1, Dir(dir("src/ui"), "ui".into())),
                (2, File(0)),
                (2, File(1)),
                (1, File(4)),
                (0, File(2)),
            ]
        );
    }
}
