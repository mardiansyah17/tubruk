//! Local History in the workspace: record a snapshot when a file is saved (`project::LocalHistory`, in
//! `<config>/History`), then show the snapshot picked in the picker side by side with the current
//! contents, with a Restore button.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{AppContext, Context, Entity, Window};

use super::{Item, Workspace};
use crate::EditorView;
use crate::diff_view::{CloseDiff, DiffDecision, DiffView};

/// Local time `HH:MM:SS` of `time`, with a time zone offset of `offset` seconds.
pub(super) fn time_of_day(time: SystemTime, offset: i64) -> String {
    let secs = (time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) + offset).rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

impl Workspace {
    /// Snapshot count and age limits from settings, or `None` if Local History is off.
    pub(super) fn local_history(&self) -> Option<(&project::LocalHistory, usize, Option<Duration>)> {
        let s = &self.settings;
        let max_age = (s.local_history_max_days > 0).then(|| Duration::from_secs(s.local_history_max_days * 86400));
        self.local_history.as_ref().filter(|_| s.local_history).map(|h| (h, s.local_history_max_entries, max_age))
    }

    /// Before `path` is overwritten: its old contents on disk become the first snapshot if there is none yet.
    pub(super) fn history_before_save(&self, path: &Path) {
        if let Some((h, max, max_age)) = self.local_history() {
            let _ = h.seed(path, max, max_age);
        }
    }

    /// `text` was just saved to `path`; `auto` = from auto save.
    // ponytail: written synchronously on the UI thread (files > 1 MB are skipped); move to the background
    // executor if saving feels slow.
    pub(super) fn history_after_save(&mut self, path: &Path, text: &str, auto: bool) {
        let Some((h, max, max_age)) = self.local_history() else { return };
        if let Err(e) = h.record(path, text, max, max_age, auto) {
            self.panel.log(&format!("Local history for {} not saved: {e}", path.display()));
        }
        self.timeline.generation += 1;
    }

    /// Diff tab snapshot ↔ current contents of `view`; Restore replaces the document contents with the snapshot
    /// (one undo step, not saved yet).
    pub(super) fn open_history_entry(&mut self, view: Entity<EditorView>, entry: project::HistoryEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = view.read(cx).editor.path() else { return };
        let old = match entry.read() {
            Ok(text) => text,
            Err(e) => return self.show_message(format!("Failed to read local history: {e}"), cx),
        };
        let current = view.read(cx).editor.buffer().to_text();
        let when = git::relative_time(SystemTime::now().duration_since(entry.time).map_or(0, |d| d.as_secs() as i64));
        let key = format!("history:{}", entry.file.display());
        let diff = cx.new(|cx| {
            DiffView::new(key, path, &old, &current, "Current", &self.settings, &self.theme, cx).with_old_label(when).with_actions("Close", "Restore")
        });
        let close = |this: &mut Self, diff: &Entity<DiffView>, window: &mut Window, cx: &mut Context<Self>| {
            let item = Item::Diff(diff.clone());
            if let Some(pane) = this.panes.iter().find(|p| p.items.contains(&item)).map(|p| p.id) {
                this.remove_item(pane, &item, window, cx);
            }
        };
        cx.subscribe_in(&diff, window, move |this, diff, decision: &DiffDecision, window, cx| {
            close(this, diff, window, cx);
            if decision.0 {
                // The rope only contains `\n` without BOM; the original line ending is restored on save.
                let text = old.trim_start_matches('\u{feff}').replace("\r\n", "\n");
                view.update(cx, |v, cx| {
                    let len = v.editor.buffer().len_chars();
                    v.apply_lsp_edits(vec![(0..len, text)], cx);
                });
                this.reveal(&view, window, cx);
            }
        })
        .detach();
        cx.subscribe_in(&diff, window, move |this, diff, _: &CloseDiff, window, cx| close(this, diff, window, cx)).detach();
        self.add_item(Item::Diff(diff), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_local_time_of_day() {
        let t = UNIX_EPOCH + std::time::Duration::from_secs(86400 * 3 + 3600 + 62);
        assert_eq!(time_of_day(t, 0), "01:01:02");
        assert_eq!(time_of_day(t, 7 * 3600), "08:01:02");
        assert_eq!(time_of_day(t, -2 * 3600), "23:01:02", "goes back past midnight");
    }
}
