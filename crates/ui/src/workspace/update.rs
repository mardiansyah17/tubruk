//! Updater: checks for the latest release on GitHub Releases, downloads its installer to a temp folder, then
//! "Restart to Update" runs that installer and closes the app (the installer reopens it). On macOS the
//! "installer" is the new app bundle, already copied next to the running one (`platform::update`).
//! Release builds check at startup and every [`CHECK_INTERVAL`]; debug builds only via the command.
//! A downloaded update shows a "Restart to Update" item in the status bar.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use gpui::{ClipboardItem, Context, PromptLevel, Task, Window};

use super::Workspace;

/// GitHub repo where `release.sh` uploads the installer.
const REPO: &str = "mardiansyah17/tubruk";
/// Time between automatic checks in release builds (GitHub allows 60 unauthenticated API requests per hour).
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// `(major, minor, patch)` from a version like `v1.2.3` or `1.2.3`.
pub(crate) fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let mut parts = s.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// Tag from GitHub's `releases/latest` JSON, if its version is newer than `current` and it contains `asset`
/// (each OS's file is uploaded separately, so a release can lack this one, for now or for good).
fn newer_release(json: &str, current: &str, asset: &str) -> Option<String> {
    let release: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = release["tag_name"].as_str()?;
    let uploaded = release["assets"].as_array()?.iter().any(|a| a["name"] == asset && a["state"] == "uploaded");
    (uploaded && parse_version(tag)? > parse_version(current)?).then(|| tag.to_string())
}

/// A newer release (tag + installer ready to run), or `None` if already up to date.
/// The installer is written atomically, so a file present in temp is always complete and is reused.
fn fetch_update(asset: &str) -> Result<Option<(String, PathBuf)>, String> {
    // Every window checks on its own; one at a time, so they don't write the same files.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let json = platform::http_get(&format!("https://api.github.com/repos/{REPO}/releases/latest")).map_err(|e| e.to_string())?;
    let Some(tag) = newer_release(&String::from_utf8_lossy(&json), env!("CARGO_PKG_VERSION"), asset) else { return Ok(None) };
    platform::update::check_installable().map_err(|e| e.to_string())?;
    let dir = std::env::temp_dir().join("tubruk-update");
    let path = dir.join(format!("{tag}-{asset}"));
    if !path.is_file() {
        let bytes = platform::http_get(&format!("https://github.com/{REPO}/releases/download/{tag}/{asset}")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&dir).and_then(|_| platform::write_atomic(&path, &bytes)).map_err(|e| e.to_string())?;
    }
    let installer = platform::update::prepare_installer(&path, tag.trim_start_matches('v')).map_err(|e| {
        // Possibly a damaged file: download it again next time.
        let _ = std::fs::remove_file(&path);
        e.to_string()
    })?;
    Ok(Some((tag, installer)))
}

/// Version and platform for the About dialog, in a form that can be pasted into a bug report.
fn about_details() -> String {
    format!("Version: {}\nOS: {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH)
}

impl Workspace {
    /// Help > About: the running version, with a button to copy it.
    pub(super) fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let details = about_details();
        let answer = window.prompt(PromptLevel::Info, crate::APP_NAME, Some(&details), &["OK", "Copy"], cx);
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(1) {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(format!("{}\n{details}", crate::APP_NAME))));
            }
        })
        .detach();
    }

    /// Check now and then every [`CHECK_INTERVAL`] while the window is open (editors stay open for days).
    pub(super) fn check_updates_periodically(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |this, cx| this.check_for_updates(false, cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(CHECK_INTERVAL).await;
            }
        })
        .detach();
    }

    /// Check for and download an update in the background. `manual` (from the command) also reports "already
    /// up to date" results and errors as toasts; automatic checks only log errors to Output.
    pub(super) fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(asset) = platform::update::installer_asset() else {
            if manual {
                self.show_message("Updates are not available for this build.".into(), cx);
            }
            return;
        };
        if let Some((tag, _)) = &self.update {
            if manual {
                self.show_message(format!("Tubruk {tag} is ready. Click 'Restart to Update' in the status bar to install it."), cx);
            }
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { fetch_update(asset) }).await;
            this.update(cx, |this, cx| match result {
                Ok(Some((tag, path))) => {
                    this.show_success(format!("Tubruk {tag} has been downloaded. Click 'Restart to Update' in the status bar to install it."), cx);
                    this.update = Some((tag, path));
                }
                Ok(None) if manual => this.show_message(format!("Tubruk {} is the latest version.", env!("CARGO_PKG_VERSION")), cx),
                Ok(None) => {}
                Err(e) if manual => this.show_message(format!("Update check failed: {e}"), cx),
                Err(e) => this.panel.log(&format!("Update check failed: {e}")),
            })
            .ok();
        })
        .detach();
    }

    /// Ask to save modified documents (like closing the window), run the installer, then
    /// close the window so the installer can overwrite the exe. On macOS the app outlives its windows, so
    /// there it quits as a whole, after asking in every window.
    pub(super) fn restart_to_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, installer)) = self.update.clone() else {
            return self.show_message("No update has been downloaded. Run 'Update: Check for Updates…' first.".into(), cx);
        };
        if platform::MACOS {
            let this = cx.weak_entity();
            return crate::app_menu::quit_after(
                move |cx| match platform::update::run_installer(&installer) {
                    Ok(()) => true,
                    Err(e) => {
                        this.update(cx, |this, cx| this.show_message(format!("Failed to install the update: {e}"), cx)).ok();
                        false
                    }
                },
                cx,
            );
        }
        let dirty = self.dirty_documents(cx);
        let confirm = if dirty.is_empty() { Task::ready(true) } else { self.confirm_save(dirty, window, cx) };
        cx.spawn_in(window, async move |this, cx| {
            if !confirm.await {
                return;
            }
            this.update_in(cx, |this, window, cx| match platform::update::run_installer(&installer) {
                Ok(()) => window.remove_window(),
                Err(e) => this.show_message(format!("Failed to start the installer: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_shows_the_version() {
        assert!(about_details().starts_with(&format!("Version: {}\n", env!("CARGO_PKG_VERSION"))));
    }

    #[test]
    fn only_newer_tags_are_updates() {
        let release = |tag: &str| {
            format!(r#"{{"tag_name": "{tag}", "assets": [{{"name": "a.exe", "state": "uploaded"}}, {{"name": "b.dmg", "state": "starter"}}]}}"#)
        };
        let newer_release = |json: &str, current: &str| super::newer_release(json, current, "a.exe");
        assert_eq!(newer_release(&release("v0.2.0"), "0.1.9"), Some("v0.2.0".into()));
        assert_eq!(newer_release(&release("v0.10.0"), "0.9.0"), Some("v0.10.0".into()));
        assert_eq!(newer_release(&release("v0.1.0"), "0.1.0"), None);
        assert_eq!(newer_release(&release("v0.1.0"), "0.2.0"), None);
        assert_eq!(newer_release(&release("nightly"), "0.1.0"), None);
        assert_eq!(newer_release(r#"{"message": "Not Found"}"#, "0.1.0"), None);
        assert_eq!(super::newer_release(&release("v0.2.0"), "0.1.0", "b.dmg"), None, "still uploading");
        assert_eq!(super::newer_release(&release("v0.2.0"), "0.1.0", "c.dmg"), None, "no file for this OS");
        assert_eq!(parse_version("1.2.3.4"), None);
    }
}
