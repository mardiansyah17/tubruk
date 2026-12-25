//! The Gemini-specific part of the chat tab: Google's Antigravity CLI (`agy acp`, crate `acp`), its modes, and
//! signing in with a Google account.

use std::path::Path;

use agent_protocol::{Event, SessionInfo, Usage, Window, parse_iso8601};
use futures::FutureExt;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::Context;
use serde_json::Value;

use super::agent::Session;
use super::cli_update::on_thread;
use super::{AccountChanged, AgentView, Entry, Mode, editor_tools};
use crate::icons::Icon;

pub(super) const MODE_DEFAULT: &str = "default";
pub(super) const MODE_ACCEPT_EDITS: &str = "accept-edits";

/// Mode ids of `agy acp`. "Auto" is only offered for some accounts; choosing it elsewhere shows the CLI's error.
pub(super) const MODES: &[Mode] = &[
    (MODE_DEFAULT, "Manual", "Asks before edits and most commands", Icon::Hand),
    (MODE_ACCEPT_EDITS, "Accept edits", "Edits project files without asking", Icon::Code),
    ("plan", "Plan", "Explores and presents a plan before editing", Icon::FileText),
    ("auto", "Auto", "Runs what it judges lower-risk in a sandbox, rarely asks", Icon::Zap),
];

type Spawned = std::io::Result<(acp::Session, BoxFuture<'static, anyhow::Result<Value>>)>;

fn spawn(options: &acp::Options, send: impl Fn(Event) + Send + Sync + 'static) -> Spawned {
    acp::Session::spawn(super::Agent::Gemini.program(), &["acp"], options, send)
}

/// Connection without a conversation, for the session list in the side bar.
pub(crate) fn spawn_detached(cwd: &Path) -> Spawned {
    spawn(&acp::Options { cwd: cwd.into(), detached: true, ..Default::default() }, |_| {})
}

/// Subscription quota, `None` if it can't be read. ACP has no request for it, but the CLI answers `/usage` in print mode
/// by itself: no prompt is sent and no conversation is saved. Call only when signed in.
pub(crate) fn usage(cwd: &Path) -> oneshot::Receiver<Option<Usage>> {
    let (tx, rx) = oneshot::channel();
    let mut command = platform::background_command(super::Agent::Gemini.program());
    command.args(["-p", "/usage", "--output-format", "json", "--print-timeout", "20s"]).current_dir(cwd).stdin(std::process::Stdio::null());
    std::thread::spawn(move || {
        let answer = command.output().ok().and_then(|out| serde_json::from_slice(&out.stdout).ok());
        let _ = tx.send(answer.as_ref().and_then(parse_usage));
    });
    rx
}

/// ponytail: models may be split into groups with their own quota; each window shows the group used the most. Show one
/// bar per group if an account with several turns up.
fn parse_usage(answer: &Value) -> Option<Usage> {
    let buckets: Vec<&Value> = answer["command"]["data"]["groups"].as_array()?.iter().filter_map(|g| g["buckets"].as_array()).flatten().collect();
    let window = |name: &str| {
        let windows = buckets.iter().filter(|b| b["window"] == name).filter_map(|b| {
            let percent = (100. * (1. - b["remaining_fraction"].as_f64()?)).clamp(0., 100.);
            Some(Window { percent, resets_at: b["reset_time"].as_str().and_then(parse_iso8601)? })
        });
        windows.max_by(|a, b| a.percent.total_cmp(&b.percent))
    };
    let usage = Usage { five_hour: window("5h"), seven_day: window("weekly") };
    (usage != Usage::default()).then_some(usage)
}

/// `list` of [`acp::Session::list_sessions`] as (history, archived): the CLI leaves the archived ones out of its picker, its
/// ACP server doesn't.
pub(crate) async fn split_archived(list: BoxFuture<'static, anyhow::Result<Vec<SessionInfo>>>) -> anyhow::Result<(Vec<SessionInfo>, Vec<SessionInfo>)> {
    let sessions = list.await?;
    let archived = on_thread(acp::agy::archived).await.unwrap_or_default();
    Ok(sessions.into_iter().partition(|s| !archived.contains(&s.id)))
}

impl AgentView {
    /// Contents of saved session `info`, for [`AgentView::preview_session`]: loading one over ACP leaves it as it was.
    pub(super) fn preview_gemini(&mut self, info: &SessionInfo, cx: &mut Context<Self>) {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let options = acp::Options { cwd: self.cwd.clone(), resume: Some(info.id.clone()), ..Default::default() };
        let spawned = spawn(&options, move |e| drop(tx.unbounded_send(e))).map(|(session, init)| {
            let outcome = async move {
                let init = init.await?;
                anyhow::ensure!(!init["account"].is_null(), "sign in to Gemini first");
                Ok(())
            };
            (session, outcome.boxed())
        });
        self.preview_events(spawned, rx, cx);
    }

    /// Session `id` is about to be deleted: a process that has had it open keeps its file open, so that process ends. The
    /// chat goes on in a new one, with a new conversation if it was this one.
    pub(crate) fn let_go_of(&mut self, id: &str, cx: &mut Context<Self>) {
        let current = self.session_id() == Some(id);
        if !current && (self.busy || !self.gemini().is_some_and(|s| s.has_opened(id))) {
            return;
        }
        // Events of the stopped process are no longer listened to.
        self.generation += 1;
        self.session = None;
        match current {
            true => self.clear_session(cx),
            false => self.reconnect(cx),
        }
    }

    /// Read the quota again: at the start, after signing in, and after every turn.
    pub(super) fn refresh_gemini_usage(&mut self, cx: &mut Context<Self>) {
        if self.gemini().is_none() || self.account.is_none() {
            return;
        }
        let usage = usage(&self.cwd);
        cx.spawn(async move |this, cx| {
            let Ok(Some(usage)) = usage.await else { return };
            this.update(cx, |this, cx| {
                this.usage = usage;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn gemini(&self) -> Option<&acp::Session> {
        self.session.as_ref()?.gemini()
    }

    /// The `agy acp` process for this tab (see [`AgentView::start`]).
    pub(super) fn spawn_gemini(&mut self, mode: String, model: Option<String>, send: impl Fn(Event) + Send + Sync + 'static) -> std::io::Result<(Session, BoxFuture<'static, anyhow::Result<Value>>)> {
        let options = acp::Options { cwd: self.cwd.clone(), model, effort: self.effort_choice.clone(), mode: Some(mode), resume: self.session_id.clone(), detached: false, tools: editor_tools() };
        spawn(&options, send).map(|(s, init)| (Session::Gemini(s), init))
    }

    /// Google sign-in; the CLI opens the browser and the request finishes when that is done.
    pub(super) fn gemini_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.gemini().map(acp::Session::login) else { return };
        self.entries.push(Entry::Notice("Finish signing in to Gemini in your browser.".into()));
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.entries.push(match result {
                    Ok(()) => Entry::Notice("Signed in to Gemini.".into()),
                    Err(e) => Entry::Error(format!("Could not sign in: {e}. You can also run `agy` in a terminal and sign in there.")),
                });
                this.reload_history(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn gemini_sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.gemini().map(acp::Session::logout) else { return };
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        this.account = None;
                        this.entries.push(Entry::Notice("Signed out of Gemini.".into()));
                        cx.emit(AccountChanged);
                    }
                    Err(e) => this.entries.push(Entry::Error(format!("Could not sign out: {e}"))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_is_what_was_used_of_each_window() {
        // Shape of `agy` 1.6.3.
        let bucket = |window: &str, left: f64| json!({"window": window, "remaining_fraction": left, "reset_time": "2026-12-05T12:10:00Z"});
        let answer = json!({"command": {"name": "usage", "data": {"groups": [
            {"name": "Gemini Models", "buckets": [bucket("weekly", 0.75), bucket("5h", 0.5)]},
            {"name": "Other", "buckets": [bucket("weekly", 0.25)]},
        ]}}});
        let window = |percent| Some(Window { percent, resets_at: 1_796_472_600 });
        assert_eq!(parse_usage(&answer), Some(Usage { five_hour: window(50.), seven_day: window(75.) }));
        assert_eq!(parse_usage(&json!({"status": "SUCCESS", "response": "text"})), None);
    }

    /// Against the real CLI, signed in: `cargo test -p ui -- --ignored live_gemini_usage --nocapture`. Costs no quota.
    #[test]
    #[ignore = "needs the Antigravity CLI"]
    fn live_gemini_usage() {
        let usage = futures::executor::block_on(usage(&std::env::temp_dir())).unwrap();
        println!("{usage:?}");
        assert!(usage.is_some_and(|u| u.five_hour.is_some() && u.seven_day.is_some()));
    }
}
