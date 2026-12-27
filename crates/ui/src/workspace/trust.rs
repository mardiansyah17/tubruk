//! Folder trust: a folder opened for the first time is asked about, because agents, language servers, debug adapters,
//! formatters, and Git all run code that the folder itself can bring along (hooks, build scripts, plugins, `.git/config`).
//! Until it is trusted, `Workspace::trusted` is false (Restricted Mode) and none of them is started. Whatever else
//! starts a program in the project folder without the user typing the command must check that field too.
//! Trusted folders are kept in `<config>/trusted.json`.
// ponytail: only opened folders are asked about. A single file opened without a folder still gets a language server
// for the project around it; ask per file (like VS Code's `untrustedFiles`) if that turns out to matter.

use std::path::{Path, PathBuf};

use gpui::{Context, PromptButton, PromptLevel, Window};

use super::sidebar::SidebarView;
use super::{ManageTrust, Workspace, recent};

const FILE: &str = "trusted.json";

/// Whether the user trusts `folder`.
pub(super) fn is_trusted(folder: &Path) -> bool {
    let Some(config) = platform::config_dir() else { return false };
    let trusted = trusted_in(&config);
    folder.canonicalize().is_ok_and(|folder| covers(&trusted, &folder))
}

/// Canonical paths of the trusted folders. The first time, those are the ones already used before there was a
/// question; written down right away, because from now on the recent folders include ones that were not trusted.
fn trusted_in(config: &Path) -> Vec<PathBuf> {
    match std::fs::read(config.join(FILE)) {
        Ok(json) => serde_json::from_slice(&json).unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let known: Vec<PathBuf> = recent::list_in(config).iter().filter_map(|p| p.canonicalize().ok()).collect();
            // Can't be written: the recent folders in the same place can't either.
            let _ = save(config, &known);
            known
        }
        Err(_) => Vec::new(),
    }
}

fn save(config: &Path, trusted: &[PathBuf]) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(trusted).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(config)?;
    platform::write_atomic(&config.join(FILE), &json)
}

fn trust_in(config: &Path, folder: &Path) -> std::io::Result<()> {
    let folder = folder.canonicalize()?;
    let mut trusted = trusted_in(config);
    if !trusted.contains(&folder) {
        trusted.push(folder);
        save(config, &trusted)?;
    }
    Ok(())
}

/// `folder` is in `trusted`, or inside one of them. A repository of its own is asked about anyway: trusting `D:\code`
/// says nothing about what is cloned into it later.
fn covers(trusted: &[PathBuf], folder: &Path) -> bool {
    for dir in folder.ancestors() {
        if trusted.iter().any(|t| t == dir) {
            return true;
        }
        // A file instead of a folder: a worktree or submodule of a repository elsewhere.
        if dir.join(".git").is_dir() {
            return false;
        }
    }
    false
}

impl Workspace {
    /// Ask whether the open folder is trusted. Anything but Trust Folder leaves it in Restricted Mode, and it is asked
    /// again the next time it is opened.
    pub(super) fn ask_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()).filter(|_| !self.trusted) else { return };
        let detail = format!(
            "{}\n\nAgents, language servers, debugging, formatters, and Git can run code from the files in this folder. In Restricted Mode they stay off, and you can still read and edit the files.",
            root.display()
        );
        let buttons = [PromptButton::ok("Trust Folder"), PromptButton::cancel("Restricted Mode")];
        let answer = window.prompt(PromptLevel::Warning, "Do you trust the files in this folder?", Some(&detail), &buttons, cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.trust_folder(&root, cx)).ok();
            }
        })
        .detach();
    }

    /// Remember that folder `root`, the open one, is trusted and start what was held back.
    fn trust_folder(&mut self, root: &Path, cx: &mut Context<Self>) {
        let saved = platform::config_dir().map_or(Ok(()), |config| trust_in(&config, root));
        if let Err(e) = saved {
            self.show_message(format!("Failed to remember that this folder is trusted: {e}"), cx);
        }
        self.trusted = true;
        // Opens all documents again, now with their servers.
        self.restart_language_servers(cx);
        self.force_refresh_git(cx);
        for view in self.claude_views() {
            view.update(cx, |v, cx| v.set_trusted(cx));
        }
        if let SidebarView::Sessions(agent) = self.sidebar_view {
            self.refresh_sessions(agent, true, cx);
        }
        cx.notify();
    }

    pub(super) fn manage_trust(&mut self, _: &ManageTrust, window: &mut Window, cx: &mut Context<Self>) {
        match (&self.project, self.trusted) {
            (None, _) => self.show_message("Open a folder first".into(), cx),
            // ponytail: no way to take trust back in the UI; remove the folder from `trusted.json`.
            (Some(_), true) => self.show_success("This folder is trusted".into(), cx),
            (Some(_), false) => self.ask_trust(window, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder that is removed again, also when the test fails.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tubruk-trust-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn dir(&self, path: &str) -> PathBuf {
            let dir = self.0.join(path);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn trust_covers_subfolders_but_not_clones_inside() {
        let temp = Temp::new("covers");
        let code = temp.dir("code");
        let (sub, clone, deep, other) = (temp.dir("code/app/src"), temp.dir("code/clone"), temp.dir("code/clone/src"), temp.dir("code2"));
        temp.dir("code/clone/.git");
        let worktree = temp.dir("code/worktree");
        std::fs::write(worktree.join(".git"), "gitdir: elsewhere").unwrap();
        let trusted = [code.clone()];
        assert!(covers(&trusted, &code) && covers(&trusted, &sub) && covers(&trusted, &worktree));
        assert!(!covers(&trusted, &clone) && !covers(&trusted, &deep), "cloned later");
        assert!(!covers(&trusted, &other), "only the same start of the name");
        assert!(!covers(&trusted, &temp.0), "not the folder around it");
        assert!(covers(std::slice::from_ref(&clone), &deep), "a trusted repository covers its own folders");
    }

    #[test]
    fn folders_used_before_are_trusted_once() {
        let temp = Temp::new("seed");
        let (config, old, new) = (temp.dir("config"), temp.dir("old"), temp.dir("new"));
        let recent = |list: &[&PathBuf]| std::fs::write(config.join("recent.json"), serde_json::to_vec(list).unwrap()).unwrap();
        recent(&[&old]);
        assert_eq!(trusted_in(&config), std::slice::from_ref(&old));
        // Opened in Restricted Mode: it is a recent folder now, but not a trusted one.
        recent(&[&new, &old]);
        assert_eq!(trusted_in(&config), std::slice::from_ref(&old));
        trust_in(&config, &new).unwrap();
        trust_in(&config, &new).unwrap();
        assert_eq!(trusted_in(&config), [old, new]);
        std::fs::write(config.join(FILE), "broken").unwrap();
        assert!(trusted_in(&config).is_empty(), "unreadable: ask again");
    }
}
