//! The Claude Code-specific part of the chat tab (crate `claude`): permission modes, the CLI process, sessions from
//! transcripts on disk, rewind with file checkpoints, and thinking. The management page (account,
//! permissions, hooks, plugins) lives in `claude_manage.rs`.

use std::path::Path;

use futures::FutureExt;
use futures::future::BoxFuture;
use gpui::Context;
use serde_json::Value;

use agent_protocol::{Event, SessionInfo};

use super::agent::Session;
use super::{AgentView, Entry, Mode, editor_tools};
use crate::icons::Icon;

/// Claude Code permission mode (like the Mode menu in the VS Code extension).
pub(super) const MODES: &[Mode] = &[
    ("default", "Manual", "Asks before edits and most commands", Icon::Hand),
    ("acceptEdits", "Accept edits", "Edits and deletes project files without asking", Icon::Code),
    ("plan", "Plan", "Explores and presents a plan before editing", Icon::FileText),
    ("auto", "Auto", "Runs what it judges lower-risk, blocks the rest, rarely asks", Icon::Zap),
    // Last: left out unless `claudeCode.allowDangerouslySkipPermissions` is on.
    (BYPASS, "Bypass permissions", "Runs even dangerous commands without asking", Icon::Warning),
];

pub(super) const BYPASS: &str = "bypassPermissions";

/// All worktrees of the Git repository that has `cwd` (none outside of one). Runs Git: not for the UI thread.
pub(crate) fn worktrees(cwd: &Path) -> Vec<git::Worktree> {
    git::Repo::discover(cwd).and_then(|r| r.worktrees().ok()).unwrap_or_default()
}

impl AgentView {
    /// The `claude` process for this tab (see [`AgentView::start`]).
    pub(super) fn spawn_claude(&mut self, mode: String, model: Option<String>, send: impl Fn(Event) + Send + 'static) -> std::io::Result<(Session, BoxFuture<'static, anyhow::Result<Value>>)> {
        let options = claude::Options {
            cwd: self.cwd.clone(),
            permission_mode: Some(mode),
            allow_bypass: self.settings.claude_allow_bypass,
            resume: self.session_id.clone(),
            resume_at: self.resume_at.take(),
            model,
            effort: self.effort_choice.clone(),
            tools: editor_tools(),
        };
        claude::Session::spawn(self.agent.program(), &options, send).map(|(s, init)| (Session::Claude(s), init.boxed()))
    }

    /// Transcript is read from disk, then the CLI is restarted with `--resume`.
    pub(super) fn resume_claude(&mut self, info: SessionInfo, cx: &mut Context<Self>) {
        cx.notify();
        let (cwd, id) = (self.cwd.clone(), info.id.clone());
        cx.spawn(async move |this, cx| {
            let conversation = cx.background_executor().spawn(async move { claude::load_session(&cwd, &id) }).await;
            this.update(cx, |this, cx| {
                // Opened from the middle of a chat: the displayed conversation is replaced (still kept in history).
                this.reset_chat();
                this.loading = false;
                match conversation {
                    Ok(c) => {
                        // Like the CLI, the session goes on in its own permission mode (its last event) and on its own
                        // model: the CLI picks that one up by itself, unless it is told which model to use.
                        c.events.into_iter().for_each(|e| this.on_event(e));
                        (this.model_choice, this.model) = (None, c.model);
                    }
                    Err(e) => this.entries.push(Entry::Error(format!("Could not load this session: {e}"))),
                }
                this.parse_pending();
                // The process already running for a new chat is replaced by one that resumes this session.
                this.session = None;
                this.session_id = Some(info.id);
                this.load_aside();
                this.title = Some(info.title);
                this.start(cx);
                // A tab restored at startup only knows the title it had back then.
                this.reload_history(cx);
                this.follow_end();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Contents of saved session `info`, for [`AgentView::preview_session`].
    pub(super) fn preview_claude(&mut self, info: &SessionInfo, cx: &mut Context<Self>) {
        let (cwd, id, generation) = (self.cwd.clone(), info.id.clone(), self.generation);
        cx.spawn(async move |this, cx| {
            let conversation = cx.background_executor().spawn(async move { claude::load_session(&cwd, &id) }).await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let mode = this.mode;
                match conversation {
                    Ok(c) => c.events.into_iter().for_each(|e| this.on_event(e)),
                    Err(e) => this.entries.push(Entry::Error(format!("Could not load this session: {e}"))),
                }
                this.mode = mode;
                this.preview_loaded(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Name this conversation `name`: the running CLI writes it to the transcript and keeps it. `None` without a process.
    pub(crate) fn rename_running(&self, name: &str) -> Option<BoxFuture<'static, anyhow::Result<Value>>> {
        let (session, id) = (self.session.as_ref().and_then(Session::claude)?, self.session_id.as_ref()?);
        Some(session.request("rename_session", serde_json::json!({"title": name, "source": "host", "session_id": id})).boxed())
    }

    /// "Send now" on queued message `uuid`: take it out of the CLI's queue, then send it again without
    /// queueing. If the CLI has just started on it, there is nothing left to do.
    pub(super) fn send_now(&mut self, uuid: String, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(Session::claude) else { return };
        let Some(queued) = self.queued.iter_mut().find(|q| !q.sending && q.uuid() == Some(&uuid)) else { return };
        queued.sending = true;
        let request = session.cancel_message(&uuid);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                let Some(session) = this.session.as_ref().and_then(Session::claude) else { return };
                let Some(queued) = this.queued.iter_mut().find(|q| q.uuid() == Some(&uuid)) else { return };
                match result {
                    Ok(true) => queued.sent = queued.sent.take().map(|sent| session.send_now(sent)),
                    Ok(false) => {}
                    Err(e) => {
                        queued.sending = false;
                        this.entries.push(Entry::Notice(format!("Could not send this message now: {e}")));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Claude rewind: file checkpoints (`rewind_files`) and/or a session branch before that message.
    pub(super) fn rewind_claude(&mut self, index: usize, uuid: String, text: String, code: bool, conversation: bool, cx: &mut Context<Self>) {
        let files = self.session.as_ref().and_then(Session::claude).filter(|_| code).map(|s| s.rewind_files(&uuid));
        let (cwd, session_id) = (self.cwd.clone(), self.session_id.clone());
        self.busy = true;
        self.status = Some("rewinding".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let files = match files {
                Some(f) => f.await.map(|_| ()),
                None => Ok(()),
            };
            let parent = match (&files, conversation, session_id) {
                (Ok(()), true, Some(id)) => Some(cx.background_executor().spawn(async move { claude::parent_uuid(&cwd, &id, &uuid) }).await),
                (Ok(()), true, None) => Some(Ok(None)),
                _ => None,
            };
            this.update(cx, |this, cx| {
                this.busy = false;
                this.status = None;
                match (files, parent) {
                    (Err(e), _) => this.entries.push(Entry::Error(format!("Could not restore files: {e}"))),
                    (Ok(()), Some(Err(e))) => this.entries.push(Entry::Error(format!("Could not rewind the conversation: {e}"))),
                    (Ok(()), Some(Ok(parent))) => {
                        this.restart_at(index, parent, text, cx);
                        this.entries.push(Entry::Notice(match code {
                            true => "Rewound the conversation and restored files.".into(),
                            false => "Rewound the conversation. Files were left as they are.".into(),
                        }));
                    }
                    (Ok(()), None) => this.entries.push(Entry::Notice("Restored files to their state before that message.".into())),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn apply_thinking(&self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_ref().and_then(Session::claude) {
            let request = session.set_thinking(self.thinking);
            cx.spawn(async move |_, _| {
                let _ = request.await;
            })
            .detach();
        }
    }
}
