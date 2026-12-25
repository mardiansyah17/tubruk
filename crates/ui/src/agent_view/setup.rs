//! The agent's CLI is not installed: a card in the chat that runs the vendor's installer in a terminal, and a watch
//! that starts the agent as soon as the CLI shows up, however it was installed.

use std::time::Duration;

use gpui::{Context, Div, FontWeight, Task, div, prelude::*};

use super::{AccountChanged, AgentView, RunInTerminal};

const CHECK_EVERY: Duration = Duration::from_secs(3);
/// The installer may still be writing the program when it is first seen.
const SETTLE: Duration = Duration::from_secs(2);

pub(super) struct Setup {
    /// Install was clicked. Whether it worked is only known by the CLI showing up; its output is in the terminal.
    installing: bool,
    _watch: Task<()>,
}

impl AgentView {
    /// Called by [`AgentView::start`] when there is no CLI to start.
    pub(super) fn begin_setup(&mut self, cx: &mut Context<Self>) {
        self.loading = false;
        if self.setup.is_some() {
            return;
        }
        let agent = self.agent;
        let _watch = cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            loop {
                background.timer(CHECK_EVERY).await;
                if background.spawn(async move { agent.is_installed() }).await {
                    break;
                }
            }
            background.timer(SETTLE).await;
            this.update(cx, |this, cx| {
                this.setup = None;
                this.start(cx);
                this.reload_history(cx);
                cx.emit(AccountChanged);
                cx.notify();
            })
            .ok();
        });
        self.setup = Some(Setup { installing: false, _watch });
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = &mut self.setup else { return };
        setup.installing = true;
        cx.emit(RunInTerminal(self.agent.install_line()));
        cx.notify();
    }

    /// What is missing and how to install it; `None` when the CLI is there.
    pub(super) fn render_setup(&self, cx: &Context<Self>) -> Option<Div> {
        let installing = self.setup.as_ref()?.installing;
        let agent = self.agent;
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let (title, detail) = match installing {
            false => (
                format!("{} isn't installed on this computer", agent.cli()),
                format!("Install runs the official installer in a terminal. When it finishes, this chat connects and you can sign in with your {} account.", agent.account_kind()),
            ),
            true => (
                format!("Waiting for {}", agent.cli()),
                "Follow the installer in the terminal. This chat connects by itself when it finishes.".to_string(),
            ),
        };
        let line = agent.install_line();
        let command = self.code_box(
            div()
                .group("setup-command")
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().text_color(fg).child(line.clone()))
                .child(self.copy_button("setup-copy".into(), "setup-command", line, cx)),
        );
        Some(
            self.attention_card()
                .w_full()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
                        .child(div().text_size(self.fs(12.5)).text_color(muted).child(detail)),
                )
                .child(command)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.button("setup-install", if installing { "Run again" } else { "Install" }, !installing, cx, |this, cx| this.install(cx)))
                        .child(self.button("setup-guide", "Installation guide", false, cx, |this, cx| cx.open_url(this.agent.install_guide()))),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::Agent;

    #[test]
    fn every_agent_installs_from_its_vendor() {
        for (agent, host) in [(Agent::Claude, "https://claude.ai/"), (Agent::Codex, "https://chatgpt.com/"), (Agent::Gemini, "https://antigravity.google/")] {
            let line = agent.install_line();
            assert!(line.contains(host), "{line}");
            // Typed into a terminal: a line break would run half of it.
            assert!(!line.contains(['\n', '\r']), "{line}");
        }
    }
}
