//! The agent behind a chat tab: Claude Code (crate `claude`), Codex (crate `codex`), or Gemini (crate
//! `acp` running the Antigravity CLI); the last two translate their protocol into Claude events. The view is the same; what differs is the process, modes, and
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
    /// Google's Antigravity CLI (`agy acp`), the successor of the Gemini CLI.
    Gemini,
}

impl Agent {
    pub(crate) const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Gemini];

    /// Key in the folder session file (`recent::SavedAgent::agent`).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Gemini => "gemini",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.key() == key)
    }

    /// Product name for the tab title, start screen, and messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Gemini => "Gemini",
        }
    }

    /// Name inside sentences ("Allow Claude to use …").
    pub(super) fn short(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Codex => "Codex",
            Agent::Gemini => "Gemini",
        }
    }

    /// The agent's signature color for chat panel accents (buttons, composer edge, gradients).
    pub(crate) fn palette(self) -> super::Palette {
        match self {
            Agent::Claude => super::CLAUDE_PALETTE,
            Agent::Codex => super::CODEX_PALETTE,
            Agent::Gemini => super::GEMINI_PALETTE,
        }
    }

    pub(crate) fn logo(self) -> Icon {
        match self {
            Agent::Claude => Icon::ClaudeLogo,
            Agent::Codex => Icon::Codex,
            Agent::Gemini => Icon::Gemini,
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
            Agent::Gemini => Icon::GeminiColor.path(),
        }
    }

    pub(super) fn modes(self) -> &'static [Mode] {
        match self {
            Agent::Claude => super::claude_chat::MODES,
            Agent::Codex => super::codex_chat::MODES,
            Agent::Gemini => super::gemini_chat::MODES,
        }
    }

    /// Initial mode before the user has ever chosen (Codex: "Agent", its CLI's default).
    pub(super) fn default_mode(self) -> usize {
        match self {
            Agent::Claude => 0,
            Agent::Codex => 1,
            Agent::Gemini => 0,
        }
    }

    /// Project instructions file read by the agent.
    pub(super) fn instructions(self) -> &'static str {
        match self {
            Agent::Claude => "CLAUDE.md",
            Agent::Codex => "AGENTS.md",
            Agent::Gemini => "AGENTS.md",
        }
    }

    /// File with the composer's last choices in the config folder.
    pub(super) fn choices_file(self) -> &'static str {
        match self {
            Agent::Claude => "claude-choices.json",
            Agent::Codex => "codex-choices.json",
            Agent::Gemini => "gemini-choices.json",
        }
    }

    /// The CLI's program, looked up with `platform::find_program`.
    pub(crate) fn program(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Gemini => "agy",
        }
    }

    /// The CLI is on this computer. Reads folders on PATH: not for every frame.
    pub(crate) fn is_installed(self) -> bool {
        platform::find_program(self.program()).is_some()
    }

    /// Product name of the CLI the user installs.
    pub(crate) fn cli(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex CLI",
            Agent::Gemini => "Antigravity CLI",
        }
    }

    /// Account the user signs in with once the CLI is installed.
    pub(super) fn account_kind(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            Agent::Codex => "ChatGPT",
            Agent::Gemini => "Google",
        }
    }

    /// Shell line that runs the vendor's own installer.
    pub(super) fn install_line(self) -> String {
        platform::install_script_line(match self {
            Agent::Claude => "https://claude.ai/install",
            Agent::Codex => "https://chatgpt.com/codex/install",
            Agent::Gemini => "https://antigravity.google/cli/install",
        })
    }

    pub(super) fn install_guide(self) -> &'static str {
        match self {
            Agent::Claude => "https://code.claude.com/docs/en/setup",
            Agent::Codex => "https://github.com/openai/codex#readme",
            Agent::Gemini => "https://antigravity.google/docs/getting-started?tab=cli",
        }
    }

    /// `/` menu actions available for this agent. Management pages (permissions, hooks, plugins),
    /// thinking, and editor settings are Claude CLI only; review, compact, and fast mode are Codex only
    /// (Claude has `/review` and `/compact` as its own CLI slash commands).
    pub(super) fn supports(self, action: Action) -> bool {
        match action {
            Action::Thinking | Action::Permissions | Action::Hooks | Action::Plugins | Action::Config => self == Agent::Claude,
            Action::Review | Action::Compact | Action::Fast => self == Agent::Codex,
            // ACP cannot cut a conversation at a message.
            Action::Rewind => self != Agent::Gemini,
            _ => true,
        }
    }

    /// Dialog commands (`dialog::DIALOG_COMMANDS`, per subtype) this agent can answer.
    pub(super) fn supports_dialog(self, subtype: &str) -> bool {
        match self {
            Agent::Claude => true,
            Agent::Codex => matches!(subtype, "mcp_status" | "get_skills_dialog"),
            Agent::Gemini => false,
        }
    }
}

fn unavailable(agent: Agent) -> BoxFuture<'static, Result<Value>> {
    futures::future::ready(Err(anyhow::anyhow!("Not available in {}", agent.name()))).boxed()
}

/// The running agent process.
pub(super) enum Session {
    Claude(claude::Session),
    Codex(codex::Session),
    Gemini(acp::Session),
}

impl Session {
    pub(super) fn claude(&self) -> Option<&claude::Session> {
        match self {
            Session::Claude(s) => Some(s),
            _ => None,
        }
    }

    pub(super) fn codex(&self) -> Option<&codex::Session> {
        match self {
            Session::Codex(s) => Some(s),
            _ => None,
        }
    }

    pub(super) fn gemini(&self) -> Option<&acp::Session> {
        match self {
            Session::Gemini(s) => Some(s),
            _ => None,
        }
    }

    /// The message as sent, if it can still be taken back while queued (Claude). The others get a message
    /// into the running turn themselves.
    pub(super) fn send_message(&self, text: &str, context: &[String], images: &[(&str, &[u8])]) -> Option<claude::Sent> {
        match self {
            Session::Claude(s) => return Some(s.send_message(text, context, images)),
            Session::Codex(s) => s.send_message(text, context, images),
            Session::Gemini(s) => s.send_message(text, context, images),
        }
        None
    }

    pub(super) fn interrupt(&self) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.interrupt().boxed(),
            Session::Codex(s) => s.interrupt(),
            Session::Gemini(s) => s.interrupt(),
        }
    }

    pub(super) fn usage(&self) -> BoxFuture<'static, Result<Usage>> {
        match self {
            Session::Claude(s) => s.usage().boxed(),
            Session::Codex(s) => s.usage(),
            // ACP has no quota request; see `AgentView::refresh_gemini_usage`.
            Session::Gemini(_) => futures::future::ready(Err(anyhow::anyhow!("Not part of ACP"))).boxed(),
        }
    }

    pub(super) fn set_model(&self, model: &str) -> BoxFuture<'static, Result<String>> {
        match self {
            Session::Claude(s) => s.set_model(model).boxed(),
            Session::Codex(s) => s.set_model(model),
            Session::Gemini(s) => s.set_model(model),
        }
    }

    pub(super) fn effort(&self) -> BoxFuture<'static, Result<Option<String>>> {
        match self {
            Session::Claude(s) => s.effort().boxed(),
            Session::Codex(s) => s.effort(),
            Session::Gemini(s) => s.effort(),
        }
    }

    pub(super) fn set_effort(&self, level: &str) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.set_effort(level).boxed(),
            Session::Codex(s) => s.set_effort(level),
            Session::Gemini(s) => s.set_effort(level),
        }
    }

    /// Claude permission mode (`set_permission_mode`) or Codex work mode.
    pub(super) fn set_mode(&self, mode: &str) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.set_permission_mode(mode).boxed(),
            Session::Codex(s) => s.set_mode(mode),
            Session::Gemini(s) => s.set_mode(mode),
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
                _ => unavailable(Agent::Codex),
            },
            Session::Gemini(_) => unavailable(Agent::Gemini),
        }
    }

    /// Stop one task (subagent, background command, workflow); the conversation goes on.
    pub(super) fn stop_task(&self, id: &str) -> BoxFuture<'static, Result<Value>> {
        match self {
            Session::Claude(s) => s.request("stop_task", serde_json::json!({"task_id": id})).boxed(),
            Session::Codex(s) => s.stop_task(id),
            Session::Gemini(_) => unavailable(Agent::Gemini),
        }
    }

    pub(super) fn respond(&self, request_id: &str, decision: &Decision) {
        match self {
            Session::Claude(s) => s.respond(request_id, decision),
            Session::Codex(s) => s.respond(request_id, decision),
            Session::Gemini(s) => s.respond(request_id, decision),
        }
    }

    pub(super) fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        match self {
            Session::Claude(s) => s.answer(call, result),
            Session::Codex(s) => s.answer(call, result),
            Session::Gemini(s) => s.answer(call, result),
        }
    }
}
