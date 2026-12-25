//! The Codex-specific part of the chat tab (crate `codex`): work mode, the `codex app-server` process,
//! threads (resume, rewind), special turns (review, compact), and ChatGPT login.

use futures::channel::mpsc::UnboundedReceiver;
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use gpui::Context;
use serde_json::Value;

use agent_protocol::{Event, SessionInfo};

use super::agent::{Agent, Session};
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
        if self.agent == Agent::Codex {
            // Like the CLI, the thread goes on with its own model, effort and permissions.
            self.keep_mode = true;
            (self.model_choice, self.model, self.effort_choice) = (None, None, None);
        }
        self.switch_thread(Some(info.id), cx);
        cx.notify();
    }

    /// Contents of saved thread `info`, for [`AgentView::preview_session`]: read by a process that doesn't resume it.
    pub(super) fn preview_codex(&mut self, info: &SessionInfo, cx: &mut Context<Self>) {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let options = codex::Options { cwd: self.cwd.clone(), detached: true, ..Default::default() };
        let spawned = codex::Session::spawn(self.agent.program(), &options, move |e| drop(tx.unbounded_send(e)));
        // Requests wait until it is initialized; a failure comes as an event.
        let spawned = spawned.map(|(session, _)| (session.preview(&info.id), session).1).map(|session| (session, futures::future::ready(Ok(())).boxed()));
        self.preview_events(spawned, rx, cx);
    }

    /// Show the conversation the just started process `spawned` sends to `rx`, then stop it. Its future tells what went wrong.
    pub(super) fn preview_events<S: 'static>(&mut self, spawned: std::io::Result<(S, BoxFuture<'static, anyhow::Result<()>>)>, mut rx: UnboundedReceiver<Event>, cx: &mut Context<Self>) {
        let (session, outcome) = match spawned {
            Ok(spawned) => spawned,
            Err(e) => {
                self.entries.push(Entry::Error(format!("Could not load this session: {e}")));
                return self.preview_loaded(cx);
            }
        };
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let mut events = Vec::new();
            while let Some(event) = rx.next().await {
                let end = matches!(&event, Event::Other(v) if v["type"] == "history_loaded") || matches!(event, Event::Exited { .. });
                events.push(event);
                if end {
                    break;
                }
            }
            let outcome = outcome.await;
            drop(session);
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    events.into_iter().for_each(|e| this.on_event(e));
                    if let Err(e) = outcome {
                        this.entries.push(Entry::Error(format!("Could not load this session: {e}")));
                    }
                    this.preview_loaded(cx);
                }
            })
            .ok();
        })
        .detach();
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
