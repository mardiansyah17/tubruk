//! Recently opened folders, newest first (`<config>/recent.json`): the top folder is
//! restored when the editor starts without arguments, and all of them can be picked through
//! File > Open Recent (Ctrl+R). Each folder's editor tabs (with their cursor and scroll)
//! are stored in `<config>/sessions.json` along with the open explorer folders, the Claude Code/Codex
//! tabs and right side bar (their session ids), and the last left side bar view; all are restored
//! when that folder is opened.

use std::path::{Path, PathBuf};

/// Maximum number of remembered folders.
const MAX: usize = 20;

fn file() -> Option<PathBuf> {
    platform::config_dir().map(|d| d.join("recent.json"))
}

/// Marker that the last folder was closed via Close Folder: the next startup without arguments
/// opens an empty window, like VS Code. Removed again as soon as a folder is opened.
// ponytail: one marker for all windows, the last action (open/close folder) wins;
// store per-window state on exit if many windows need to be fully restored.
const CLOSED: &str = "recent-closed";

/// Folders, newest first; ones that no longer exist are skipped.
pub fn recent_folders() -> Vec<PathBuf> {
    platform::config_dir().map(|d| list_in(&d)).unwrap_or_default()
}

pub(super) fn list_in(dir: &Path) -> Vec<PathBuf> {
    let list: Vec<PathBuf> =
        std::fs::read(dir.join("recent.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    list.into_iter().filter(|p| p.is_dir()).collect()
}

/// The folder opened when the editor starts without arguments: the last one opened, unless
/// that folder was closed via Close Folder.
pub fn folder_to_restore() -> Option<PathBuf> {
    restore_in(&platform::config_dir()?)
}

fn restore_in(dir: &Path) -> Option<PathBuf> {
    if dir.join(CLOSED).exists() { None } else { list_in(dir).into_iter().next() }
}

/// Close Folder: the next startup does not restore a folder.
pub(super) fn forget_last() -> std::io::Result<()> {
    let Some(dir) = platform::config_dir() else { return Ok(()) };
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(CLOSED), b"")
}

/// `path` to the top of `list`, without duplicates, at most `MAX`.
fn push(list: Vec<PathBuf>, path: &Path) -> Vec<PathBuf> {
    std::iter::once(path.to_path_buf()).chain(list.into_iter().filter(|p| p != path)).take(MAX).collect()
}

/// Record `folder` as the last opened. Reread from disk every time so another
/// window that also records isn't overwritten.
pub(super) fn remember(folder: &Path) -> std::io::Result<()> {
    let Some(path) = file() else { return Ok(()) };
    let list = push(recent_folders(), folder);
    let json = serde_json::to_vec_pretty(&list).map_err(std::io::Error::other)?;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    platform::write_atomic(&path, &json)?;
    match std::fs::remove_file(dir.join(CLOSED)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Saved editor tab: path, cursor offset (char), and the top visible line.
pub(super) type SavedTab = (PathBuf, usize, f32);
/// Saved agent tab or side bar: agent (`Agent::key`), session id and its title (`None` =
/// a new conversation not yet sent).
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub(super) struct SavedAgent {
    pub agent: String,
    pub id: Option<String>,
    pub title: Option<String>,
    /// The tab is locked (always `false` for the side bar).
    pub locked: bool,
}

/// Layout other than editor tabs. Missing fields (file from an older version) = defaults.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub(super) struct Layout {
    /// Agent tabs, in display order (restored after editor tabs).
    pub agents: Vec<SavedAgent>,
    /// The active tab is `agents[i]`.
    pub active_agent: Option<usize>,
    /// Right side bar per agent, and the agent currently shown there (`None` = closed).
    pub docks: Vec<SavedAgent>,
    pub dock_shown: Option<String>,
    /// Last left side bar view (`SidebarView::key`) and whether it is open.
    pub sidebar: Option<String>,
    pub sidebar_visible: bool,
    /// Files whose editor tab is locked.
    pub locked: Vec<PathBuf>,
}

/// One folder's session: editor tabs (display order), active tab path, open explorer folders
/// (relative to the root), and the rest of the layout.
pub(super) type Session = (Vec<SavedTab>, Option<PathBuf>, Vec<PathBuf>, Layout);

/// Sessions per folder (`<config>/sessions.json`), newest first, at most `MAX` folders.
const SESSIONS: &str = "sessions.json";

fn read_sessions(dir: &Path) -> Vec<(PathBuf, Session)> {
    let list: Vec<(PathBuf, serde_json::Value)> =
        std::fs::read(dir.join(SESSIONS)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    list.into_iter().filter_map(|(p, v)| Some((p, parse_session(v)?))).collect()
}

/// Old sessions: `[tabs, active]` (before explorer folders were remembered) and `[tabs, active, folders]`
/// (before agent tabs and side bars were remembered).
fn parse_session(v: serde_json::Value) -> Option<Session> {
    serde_json::from_value(v.clone())
        .ok()
        .or_else(|| {
            let (tabs, active, folders): (Vec<SavedTab>, Option<PathBuf>, Vec<PathBuf>) = serde_json::from_value(v.clone()).ok()?;
            Some((tabs, active, folders, Layout::default()))
        })
        .or_else(|| {
            let (tabs, active): (Vec<SavedTab>, Option<PathBuf>) = serde_json::from_value(v).ok()?;
            Some((tabs, active, Vec::new(), Layout::default()))
        })
}

/// The tabs last open in `folder`, if ever saved.
pub(super) fn session(folder: &Path) -> Option<Session> {
    session_in(&platform::config_dir()?, folder)
}

fn session_in(dir: &Path, folder: &Path) -> Option<Session> {
    read_sessions(dir).into_iter().find(|(p, _)| p == folder).map(|(_, s)| s)
}

/// Save the session of `folder`; reread from disk so other windows' sessions aren't overwritten.
pub(super) fn save_session(folder: &Path, session: Session) -> std::io::Result<()> {
    let Some(dir) = platform::config_dir() else { return Ok(()) };
    save_session_in(&dir, folder, session)
}

fn save_session_in(dir: &Path, folder: &Path, session: Session) -> std::io::Result<()> {
    let list: Vec<(PathBuf, Session)> = std::iter::once((folder.to_path_buf(), session))
        .chain(read_sessions(dir).into_iter().filter(|(p, _)| p != folder))
        .take(MAX)
        .collect();
    let json = serde_json::to_vec_pretty(&list).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    platform::write_atomic(&dir.join(SESSIONS), &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_roundtrips_per_folder() {
        let dir = std::env::temp_dir().join(format!("ce-session-{}", std::process::id()));
        let (a, b) = (PathBuf::from("a"), PathBuf::from("b"));
        let tab = |p: &str, c, t| (PathBuf::from(p), c, t);
        let layout = Layout {
            agents: vec![SavedAgent { agent: "codex".into(), id: Some("t1".into()), title: Some("Fix".into()), locked: true }, SavedAgent { agent: "claude".into(), ..Default::default() }],
            active_agent: Some(0),
            docks: vec![SavedAgent { agent: "claude".into(), id: Some("s1".into()), ..Default::default() }],
            dock_shown: Some("claude".into()),
            sidebar: Some("sessions:claude".into()),
            sidebar_visible: true,
            locked: vec![PathBuf::from("b/y.rs")],
        };
        save_session_in(&dir, &a, (vec![tab("a/x.rs", 5, 12.5)], Some(PathBuf::from("a/x.rs")), vec![], Layout::default())).unwrap();
        save_session_in(&dir, &b, (vec![tab("b/y.rs", 0, 0.)], None, vec![PathBuf::from("src")], layout.clone())).unwrap();
        save_session_in(&dir, &a, (vec![tab("a/z.rs", 3, 40.)], None, vec![], Layout::default())).unwrap();
        let got = (session_in(&dir, &a), session_in(&dir, &b), session_in(&dir, Path::new("c")), read_sessions(&dir).len());
        let _ = std::fs::remove_dir_all(&dir);
        let b_session = (vec![tab("b/y.rs", 0, 0.)], None, vec![PathBuf::from("src")], layout);
        assert_eq!(got, (Some((vec![tab("a/z.rs", 3, 40.)], None, vec![], Layout::default())), Some(b_session), None, 2));
    }

    #[test]
    fn old_session_without_explorer_folders_still_loads() {
        let v = serde_json::json!([[["a/x.rs", 5, 1.0]], "a/x.rs"]);
        assert_eq!(parse_session(v), Some((vec![(PathBuf::from("a/x.rs"), 5, 1.0)], Some(PathBuf::from("a/x.rs")), vec![], Layout::default())));
        // Before agent tabs were remembered: three elements.
        let v = serde_json::json!([[], null, ["src"]]);
        assert_eq!(parse_session(v), Some((vec![], None, vec![PathBuf::from("src")], Layout::default())));
    }

    #[test]
    fn push_moves_to_front_dedups_and_caps() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(push(vec![p("a"), p("b"), p("c")], &p("b")), vec![p("b"), p("a"), p("c")]);
        assert_eq!(push(vec![p("a")], &p("z")), vec![p("z"), p("a")]);
        let full: Vec<PathBuf> = (0..MAX).map(|i| p(&i.to_string())).collect();
        let out = push(full, &p("new"));
        assert_eq!((out.len(), out[0].clone(), out.last().cloned()), (MAX, p("new"), Some(p(&(MAX - 2).to_string()))));
    }

    #[test]
    fn closed_folder_is_not_restored() {
        let dir = std::env::temp_dir().join(format!("ce-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("recent.json"), serde_json::to_vec(&[&dir]).unwrap()).unwrap();
        let before = restore_in(&dir);
        std::fs::write(dir.join(CLOSED), b"").unwrap();
        let after = restore_in(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((before, after), (Some(dir.clone()), None));
    }
}
