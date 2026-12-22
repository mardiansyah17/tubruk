//! The agent behind a chat tab: Claude Code (crate `claude`) or Codex (crate `codex`, which
//! translates its protocol into Claude events). The view is the same; what differs is the process, modes, and
//! available actions ([`Agent::supports`]).

use anyhow::Result;
use agent_protocol::{Decision, ToolCall, Usage};
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;

use super::{Action, Mode};
use crate::icons::Icon;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Agent {
    Claude,
    Codex,
}

impl Agent {
    /// Key in the folder session file (`recent::SavedAgent::agent`).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        [Agent::Claude, Agent::Codex].into_iter().find(|a| a.key() == key)
    }

    /// Product name for the tab title, start screen, and messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
        }
    }

    /// Name inside sentences ("Allow Claude to use …").
    pub(super) fn short(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Codex => "Codex",
        }
    }

    /// The agent's signature color for chat panel accents (buttons, composer edge, gradients).
    pub(crate) fn palette(self) -> super::Palette {
        match self {
            Agent::Claude => super::CLAUDE_PALETTE,
            Agent::Codex => super::CODEX_PALETTE,
        }
    }

    pub(crate) fn logo(self) -> Icon {
        match self {
            Agent::Claude => Icon::ClaudeLogo,
            Agent::Codex => Icon::Codex,
        }
    }

    /// Logo in its original colors (Claude terracotta, Codex purple-blue gradient) at `size` px.
    pub(crate) fn color_logo(self, size: f32) -> gpui::Img {
        use gpui::Styled;
        gpui::img(self.color_logo_path()).size(gpui::px(size)).flex_none()
    }

    pub(crate) fn color_logo_path(self) -> &'static str {
        match self {
            Agent::Claude => Icon::ClaudeColor.path(),
            Agent::Codex => Icon::CodexColor.path(),
        }
    }

    pub(super) fn modes(self) -> &'static [Mode] {
        match self {
            Agent::Claude => super::claude_chat::MODES,
            Agent::Codex => super::codex_chat::MODES,
        }
    }

    /// Initial mode before the user has ever chosen (Codex: "Agent", its CLI's default).
    pub(super) fn default_mode(self) -> usize {
        match self {
            Agent::Claude => 0,
            Agent::Codex => 1,
        }
    }

    /// Project instructions file read by the agent.
    pub(super) fn instructions(self) -> &'static str {
        match self {
            Agent::Claude => "CLAUDE.md",
            Agent::Codex => "AGENTS.md",
        }
    }

    /// File with the composer's last choices in the config folder.
    pub(super) fn choices_file(self) -> &'static str {
        match self {
            Agent::Claude => "claude-choices.json",
            Agent::Codex => "codex-choices.json",
        }
    }

    pub(super) fn install_hint(self) -> &'static str {
        match self {
            Agent::Claude => "Install it from https://claude.com/claude-code and make sure `claude` is on PATH.",
            Agent::Codex => "Install the Codex CLI (npm install -g @openai/codex) and make sure `codex` is on PATH.",
        }
    }

    /// `/` menu actions available for this agent. Management pages (permissions, hooks, plugins),
    /// thinking, and editor settings are Claude CLI only; review, compact, and fast mode are Codex only
    /// (Claude has `/review` and `/compact` as its own CLI slash commands).
    pub(super) fn supports(self, action: Action) -> bool {
        match action {
            Action::Thinking | Action::Permissions | Action::Hooks | Action::Plugins | Action::Config => self == Agent::Claude,
            Action::Review | Action::Compact | Action::Fast => self == Agent::Codex,
            _ => true,
        }
    }

    /// Dialog commands (`dialog::DIALOG_COMMANDS`, per subtype) this agent can answer.
    pub(super) fn supports_dialog(self, subtype: &str) -> bool {
        self == Agent::Claude || matches!(subtype, "mcp_status" | "get_skills_dialog")
    }
}

/// The running agent process.
pub(super) enum Session {
    Claude(claude::Session),
    Codex(codex::Session),
}

impl Session {
    pub(super) fn claude(&self) -> Option<&claude::Session> {
        match self {
            Session::Claude(s) => Some(s),
            Session::Codex(_) => None,
        }
    }

    pub(super) fn codex(&self) -> Option<&codex::Session> {
        match self {
            Session::Codex(s) => Some(s),
            Session::Claude(_) => None,
        }
    }

    pub(super) fn send_message(&self, text: &str, context: &[String], images: &[(&str, &[u8])]) {
        match self {
            Session::Claude(s) => s.send_message(text, context, images),
            Session::Codex(s) => s.send_message(text, context, images),
        }
    }

    pub(super) fn interrupt(&self) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.interrupt().boxed(),
            Session::Codex(s) => s.interrupt(),
        }
    }

    pub(super) fn usage(&self) -> BoxFuture<'static, Result<Usage>> {
        match self {
            Session::Claude(s) => s.usage().boxed(),
            Session::Codex(s) => s.usage(),
        }
    }

    pub(super) fn set_model(&self, model: &str) -> BoxFuture<'static, Result<String>> {
        match self {
            Session::Claude(s) => s.set_model(model).boxed(),
            Session::Codex(s) => s.set_model(model),
        }
    }

    pub(super) fn effort(&self) -> BoxFuture<'static, Result<Option<String>>> {
        match self {
            Session::Claude(s) => s.effort().boxed(),
            Session::Codex(s) => s.effort(),
        }
    }

    pub(super) fn set_effort(&self, level: &str) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.set_effort(level).boxed(),
            Session::Codex(s) => s.set_effort(level),
        }
    }

    /// Claude permission mode (`set_permission_mode`) or Codex work mode.
    pub(super) fn set_mode(&self, mode: &str) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.set_permission_mode(mode).boxed(),
            Session::Codex(s) => s.set_mode(mode),
        }
    }

    /// Claude CLI control request (management pages); Codex has none, and those pages are never
    /// opened in a Codex tab ([`Agent::supports`]).
    pub(super) fn request(&self, subtype: &str, params: Value) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.request(subtype, params).boxed(),
            Session::Codex(s) => match subtype {
                "mcp_status" => s.mcp_status(),
                "get_skills_dialog" => s.skills_dialog(),
                _ => futures::future::ready(Err(anyhow::anyhow!("Not available in Codex"))).boxed(),
            },
        }
    }

    /// Stop one task (subagent, background command, workflow); the conversation goes on.
    pub(super) fn stop_task(&self, id: &str) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.request("stop_task", serde_json::json!({"task_id": id})).boxed(),
            Session::Codex(s) => s.stop_task(id),
        }
    }

    pub(super) fn respond(&self, request_id: &str, decision: &Decision) {
        match self {
            Session::Claude(s) => s.respond(request_id, decision),
            Session::Codex(s) => s.respond(request_id, decision),
        }
    }

    pub(super) fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        match self {
            Session::Claude(s) => s.answer(call, result),
            Session::Codex(s) => s.answer(call, result),
        }
    }
}
