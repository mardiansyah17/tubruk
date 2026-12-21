//! Timeline below the Explorer, like VS Code's Timeline view: git commits and Local
//! History snapshots of the active file, newest first. Clicking an item opens its diff.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Task, div, prelude::FluentBuilder, px};

use git::{Commit, FileChange, Repo};

use super::Workspace;
use crate::icons::{Icon, icon};

/// Limit on commits read for one file.
const LIMIT: usize = 200;

enum Source {
    Commit(Repo, Commit, FileChange),
    Local(project::HistoryEntry),
}

struct Entry {
    /// Unix seconds.
    time: i64,
    source: Source,
}

impl Entry {
    fn label(&self) -> &str {
        match &self.source {
            Source::Commit(_, c, _) => &c.subject,
            Source::Local(h) if h.auto => "File Auto Saved",
            Source::Local(_) => "File Saved",
        }
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    pub(super) open: bool,
    /// (file, generation) whose content is shown or being read.
    key: Option<(PathBuf, u64)>,
    /// Incremented whenever the history may have changed (file saved, git refs changed).
    pub(super) generation: u64,
    entries: Vec<Entry>,
    loading: bool,
    task: Option<Task<()>>,
}

fn secs(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Merge commits and snapshots, newest first.
fn merge(repo: Option<Repo>, commits: Vec<(Commit, FileChange)>, local: Vec<project::HistoryEntry>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = local.into_iter().map(|h| Entry { time: secs(h.time), source: Source::Local(h) }).collect();
    if let Some(repo) = repo {
        entries.extend(commits.into_iter().map(|(c, f)| Entry { time: c.time, source: Source::Commit(repo.clone(), c, f) }));
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.time));
    entries
}

impl Workspace {
    /// Reload the timeline if the active file or its history changed (called every render).
    pub(super) fn sync_timeline(&mut self, cx: &mut Context<Self>) {
        if !self.timeline.open {
            return;
        }
        // Active diff tab: the timeline of the file it compares, like VS Code.
        let path = match self.pane(self.active).active_item() {
            Some(super::Item::Diff(d)) => Some(d.read(cx).path().to_path_buf()).filter(|p| p.is_absolute()),
            _ => self.active_view().and_then(|v| v.read(cx).editor.path()),
        };
        let key = path.clone().map(|p| (p, self.timeline.generation));
        if key == self.timeline.key {
            return;
        }
        self.timeline.key = key;
        let Some(path) = path else {
            self.timeline.entries.clear();
            self.timeline.task = None;
            return;
        };
        self.timeline.loading = true;
        let git = self.git.repo_for(&path).and_then(|(r, _)| Some((r.clone(), r.relative(&path)?)));
        let local = self.local_history().map(|(h, ..)| h.clone());
        self.timeline.task = Some(cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move {
                    let local = local.map(|h| h.entries(&path)).unwrap_or_default();
                    let (repo, commits) = match git {
                        Some((repo, rel)) => {
                            let commits = repo.file_history(&rel, LIMIT).map(super::scm::history_changes).unwrap_or_default();
                            (Some(repo), commits)
                        }
                        None => (None, Vec::new()),
                    };
                    merge(repo, commits, local)
                })
                .await;
            this.update(cx, |this, cx| {
                this.timeline.entries = entries;
                this.timeline.loading = false;
                cx.notify();
            })
            .ok();
        }));
    }

    fn open_timeline_entry(&mut self, i: usize, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(entry) = self.timeline.entries.get(i) else { return };
        match &entry.source {
            Source::Commit(repo, commit, file) => {
                let (repo, hash, parent, file) = (repo.clone(), commit.hash.clone(), commit.parents.first().cloned(), file.clone());
                self.open_commit_file(repo, hash, parent, file, window, cx);
            }
            Source::Local(snapshot) => {
                let snapshot = snapshot.clone();
                let path = self.timeline.key.as_ref().map(|(p, _)| p.clone());
                let Some(view) = self.views().into_iter().find(|v| v.read(cx).editor.path() == path) else { return };
                self.open_history_entry(view, snapshot, window, cx);
            }
        }
    }

    /// Timeline section below the file tree: a collapsible title, then the item list.
    pub(super) fn render_timeline(&self, cx: &Context<Self>) -> AnyElement {
        let open = self.timeline.open;
        let muted = self.color("descriptionForeground");
        let header = div()
            .id("timeline-header")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_1()
            .h(px(self.sidebar_row()))
            .cursor_pointer()
            .text_size(px(11.))
            .font_weight(FontWeight::BOLD)
            .text_color(self.color("sideBarSectionHeader.foreground"))
            .child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., self.color("icon.foreground")))
            .child("TIMELINE")
            .on_click(cx.listener(|this, _, _, cx| {
                this.timeline.open = !this.timeline.open;
                cx.notify();
            }));
        let body = || {
            let note = |text: &'static str| div().px_4().pt_1().text_color(muted).child(text).into_any_element();
            if self.timeline.key.is_none() {
                return note("The active editor cannot provide timeline information.");
            }
            if self.timeline.entries.is_empty() {
                return note(if self.timeline.loading { "Loading timeline…" } else { "No timeline information was provided." });
            }
            let now = secs(SystemTime::now());
            let (_, icon_size, row_h) = self.settings.sidebar_metrics();
            let icon_color = self.color("icon.foreground");
            let hover = self.color("list.hoverBackground");
            div()
                .id("timeline-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(self.timeline.entries.iter().enumerate().map(|(i, e)| {
                    let (glyph, detail) = match &e.source {
                        Source::Commit(_, c, _) => (Icon::Git, format!("{} • {}", c.author, git::relative_time(now - e.time))),
                        Source::Local(_) => (Icon::History, git::relative_time(now - e.time)),
                    };
                    div()
                        .id(("timeline-row", i))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(row_h))
                        .pl(px(22.))
                        .pr_2()
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .hover(move |s| s.bg(hover))
                        .child(icon(glyph, icon_size.min(16.), icon_color))
                        .child(div().flex_shrink_0().max_w(gpui::relative(0.7)).truncate().child(e.label().to_string()))
                        .child(div().flex_1().min_w_0().truncate().text_color(muted).child(detail))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_timeline_entry(i, window, cx)))
                }))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .map(|d| if open { d.flex_1() } else { d.flex_none() })
            .child(header)
            .when(open, |d| d.child(body()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn merges_commits_and_snapshots_newest_first() {
        let commit = |hash: &str, time| {
            let c = Commit { hash: hash.into(), parents: Vec::new(), author: "A".into(), time, subject: hash.into(), refs: Vec::new() };
            (c, FileChange { change: git::Change::Added, path: "a.txt".into(), orig: None })
        };
        let snapshot = |time: u64, auto| project::HistoryEntry { time: UNIX_EPOCH + Duration::from_secs(time), file: PathBuf::new(), auto };
        let repo = Repo { root: PathBuf::from("r") };
        let entries = merge(Some(repo), vec![commit("new", 30), commit("old", 10)], vec![snapshot(20, false), snapshot(40, true)]);
        let labels: Vec<&str> = entries.iter().map(Entry::label).collect();
        assert_eq!(labels, ["File Auto Saved", "new", "File Saved", "old"]);
        // Without a repo only snapshots.
        assert_eq!(merge(None, vec![commit("x", 1)], vec![snapshot(5, false)]).len(), 1);
    }
}
