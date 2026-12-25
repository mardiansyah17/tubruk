//! A newer version of the agent's CLI: a bar above the composer that updates it in a terminal, then reconnects the chat.
//!
//! The CLIs only tell about updates in their own terminal UI: `codex app-server` and `agy acp` say nothing, and Claude
//! Code updates itself except when a package manager installed it. So the version is compared here with the one the
//! CLI's own updater would install. Whoever turned update checks off in the CLI is not asked here either.

use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use agent_protocol::SessionInfo;
use futures::channel::oneshot;
use gpui::{Context, Div, FontWeight, div, prelude::*, px};
use serde_json::Value;

use super::{Agent, AgentView, Entry};
use crate::icons::{Icon, icon};
use crate::workspace::parse_version;

/// Starting the agent goes first.
const FIRST_CHECK: Duration = Duration::from_secs(8);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Chats opened within this time share one check.
const FRESH: Duration = Duration::from_secs(60 * 60);
/// Key in [`Agent::choices_file`]: the version the user chose to skip.
const SKIPPED: &str = "skipped_update";

/// To the workspace: the update concerns every chat with this agent, not just the one it was started from.
pub(crate) enum CliUpdateEvent {
    /// Update the CLI, now at this version.
    Start(String),
    Cancel,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CliUpdate {
    installed: String,
    latest: String,
    /// The update was started; whether this chat's process was stopped for it.
    running: Option<bool>,
}

/// Version in the output of `<cli> --version`: `2.1.358 (Claude Code)`, `codex-cli 0.179.0`, `1.6.3`. `None` for
/// pre-releases: whoever runs one doesn't follow the releases.
fn version_in(output: &str) -> Option<String> {
    output.split_whitespace().find(|w| parse_version(w).is_some()).map(str::to_string)
}

/// Version in the answer of [`latest_url`]: JSON with a `version`, or just the version.
fn latest_in(body: &str) -> Option<String> {
    let json = serde_json::from_str::<Value>(body).ok();
    version_in(json.as_ref().and_then(|v| v["version"].as_str()).unwrap_or(body))
}

/// Version of the installed CLI. Runs it: not on the UI thread.
pub(crate) fn installed_version(agent: Agent) -> Option<String> {
    let output = platform::background_command(agent.program()).arg("--version").stdin(Stdio::null()).output().ok()?;
    version_in(&String::from_utf8_lossy(&output.stdout))
}

/// Channel followed by Claude Code's updater according to its settings, `None` = updates are turned off.
fn claude_channel(settings: &Value, env: impl Fn(&str) -> bool) -> Option<&str> {
    let off = |key: &str| env(key) || settings["env"][key].as_str().is_some_and(|v| !matches!(v, "" | "0" | "false"));
    (!off("DISABLE_AUTOUPDATER") && !off("DISABLE_UPDATES")).then(|| settings["autoUpdatesChannel"].as_str().filter(|c| *c == "stable").unwrap_or("latest"))
}

/// `check_for_update_on_startup = false` in Codex's `config.toml`.
fn codex_checks_off(config: &str) -> bool {
    config.lines().any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == "check_for_update_on_startup" && v.trim().starts_with("false")))
}

/// Platform name in the Antigravity CLI's release manifests.
fn agy_platform(os: &str, arch: &str) -> String {
    let os = if os == "macos" { "darwin" } else { os };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}_{arch}")
}

/// Where the CLI's own installer or updater reads the latest version; `None` = the user turned update checks off.
fn latest_url(agent: Agent) -> Option<String> {
    let env = |key: &str| std::env::var(key).is_ok_and(|v| !matches!(v.as_str(), "" | "0" | "false"));
    match agent {
        Agent::Claude => {
            let settings = claude::config_dir().and_then(|d| std::fs::read(d.join("settings.json")).ok());
            let settings: Value = settings.and_then(|s| serde_json::from_slice(&s).ok()).unwrap_or_default();
            claude_channel(&settings, env).map(|channel| format!("https://downloads.claude.ai/claude-code-releases/{channel}"))
        }
        Agent::Codex => {
            let home = std::env::var_os("CODEX_HOME").map(Into::into).or_else(|| std::env::home_dir().map(|h| h.join(".codex")));
            let config = home.and_then(|h| std::fs::read_to_string(h.join("config.toml")).ok()).unwrap_or_default();
            // Published together with the GitHub release, whose API is limited to 60 requests per hour.
            (!codex_checks_off(&config)).then(|| "https://registry.npmjs.org/@openai/codex/latest".into())
        }
        Agent::Gemini => (!env("AGY_CLI_DISABLE_AUTO_UPDATE")).then(|| {
            let platform = agy_platform(std::env::consts::OS, std::env::consts::ARCH);
            format!("https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{platform}.json")
        }),
    }
}

/// The installed and the latest version, if the latest is newer.
fn newer(installed: String, latest: String) -> Option<CliUpdate> {
    (parse_version(&latest)? > parse_version(&installed)?).then_some(CliUpdate { installed, latest, running: None })
}

/// Look for an update. A failed check (offline) is the same as no update.
fn check(agent: Agent) -> Option<CliUpdate> {
    static LAST: Mutex<Vec<(Agent, Instant, String)>> = Mutex::new(Vec::new());
    let known = || {
        let last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        last.iter().find(|(a, at, _)| *a == agent && at.elapsed() < FRESH).map(|(_, _, latest)| latest.clone())
    };
    let url = latest_url(agent)?;
    let latest = known().or_else(|| {
        let (status, body) = platform::http_request("GET", &url, &[], None).ok()?;
        let latest = latest_in(&String::from_utf8_lossy(&body)).filter(|_| status == 200)?;
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        last.retain(|(a, ..)| *a != agent);
        last.push((agent, Instant::now(), latest.clone()));
        Some(latest)
    })?;
    newer(installed_version(agent)?, latest)
}

/// Run `f` on its own thread: it waits for the network and other processes.
pub(crate) fn on_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}

impl AgentView {
    /// Look for a newer CLI now and then while this chat is open.
    pub(super) fn watch_updates(&mut self, cx: &mut Context<Self>) {
        if self._update_watch.is_some() {
            return;
        }
        let agent = self.agent;
        self._update_watch = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_CHECK).await;
            loop {
                let found = on_thread(move || check(agent)).await.ok().flatten();
                let shown = this.update(cx, |this, cx| {
                    if this.cli_update.as_ref().is_some_and(|u| u.running.is_some()) {
                        return;
                    }
                    let skipped = platform::config_dir().and_then(|d| super::load_choices(&d, agent.choices_file())[SKIPPED].as_str().map(str::to_string));
                    let found = found.filter(|u| Some(&u.latest) != skipped.as_ref());
                    if this.cli_update != found {
                        this.cli_update = found;
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    break;
                }
                cx.background_executor().timer(CHECK_EVERY).await;
            }
        }));
    }

    /// The process was stopped for the update: messages wait in the composer.
    pub(super) fn held_by_update(&self) -> bool {
        self.session.is_none() && self.cli_update.as_ref().is_some_and(|u| u.running == Some(true))
    }

    /// The CLI is about to be updated. An idle chat lets go of its process: Windows can't replace a program that runs.
    pub(crate) fn begin_cli_update(&mut self, cx: &mut Context<Self>) {
        let idle = !self.busy && !self.loading && !self.tasks_working() && self.session.is_some();
        if idle {
            // Events of the stopped process are no longer listened to.
            self.generation += 1;
            self.session = None;
        }
        if let Some(update) = &mut self.cli_update {
            update.running = Some(idle);
        } else if idle {
            // This chat hasn't looked for updates yet; the bar says what it waits for.
            self.cli_update = Some(CliUpdate { installed: String::new(), latest: String::new(), running: Some(true) });
        }
        cx.notify();
    }

    /// The CLI was updated, or the user stopped waiting for it: chats stopped for it continue where they were. A busy chat
    /// keeps its old process until it is started again.
    pub(crate) fn end_cli_update(&mut self, updated: bool, cx: &mut Context<Self>) {
        let held = self.held_by_update();
        match &mut self.cli_update {
            Some(update) if !updated && !update.latest.is_empty() => update.running = None,
            _ => self.cli_update = None,
        }
        if held {
            self.reconnect(cx);
        }
        cx.notify();
    }

    pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
        // Without a message there is no conversation to resume yet.
        if !self.entries.iter().any(|e| matches!(e, Entry::User { .. })) {
            self.session_id = None;
        }
        match self.session_id.clone() {
            // Codex and Gemini send the whole conversation again when they resume it.
            Some(id) if self.agent != Agent::Claude => {
                let title = self.title.clone().unwrap_or_default();
                self.resume(SessionInfo::new(id, title, std::time::SystemTime::now()), cx);
            }
            _ => self.start(cx),
        }
        self.reload_history(cx);
    }

    fn skip_update(&mut self, cx: &mut Context<Self>) {
        if let Some(update) = self.cli_update.take() {
            self.remember(SKIPPED, &update.latest);
        }
        cx.notify();
    }

    /// Bar above the composer; `None` when the CLI is up to date.
    pub(super) fn render_cli_update(&self, cx: &Context<Self>) -> Option<Div> {
        let update = self.cli_update.as_ref()?;
        let cli = self.agent.cli();
        let (title, detail) = match update.running {
            None => (format!("{cli} {} is available", update.latest), format!("You have {}.", update.installed)),
            Some(true) => (format!("Updating {cli}"), "Follow it in the terminal. This chat reconnects when it finishes.".to_string()),
            Some(false) => (format!("Updating {cli}"), "Follow it in the terminal. This chat uses the new version the next time it starts.".to_string()),
        };
        let bar = self
            .card()
            .flex_row()
            .items_center()
            .gap_3()
            .w_full()
            .px_3()
            .py_2()
            .child(icon(Icon::ArrowUp, 14., gpui::rgba(self.palette().accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap_x_2()
                    .text_size(self.fs(12.5))
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(self.color("foreground")).child(title))
                    .child(div().text_color(self.color("descriptionForeground")).child(detail)),
            );
        Some(match update.running {
            None => {
                let installed = update.installed.clone();
                bar.child(self.button("cli-update", "Update", true, cx, move |_, cx| cx.emit(CliUpdateEvent::Start(installed.clone()))))
                    .child(self.button("cli-update-skip", "Skip this version", false, cx, |this, cx| this.skip_update(cx)))
            }
            Some(_) => bar.child(self.button("cli-update-cancel", "Stop waiting", false, cx, |_, cx| cx.emit(CliUpdateEvent::Cancel))),
        })
    }

    /// Setup card or update bar between the conversation and the composer.
    pub(super) fn render_cli_notice(&self, cx: &Context<Self>) -> Option<Div> {
        // An empty chat shows the setup card on the start screen.
        let notice = self.render_setup(cx).filter(|_| !self.entries.is_empty()).or_else(|| self.render_cli_update(cx).filter(|_| self.setup.is_none()))?;
        Some(div().flex_none().flex().justify_center().px_4().pb(px(self.transcript_bottom_pad())).child(div().w_full().max_w(px(820.)).child(notice)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_are_found_and_compared() {
        assert_eq!(version_in("2.1.358 (Claude Code)\n").as_deref(), Some("2.1.358"));
        assert_eq!(version_in("codex-cli 0.179.0").as_deref(), Some("0.179.0"));
        assert_eq!(version_in("codex-cli 0.181.0-alpha.2"), None, "a pre-release is left alone");
        assert_eq!(latest_in("2.1.358").as_deref(), Some("2.1.358"));
        assert_eq!(latest_in(r#"{"name":"@openai/codex","version":"0.180.0"}"#).as_deref(), Some("0.180.0"));
        assert_eq!(latest_in("<html>502 Bad Gateway</html>"), None);
        let newer = |a: &str, b: &str| newer(a.into(), b.into()).is_some();
        assert!(newer("0.99.0", "0.180.0"));
        assert!(!newer("1.6.4", "1.6.4"));
        assert!(!newer("2.1.358", "2.1.352"), "the stable channel can be behind");
    }

    #[test]
    fn turned_off_checks_are_respected() {
        let none = |_: &str| false;
        assert_eq!(claude_channel(&json!({}), none), Some("latest"));
        assert_eq!(claude_channel(&json!({"autoUpdatesChannel": "stable"}), none), Some("stable"));
        assert_eq!(claude_channel(&json!({"env": {"DISABLE_AUTOUPDATER": "1"}}), none), None);
        assert_eq!(claude_channel(&json!({}), |k| k == "DISABLE_UPDATES"), None);
        assert!(codex_checks_off("model = \"x\"\ncheck_for_update_on_startup = false # pinned\n"));
        assert!(!codex_checks_off("check_for_update_on_startup = true\n# check_for_update_on_startup = false\n"));
    }

    #[test]
    fn agy_platforms() {
        assert_eq!(agy_platform("windows", "x86_64"), "windows_amd64");
        assert_eq!(agy_platform("macos", "aarch64"), "darwin_arm64");
    }

    /// `cargo test -p ui -- --ignored live_cli_versions --nocapture`: the vendors still answer with a version.
    #[test]
    #[ignore = "needs the network and the CLIs"]
    fn live_cli_versions() {
        for agent in Agent::ALL {
            let url = latest_url(agent).expect("checks are on");
            let (status, body) = platform::http_request("GET", &url, &[], None).unwrap();
            let latest = latest_in(&String::from_utf8_lossy(&body));
            println!("{agent:?}: installed {:?}, latest {latest:?}, update {:?}", installed_version(agent), check(agent));
            assert!(status == 200 && latest.is_some(), "{url}: {status}");
        }
    }
}
