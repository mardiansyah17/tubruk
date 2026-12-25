//! The Codex-specific part of the chat tab (crate `codex`): work mode, the `codex app-server` process,
//! threads (resume, rewind), special turns (review, compact), and ChatGPT login.

use futures::future::BoxFuture;
use gpui::Context;
use serde_json::Value;

use agent_protocol::{Event, SessionInfo};

use super::agent::Session;
use super::{AccountChanged, AgentView, Entry, Mode, editor_tools};
use crate::icons::Icon;

/// Codex mode: permission policy + sandbox (see `codex::MODE_*`).
pub(super) const MODES: &[Mode] = &[
    (codex::MODE_READ_ONLY, "Read only", "Reads files; asks before edits, commands, and network", Icon::Lock),
    (codex::MODE_AUTO, "Agent", "Edits and runs commands in the project, asks for anything outside", Icon::Code),
    (codex::MODE_FULL_ACCESS, "Full access", "Edits and runs anything without asking, network included", Icon::Zap),
    (codex::MODE_PLAN, "Plan", "Explores and presents a plan before editing", Icon::FileText),
];

impl AgentView {
    pub(super) fn codex(&self) -> Option<&codex::Session> {
        self.session.as_ref()?.codex()
    }

    /// The `codex app-server` process for this tab (see [`AgentView::start`]).
    pub(super) fn spawn_codex(&mut self, mode: String, model: Option<String>, send: impl Fn(Event) + Send + 'static) -> std::io::Result<(Session, BoxFuture<'static, anyhow::Result<Value>>)> {
        let options = codex::Options {
            cwd: self.cwd.clone(),
            model,
            effort: self.effort_choice.clone(),
            mode,
            fast: self.fast,
            resume: self.session_id.clone(),
            tools: editor_tools(),
            detached: false,
        };
        codex::Session::spawn(self.agent.program(), &options, send).map(|(s, init)| (Session::Codex(s), init))
    }

    /// Codex and Gemini: the conversation comes from the process that resumes it (`thread/resume`, `session/load`).
    pub(super) fn resume_in_process(&mut self, info: SessionInfo, cx: &mut Context<Self>) {
        self.session_id = Some(info.id.clone());
        self.title = Some(info.title);
        self.switch_thread(Some(info.id), cx);
        cx.notify();
    }

    /// Codex rewind: the turn of message `index` (uuid = turn id) and everything after it are dropped from the thread;
    /// Codex does not keep file checkpoints, so files are left alone.
    pub(super) fn rewind_codex(&mut self, index: usize, turn: String, text: String, cx: &mut Context<Self>) {
        let Some(request) = self.codex().map(|s| s.revert(&turn)) else { return };
        self.busy = true;
        self.status = Some("rewinding".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.status = None;
                match result {
                    Ok(_) => {
                        this.entries.truncate(index);
                        this.prune_tasks();
                        this.queued.clear();
                        this.last_reply = None;
                        this.input.update(cx, |v, cx| v.set_text(&text, cx));
                        this.entries.push(Entry::Notice("Rewound the conversation. Files were left as they are.".into()));
                    }
                    Err(e) => this.entries.push(Entry::Error(format!("Could not rewind the conversation: {e}"))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Codex: a request that runs its own turn (review, compact); `status` is shown until
    /// that turn finishes.
    pub(super) fn codex_turn(&mut self, status: &str, error: &'static str, cx: &mut Context<Self>, request: fn(&codex::Session) -> futures::future::BoxFuture<'static, anyhow::Result<Value>>) {
        if self.busy {
            return self.entries.push(Entry::Notice("Wait until Codex finishes, then try again.".into()));
        }
        let Some(request) = self.codex().map(request) else { return };
        self.busy = true;
        self.status = Some(status.into());
        self.follow_end();
        cx.spawn(async move |this, cx| {
            if let Err(e) = request.await {
                this.update(cx, |this, cx| {
                    this.busy = false;
                    this.status = None;
                    this.entries.push(Entry::Error(format!("{error}: {e}")));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// ChatGPT login in the browser.
    pub(super) fn codex_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.codex().map(codex::Session::login) else { return };
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(url) => {
                        cx.open_url(&url);
                        this.entries.push(Entry::Notice("Finish signing in to Codex in your browser.".into()));
                    }
                    Err(e) => this.entries.push(Entry::Error(format!("Could not start signing in: {e}"))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn codex_sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.codex().map(codex::Session::logout) else { return };
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        this.account = None;
                        this.entries.push(Entry::Notice("Signed out of Codex.".into()));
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
