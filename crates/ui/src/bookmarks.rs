//! Agent responses saved by the user (bookmark button under a Claude/Codex answer), reopened
//! from the "Saved" tab in the Sessions view. Stored in `<config>/bookmarks.json`, shared by all
//! Tubruk windows and processes: every change rereads the file first so it doesn't overwrite
//! bookmarks from another process.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{App, Global};

const FILE: &str = "bookmarks.json";

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct Bookmark {
    /// `Agent::key` (`claude`, `codex`).
    pub(crate) agent: String,
    pub(crate) session: String,
    /// Session working folder; the Saved tab only shows bookmarks of the currently open folder.
    pub(crate) cwd: PathBuf,
    /// Response content (markdown) as is; also the key for finding its entry again in the session.
    pub(crate) text: String,
    /// Unix seconds when saved.
    pub(crate) saved: u64,
}

impl Bookmark {
    /// Title: the first non-empty line, without leading markdown markers.
    pub(crate) fn title(&self) -> String {
        let line = self.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
        let line = line.trim_start_matches(['#', '>', '-', '*', ' ']).replace(['*', '`'], "");
        match line.char_indices().nth(90) {
            Some((i, _)) => format!("{}…", &line[..i]),
            None => line,
        }
    }

    pub(crate) fn time(&self) -> SystemTime {
        UNIX_EPOCH + std::time::Duration::from_secs(self.saved)
    }
}

#[derive(Default)]
struct Bookmarks(Vec<Bookmark>);

impl Global for Bookmarks {}

fn read(dir: &Path) -> Vec<Bookmark> {
    std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn list(cx: &mut App) -> &mut Vec<Bookmark> {
    if !cx.has_global::<Bookmarks>() {
        cx.set_global(Bookmarks(platform::config_dir().map(|d| read(&d)).unwrap_or_default()));
    }
    &mut cx.global_mut::<Bookmarks>().0
}

fn same(b: &Bookmark, agent: &str, session: &str, text: &str) -> bool {
    b.agent == agent && b.session == session && b.text == text
}

/// An existing bookmark is removed, a missing one is added at the front. `true` = now saved.
fn toggle_in(list: &mut Vec<Bookmark>, bookmark: Bookmark) -> bool {
    let before = list.len();
    list.retain(|b| !same(b, &bookmark.agent, &bookmark.session, &bookmark.text));
    if list.len() < before {
        return false;
    }
    list.insert(0, bookmark);
    true
}

/// Save/unsave a bookmark, then write to disk. Write errors are returned for display.
pub(crate) fn toggle(agent: &str, session: &str, cwd: &Path, text: &str, cx: &mut App) -> Result<bool, String> {
    let saved = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let bookmark = Bookmark { agent: agent.into(), session: session.into(), cwd: cwd.into(), text: text.into(), saved };
    let dir = platform::config_dir();
    let list = list(cx);
    if let Some(dir) = &dir {
        *list = read(dir);
    }
    let now = toggle_in(list, bookmark);
    if let Some(dir) = dir {
        let json = serde_json::to_vec_pretty(&*list).map_err(|e| e.to_string())?;
        platform::write_atomic(&dir.join(FILE), &json).map_err(|e| format!("Couldn't save bookmarks: {e}"))?;
    }
    // Sessions views in any window show the change too.
    cx.refresh_windows();
    Ok(now)
}

/// Read `bookmarks.json` if not yet read (called when an agent view is created, so render only needs `&App`).
pub(crate) fn ensure(cx: &mut App) {
    list(cx);
}

fn loaded(cx: &App) -> &[Bookmark] {
    cx.try_global::<Bookmarks>().map_or(&[], |b| &b.0)
}

pub(crate) fn is_saved(agent: &str, session: &str, text: &str, cx: &App) -> bool {
    loaded(cx).iter().any(|b| same(b, agent, session, text))
}

/// Bookmarks of `agent` in folder `cwd`, newest first.
pub(crate) fn for_folder(agent: &str, cwd: &Path, cx: &App) -> Vec<Bookmark> {
    loaded(cx).iter().filter(|b| b.agent == agent && b.cwd == cwd).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(session: &str, text: &str) -> Bookmark {
        Bookmark { agent: "claude".into(), session: session.into(), cwd: "/p".into(), text: text.into(), saved: 0 }
    }

    #[test]
    fn toggle_adds_newest_first_and_removes_same_response() {
        let mut list = Vec::new();
        assert!(toggle_in(&mut list, mark("s1", "a")));
        assert!(toggle_in(&mut list, mark("s1", "b")));
        assert!(toggle_in(&mut list, mark("s2", "a")), "same text in another session = another bookmark");
        assert_eq!(list.iter().map(|b| (b.session.as_str(), b.text.as_str())).collect::<Vec<_>>(), [("s2", "a"), ("s1", "b"), ("s1", "a")]);
        assert!(!toggle_in(&mut list, mark("s1", "b")), "second time = removed");
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn title_is_first_text_line_without_markdown() {
        assert_eq!(mark("s", "\n\n## **Summary** `fold.rs`\ncontent").title(), "Summary fold.rs");
        assert_eq!(mark("s", "- item").title(), "item");
        let long = "x".repeat(120);
        assert_eq!(mark("s", &long).title().chars().count(), 91, "truncated + ellipsis");
    }

    #[test]
    fn file_round_trips() {
        let dir = std::env::temp_dir().join(format!("tubruk-bookmarks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let list = vec![mark("s", "jawaban")];
        std::fs::write(dir.join(FILE), serde_json::to_vec(&list).unwrap()).unwrap();
        assert_eq!(read(&dir), list);
        std::fs::write(dir.join(FILE), b"rusak").unwrap();
        assert!(read(&dir).is_empty(), "corrupt file = empty, not a panic");
        std::fs::remove_dir_all(&dir).ok();
    }
}
