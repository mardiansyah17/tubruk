//! Bottom panel: terminal (several shell sessions in a pseudo-terminal, can be split and use
//! different shell profiles) and output (workspace message history).

use std::ops::Range;

use gpui::{
    Anchor, AnyElement, Context, Entity, Focusable, FontWeight, MouseButton, SharedString, UniformList, Window, anchored,
    deferred, div, point, prelude::*, px, uniform_list,
};
use platform::ShellProfile;
use terminal::TerminalConfig;

use super::chrome::{MenuEntry, MenuRun, item};
use super::context_menu::Target;
use super::{NewTerminal, SelectDefaultProfile, SplitTerminal, Workspace};
use crate::icons::{Icon, icon};
use crate::terminal_view::{TerminalEvent, TerminalView};

/// Lines kept in the Output tab; the oldest are dropped.
const MAX_LINES: usize = 5000;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PanelTab {
    Problems,
    Terminal,
    Output,
    DebugConsole,
}

/// Dropdown in the panel header.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum PanelMenu {
    /// Chevron beside +: new terminal per profile.
    Profiles,
    /// The `···` button.
    More,
}

/// What the profile chosen in the picker is used for.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ProfileAction {
    New,
    Split,
    SetDefault,
}

/// Terminal sessions per group: the active group shows in the panel, sessions in one group are side by side
/// (split). Each group stores its active session index; a group is never empty.
pub(super) struct Groups<T> {
    list: Vec<(Vec<T>, usize)>,
    active: usize,
}

impl<T: PartialEq> Groups<T> {
    fn new() -> Self {
        Self { list: Vec::new(), active: 0 }
    }

    fn active(&self) -> Option<&T> {
        let (items, i) = self.list.get(self.active)?;
        items.get(*i)
    }

    fn iter(&self) -> impl Iterator<Item = &T> {
        self.list.iter().flat_map(|(items, _)| items)
    }

    fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Add a session: next to the active session (split), or as a new group.
    fn add(&mut self, item: T, split: bool) {
        match self.list.get_mut(self.active).filter(|_| split) {
            Some((items, i)) => {
                *i += 1;
                items.insert(*i, item);
            }
            None => {
                self.list.push((vec![item], 0));
                self.active = self.list.len() - 1;
            }
        }
    }

    /// Make `item` the active session (its group becomes active too).
    fn focus(&mut self, item: &T) {
        for (g, (items, i)) in self.list.iter_mut().enumerate() {
            if let Some(pos) = items.iter().position(|x| x == item) {
                (*i, self.active) = (pos, g);
            }
        }
    }

    /// Remove `item`; a group that becomes empty is deleted. `false` if not found.
    fn remove(&mut self, item: &T) -> bool {
        let found = self.list.iter().enumerate().find_map(|(g, (items, _))| Some((g, items.iter().position(|x| x == item)?)));
        let Some((g, pos)) = found else { return false };
        let (items, i) = &mut self.list[g];
        items.remove(pos);
        if pos < *i || *i == items.len() {
            *i = i.saturating_sub(1);
        }
        if items.is_empty() {
            self.list.remove(g);
            if g < self.active || self.active == self.list.len() {
                self.active = self.active.saturating_sub(1);
            }
        }
        true
    }
}

/// Profile for a new terminal: name from settings, or a profile with the OS default shell program.
fn default_profile(profiles: &[ShellProfile], setting: Option<&str>, default_shell: &str) -> ShellProfile {
    setting
        .and_then(|name| profiles.iter().find(|p| p.name.eq_ignore_ascii_case(name)))
        .or_else(|| profiles.iter().find(|p| p.program.eq_ignore_ascii_case(default_shell)))
        .cloned()
        .unwrap_or_else(|| ShellProfile { name: default_shell.into(), program: default_shell.into(), args: Vec::new() })
}

pub(super) struct Panel {
    pub visible: bool,
    pub tab: PanelTab,
    /// Panel height (px), draggable via the gap above it.
    pub height: f32,
    pub resizing: bool,
    groups: Groups<Entity<TerminalView>>,
    /// Header dropdown currently open.
    pub menu: Option<PanelMenu>,
    /// The panel fills the editor area.
    pub maximized: bool,
    output: Vec<String>,
    /// Problems tab filter box, and files whose group is collapsed.
    pub problems_filter: Entity<crate::EditorView>,
    pub collapsed: std::collections::HashSet<std::path::PathBuf>,
}

impl Panel {
    pub fn new(problems_filter: Entity<crate::EditorView>) -> Self {
        Self {
            problems_filter,
            collapsed: Default::default(),
            visible: false,
            tab: PanelTab::Terminal,
            height: 260.,
            resizing: false,
            groups: Groups::new(),
            menu: None,
            maximized: false,
            output: Vec::new(),
        }
    }

    /// Record a workspace message to the Output tab.
    pub fn log(&mut self, message: &str) {
        append(&mut self.output, &format!("{message}\n"), MAX_LINES);
    }

    /// All terminal sessions in all groups.
    pub fn terminals(&self) -> impl Iterator<Item = &Entity<TerminalView>> {
        self.groups.iter()
    }
}

/// Append `text` to `lines`: the piece before the first `\n` continues the last line.
fn append(lines: &mut Vec<String>, text: &str, max: usize) {
    let mut parts = text.split('\n');
    match (lines.last_mut(), parts.next()) {
        (Some(last), Some(first)) => last.push_str(first),
        (None, Some(first)) => lines.push(first.to_string()),
        _ => {}
    }
    lines.extend(parts.map(str::to_string));
    if lines.len() > max {
        lines.drain(..lines.len() - max);
    }
}

impl Workspace {
    pub(super) fn toggle_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.visible {
            return self.hide_panel(window, cx);
        }
        let tab = self.panel.tab;
        self.show_panel(tab, window, cx);
    }

    /// Ctrl+`: show the terminal, or hide the panel if the terminal is already showing.
    pub(super) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.visible && self.panel.tab == PanelTab::Terminal {
            return self.hide_panel(window, cx);
        }
        self.show_panel(PanelTab::Terminal, window, cx);
    }

    /// Ctrl+Shift+`: new shell session (default profile) as a new group.
    pub(super) fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_terminal_with(None, window, cx);
    }

    pub(super) fn new_terminal_with(&mut self, profile: Option<ShellProfile>, window: &mut Window, cx: &mut Context<Self>) {
        self.spawn_terminal(profile, false, cx);
        self.show_panel(PanelTab::Terminal, window, cx);
    }

    /// Ctrl+Shift+5: new session beside the active session (same group).
    pub(super) fn split_terminal(&mut self, profile: Option<ShellProfile>, window: &mut Window, cx: &mut Context<Self>) {
        self.spawn_terminal(profile, true, cx);
        self.show_panel(PanelTab::Terminal, window, cx);
    }

    pub(super) fn show_panel(&mut self, tab: PanelTab, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.visible = true;
        self.panel.tab = tab;
        if tab == PanelTab::Terminal {
            if self.panel.groups.is_empty() {
                self.spawn_terminal(None, false, cx);
            }
            self.focus_terminal(window, cx);
        }
        cx.notify();
    }

    fn hide_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.visible = false;
        self.panel.menu = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn focus_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.panel.groups.active() {
            window.focus(&t.focus_handle(cx), cx);
        }
    }

    /// Profile for a new terminal (`terminal.integrated.defaultProfile.<os>`).
    pub(super) fn default_profile(&self) -> ShellProfile {
        default_profile(platform::shell_profiles(), self.settings.default_terminal_profile(), &platform::default_shell())
    }

    /// Save `profile` as the default profile in settings.json.
    pub(super) fn set_default_profile(&mut self, profile: &ShellProfile, cx: &mut Context<Self>) {
        self.settings.set_default_terminal_profile(&profile.name);
        self.save_setting(settings::default_profile_key(), &profile.name, cx);
    }

    /// Run a shell (default profile if `None`) in the project folder (or the app's working folder)
    /// and make it the active session.
    fn spawn_terminal(&mut self, profile: Option<ShellProfile>, split: bool, cx: &mut Context<Self>) {
        self.spawn_terminal_in(profile, split, None, cx);
    }

    /// New terminal in `cwd` (default: project folder) that immediately runs `line`, like a
    /// VS Code task; its shell stays open after the command finishes.
    pub(super) fn run_in_terminal(&mut self, cwd: Option<std::path::PathBuf>, line: String, window: &mut Window, cx: &mut Context<Self>) {
        self.spawn_terminal_in(None, false, cwd, cx);
        if let Some(t) = self.panel.groups.active() {
            t.read(cx).send_text(&format!("{line}\r"));
        }
        self.show_panel(PanelTab::Terminal, window, cx);
    }

    pub(super) fn spawn_terminal_in(&mut self, profile: Option<ShellProfile>, split: bool, cwd: Option<std::path::PathBuf>, cx: &mut Context<Self>) {
        let profile = profile.unwrap_or_else(|| self.default_profile());
        let glyph = if profile.name.contains("Git Bash") { Icon::Git } else { Icon::Terminal };
        let cwd = cwd.or_else(|| self.project.as_ref().map(|p| p.root.clone())).or_else(|| std::env::current_dir().ok());
        let config = TerminalConfig {
            shell: profile.program,
            args: profile.args,
            cwd,
            scrollback: self.settings.terminal_scrollback,
            cursor_shape: crate::terminal_view::cursor_shape(&self.settings),
        };
        let view = cx.new(|cx| {
            let mut view = TerminalView::new(config, &self.settings, &self.theme, cx);
            view.icon = glyph;
            view
        });
        cx.subscribe(&view, |this, view, event, cx| match event {
            TerminalEvent::Title => cx.notify(),
            TerminalEvent::Focused => {
                this.panel.groups.focus(&view);
                cx.notify();
            }
            TerminalEvent::ContextMenu(position) => this.open_context_menu(Target::Terminal(view), *position, cx),
            // The shell exited (e.g. `exit`): its session is closed.
            TerminalEvent::Exited => {
                if this.panel.groups.remove(&view) {
                    cx.notify();
                }
            }
        })
        .detach();
        self.panel.groups.add(view, split);
    }

    fn activate_terminal(&mut self, view: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.groups.focus(view);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// Alt+K in the terminal: its selection (or the visible screen) into the Claude Code input as a code block.
    pub(super) fn send_terminal_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.panel.groups.active().and_then(|t| t.read(cx).claude_text()) else {
            return self.show_message("The terminal has no output to send".into(), cx);
        };
        let claude = self.reveal_claude(window, cx);
        claude.update(cx, |c, cx| c.insert_terminal_output(&text, cx));
        window.focus(&claude.focus_handle(cx), cx);
    }

    /// Close all sessions.
    fn kill_all_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.groups = Groups::new();
        self.hide_panel(window, cx);
    }

    pub(super) fn toggle_maximized_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.maximized = !self.panel.maximized;
        if !self.panel.visible {
            let tab = self.panel.tab;
            self.show_panel(tab, window, cx);
        }
        cx.notify();
    }

    /// Close the active session (its shell is stopped).
    pub(super) fn kill_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.panel.groups.active().cloned() {
            Some(t) => self.close_terminal(&t, window, cx),
            None => self.hide_panel(window, cx),
        }
    }

    /// Close one session; the panel closes if there are no sessions left.
    fn close_terminal(&mut self, view: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.groups.remove(view);
        if self.panel.groups.is_empty() {
            return self.hide_panel(window, cx);
        }
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// Content of the dropdown beside the + button (similar to VS Code).
    fn terminal_menu(&self, window: &Window) -> Vec<MenuEntry> {
        let key = |action: &dyn gpui::Action| self.shortcut(window, action);
        let mut entries = vec![
            item("New Terminal", key(&NewTerminal), |this, window, cx| this.new_terminal(window, cx)),
            item("Split Terminal", key(&SplitTerminal), |this, window, cx| this.split_terminal(None, window, cx)),
            None,
        ];
        let default = self.default_profile().name;
        for p in platform::shell_profiles() {
            let label = if p.name == default { format!("{} (Default)", p.name) } else { p.name.clone() };
            let p = p.clone();
            entries.push(item(label, None, move |this, window, cx| this.new_terminal_with(Some(p.clone()), window, cx)));
        }
        entries.extend([
            item("Split Terminal with Profile…", None, |this, window, cx| {
                this.pick_profile(ProfileAction::Split, window, cx)
            }),
            None,
            item("Configure Terminal Settings", None, |this, window, cx| {
                this.open_config_file("settings.json", window, cx)
            }),
            item("Select Default Profile", key(&SelectDefaultProfile), |this, window, cx| {
                this.pick_profile(ProfileAction::SetDefault, window, cx)
            }),
        ]);
        entries
    }

    /// Content of the `···` menu.
    fn more_menu(&self) -> Vec<MenuEntry> {
        vec![
            item("Kill All Terminals", None, |this, window, cx| this.kill_all_terminals(window, cx)),
            None,
            item("Configure Terminal Settings", None, |this, window, cx| {
                this.open_config_file("settings.json", window, cx)
            }),
            item("Select Default Profile", None, |this, window, cx| {
                this.pick_profile(ProfileAction::SetDefault, window, cx)
            }),
        ]
    }

    /// Button that opens dropdown `which`. While open, a transparent layer covers the
    /// window: a click anywhere (including the button) only closes the dropdown.
    fn render_menu_button(
        &self,
        which: PanelMenu,
        button: gpui::Stateful<gpui::Div>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let open = self.panel.menu == Some(which);
        // A just-closed dropdown is still drawn briefly while fading out.
        let exit = self.panel_menu_fade.exiting(cx.reduce_motion(), window).filter(|(m, _)| **m == which).map(|(_, t)| t);
        let button = button.when(open, |d| d.bg(self.color("toolbar.activeBackground")));
        let viewport = window.viewport_size();
        div().relative().child(button).when(open || exit.is_some(), |d| {
            let overlay = div().w(viewport.width).h(viewport.height).occlude().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.panel.menu = None;
                    cx.notify();
                }),
            );
            let entries = match which {
                PanelMenu::Profiles => self.terminal_menu(window),
                PanelMenu::More => self.more_menu(),
            };
            // Opens upwards: rises from below.
            let menu = crate::anim::popup(self.menu_list("panel-menu", entries, cx), "panel-menu-in", 4., exit);
            d.when(exit.is_none(), |d| d.child(deferred(anchored().position(point(px(0.), px(0.))).child(overlay)).with_priority(2))).child(
                div().absolute().top_0().right_0().child(
                    deferred(anchored().anchor(Anchor::BottomRight).offset(point(px(0.), px(-4.))).child(menu))
                        .with_priority(3),
                ),
            )
        })
    }

    /// Context menu of terminal `terminal`.
    pub(super) fn terminal_context_menu(&self, terminal: &Entity<TerminalView>, window: &Window, cx: &Context<Self>) -> Vec<MenuEntry> {
        let selection = terminal.read(cx).has_selection();
        let key = |action: &dyn gpui::Action| self.shortcut(window, action);
        // Its bindings are only in the `Terminal` context, so they are looked up from the terminal side.
        let send_key = window
            .highest_precedence_binding_for_action_in(&super::SendTerminalOutput, &terminal.focus_handle(cx))
            .map(|b| b.keystrokes().iter().map(|k| super::chrome::key_label(k.inner())).collect::<Vec<_>>().join(" "));
        let t = |f: fn(&TerminalView, &mut Context<TerminalView>)| {
            let terminal = terminal.clone();
            move |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| terminal.update(cx, |t, cx| f(t, cx))
        };
        let kill = terminal.clone();
        let mut entries = Vec::new();
        if selection {
            entries.push(item("Copy", None, t(TerminalView::copy)));
        }
        entries.extend([
            item("Paste", None, t(TerminalView::paste)),
            item("Select All", None, t(TerminalView::select_all)),
            None,
            item("Clear Terminal", None, t(TerminalView::clear)),
            None,
            item("New Terminal", key(&NewTerminal), |this, window, cx| this.new_terminal(window, cx)),
            item("Split Terminal", key(&SplitTerminal), |this, window, cx| this.split_terminal(None, window, cx)),
            item("Kill Terminal", None, move |this, window, cx| this.close_terminal(&kill, window, cx)),
            None,
            item(
                if selection { "Send Selection to Claude Code" } else { "Send Output to Claude Code" },
                send_key,
                |this, window, cx| this.send_terminal_output(window, cx),
            ),
        ]);
        entries
    }

    /// Context menu of the Output tab.
    pub(super) fn output_context_menu(&self) -> Vec<MenuEntry> {
        vec![
            item("Copy All", None, |this, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(this.panel.output.join("\n")))
            }),
            None,
            item("Clear Output", None, |this, _, cx| {
                this.panel.output.clear();
                cx.notify();
            }),
        ]
    }

    // ---------- render ----------

    pub(super) fn render_panel(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let inactive = self.color("panelTitle.inactiveForeground");
        let bright = self.color("panelTitle.activeForeground");
        // Card-style tabs: the active tab is level with the panel content, merging with the content below it.
        let tab = |id: &'static str, label: &'static str, which: PanelTab| {
            let active = self.panel.tab == which;
            div()
                .id(id)
                .cursor_pointer()
                .flex()
                .items_center()
                .h(px(28.))
                .px_4()
                .text_size(px(12.))
                .map(|d| match active {
                    true => d
                        .rounded_t(px(7.))
                        .bg(self.color("panel.background"))
                        .text_color(bright)
                        .font_weight(FontWeight::SEMIBOLD),
                    false => d.text_color(inactive).hover(move |s| s.text_color(bright)),
                })
                .child(label)
                // Number of problems on the Problems tab, like the VS Code badge.
                .when(which == PanelTab::Problems && !self.lsp.problems.is_empty(), |d| {
                    d.child(
                        div()
                            .ml(px(6.))
                            .px(px(6.))
                            .rounded_full()
                            .text_size(px(11.))
                            .bg(self.color("badge.background"))
                            .text_color(self.color("badge.foreground"))
                            .child(self.lsp.problems.len().to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| this.show_panel(which, window, cx)))
        };
        let terminal = self.panel.tab == PanelTab::Terminal;
        let problems = self.panel.tab == PanelTab::Problems;
        let sessions = self.panel.terminals().count();
        let list = terminal && sessions > 1;
        let divider = || div().w(px(1.)).h(px(16.)).mx_1().bg(self.hairline());
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(34.))
            .gap(px(2.))
            .when(terminal, |d| {
                // A single session: its shell name in the header (with a list, the name is in the list).
                d.when_some(self.panel.groups.active().filter(|_| !list), |d, t| {
                    let t = t.read(cx);
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1()
                            .mr_1()
                            .text_size(px(12.))
                            .text_color(inactive)
                            .child(icon(t.icon, 13., self.color("icon.foreground")))
                            .child(t.shell_name.clone()),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(self.icon_button(
                            "panel-new-terminal",
                            Icon::Plus,
                            self.hint(window, "New Terminal", &NewTerminal),
                            cx,
                            |this, window, cx| this.new_terminal(window, cx),
                        ))
                        .child(self.render_menu_button(
                            PanelMenu::Profiles,
                            self.icon_button(
                                "panel-terminal-menu",
                                Icon::ChevronDown,
                                "Launch Profile…".into(),
                                cx,
                                |this, _, cx| {
                                    this.panel.menu = Some(PanelMenu::Profiles);
                                    cx.notify();
                                },
                            )
                            .w(px(16.)),
                            window,
                            cx,
                        )),
                )
                .child(self.icon_button("panel-split-terminal", Icon::Split, self.hint(window, "Split Terminal", &SplitTerminal), cx, |this, window, cx| {
                    this.split_terminal(None, window, cx)
                }))
                .child(self.icon_button("panel-kill-terminal", Icon::Trash, self.hint(window, "Kill Terminal", &super::KillTerminal), cx, |this, window, cx| {
                    this.kill_terminal(window, cx)
                }))
                .child(self.render_menu_button(
                    PanelMenu::More,
                    self.icon_button("panel-more", Icon::More, "More Actions…".into(), cx, |this, _, cx| {
                        this.panel.menu = Some(PanelMenu::More);
                        cx.notify();
                    }),
                    window,
                    cx,
                ))
                .child(divider())
            })
            .when(problems, |d| {
                d.child(div().w(px(220.)).flex().child(self.input_box(&self.panel.problems_filter, window, cx)))
                    .child(self.icon_button("panel-problems-collapse", Icon::Collapse, "Collapse All".into(), cx, |this, _, cx| {
                        this.toggle_all_problem_groups(cx)
                    }))
                    .child(divider())
            })
            .child(self.icon_button(
                "panel-maximize",
                if self.panel.maximized { Icon::ScreenNormal } else { Icon::ScreenFull },
                self.hint(
                    window,
                    if self.panel.maximized { "Restore Panel Size" } else { "Maximize Panel Size" },
                    &super::ToggleMaximizedPanel,
                ),
                cx,
                |this, window, cx| this.toggle_maximized_panel(window, cx),
            ))
            .child(self.icon_button(
                "panel-close",
                Icon::X,
                self.hint(window, "Close Panel", &super::TogglePanel),
                cx,
                |this, window, cx| this.hide_panel(window, cx),
            ));
        let header = div()
            .flex()
            .flex_none()
            .items_end()
            .justify_between()
            .h(px(34.))
            .pl_1()
            .pr_2()
            .bg(self.color("editorGroupHeader.tabsBackground"))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_1()
                    .child(tab("panel-problems", "Problems", PanelTab::Problems))
                    .child(tab("panel-output", "Output", PanelTab::Output))
                    .child(tab("panel-debug-console", "Debug Console", PanelTab::DebugConsole))
                    .child(tab("panel-terminal", "Terminal", PanelTab::Terminal)),
            )
            .child(actions);

        let font = SharedString::from(self.settings.primary_font().to_string());
        let font_size = (self.settings.font_size - 1.).max(9.);
        let line_height = (font_size * 1.45).round();
        let group = self.panel.groups.list.get(self.panel.groups.active);
        let body = match (terminal, group) {
            // Sessions in one group side by side, separated by a thin line; the session list on the right.
            (true, Some((views, _))) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(div().flex_1().min_w_0().flex().children(views.iter().enumerate().map(|(i, t)| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .when(i > 0, |d| d.border_l_1().border_color(self.hairline()))
                        .child(t.clone())
                })))
                .when(list, |d| d.child(self.render_terminal_list(cx)))
                .into_any_element(),
            (true, None) => div()
                .flex_1()
                .p_3()
                .text_size(px(12.))
                .text_color(self.color("descriptionForeground"))
                .child("No terminal is running. Click + to open a new terminal.")
                .into_any_element(),
            (false, _) if self.panel.tab == PanelTab::Problems => self.render_problems(cx),
            (false, _) if self.panel.tab == PanelTab::DebugConsole => {
                // `debug.console.fontFamily` / `fontSize`; line height like the other panels.
                let size = self.settings.debug_console_font_size;
                let font = SharedString::from(self.settings.debug_console_font().to_string());
                self.render_debug_console(font, size, (size * 1.45).round(), window, cx)
            }
            (false, _) => self.render_output(font.clone(), font_size, line_height, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.color("panel.background"))
            .child(header)
            .child(body)
    }

    /// Session list on the right of the panel (if more than one). Members of a split group are marked with
    /// ┌ ├ └ lines; split and kill buttons show on the active row and on hover.
    fn render_terminal_list(&self, cx: &Context<Self>) -> impl IntoElement {
        let hover = self.color("list.hoverBackground");
        let muted = self.color("descriptionForeground");
        let groups = &self.panel.groups;
        let rows = groups.list.iter().enumerate().flat_map(|(g, (views, current))| {
            views.iter().enumerate().map(move |(i, view)| (i, views.len(), g == groups.active && i == *current, view))
        });
        div()
            .id("terminal-list")
            .flex_none()
            .w(px(200.))
            .h_full()
            .p_1()
            .flex()
            .flex_col()
            .gap(px(1.))
            .overflow_y_scroll()
            .border_l_1()
            .border_color(self.hairline())
            .children(rows.enumerate().map(|(n, (i, len, active, view))| {
                let t = view.read(cx);
                let row_group = SharedString::from(format!("terminal-row-{n}"));
                let tree = match (len, i) {
                    (1, _) => None,
                    (_, 0) => Some("┌"),
                    _ if i + 1 == len => Some("└"),
                    _ => Some("├"),
                };
                let (split_view, kill_view, focus_view, middle_view) = (view.clone(), view.clone(), view.clone(), view.clone());
                let button = |id: &'static str, glyph: Icon, tip: &str, run: MenuRun| {
                    self.icon_button((id, n), glyph, tip.to_string().into(), cx, move |this, window, cx| {
                        cx.stop_propagation();
                        run(this, window, cx)
                    })
                    .size(px(20.))
                };
                div()
                    .id(("terminal-row", n))
                    .group(row_group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .h(px(24.))
                    .pl_1()
                    .rounded(px(4.))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .map(|d| match active {
                        true => d
                            .bg(self.color("list.activeSelectionBackground"))
                            .border_color(self.color("focusBorder"))
                            .text_color(self.color("panelTitle.activeForeground")),
                        false => d
                            .border_color(gpui::transparent_black())
                            .text_color(self.color("panelTitle.inactiveForeground"))
                            .hover(move |s| s.bg(hover)),
                    })
                    .when_some(tree, |d, tree| d.child(div().w(px(10.)).text_color(muted).child(tree)))
                    .child(icon(t.icon, 13., self.color("icon.foreground")))
                    .child(div().flex_1().min_w_0().truncate().child(t.shell_name.clone()))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .when(!active, |d| d.opacity(0.).group_hover(row_group, |s| s.opacity(1.)))
                            .child(button(
                                "terminal-row-split",
                                Icon::Split,
                                "Split Terminal",
                                Box::new(move |this, window, cx| {
                                    this.panel.groups.focus(&split_view);
                                    this.split_terminal(None, window, cx)
                                }),
                            ))
                            .child(button(
                                "terminal-row-kill",
                                Icon::Trash,
                                "Kill Terminal",
                                Box::new(move |this, window, cx| this.close_terminal(&kill_view, window, cx)),
                            )),
                    )
                    .tooltip(self.tooltip(t.title.clone().into()))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate_terminal(&focus_view, window, cx)))
                    // Middle click closes a session, like an editor tab.
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| this.close_terminal(&middle_view, window, cx)),
                    )
            }))
    }

    pub(super) fn line_list(
        &self,
        id: &'static str,
        count: usize,
        line_height: f32,
        cx: &Context<Self>,
        line: fn(&Self, usize) -> (&str, &'static str),
    ) -> UniformList {
        uniform_list(
            id,
            count,
            cx.processor(move |this, range: Range<usize>, _, _| {
                range
                    .map(|i| {
                        let (text, color) = line(this, i);
                        div()
                            .h(px(line_height))
                            .px_3()
                            .whitespace_nowrap()
                            .text_color(this.color(color))
                            .child(SharedString::from(text.to_string()))
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
    }

    fn render_output(&self, font: SharedString, font_size: f32, line_height: f32, cx: &Context<Self>) -> AnyElement {
        if self.panel.output.is_empty() {
            return div()
                .flex_1()
                .px_3()
                .text_size(px(12.))
                .text_color(self.color("descriptionForeground"))
                .child("No messages yet. File read/write errors and other warnings are logged here.")
                .into_any_element();
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .font_family(font)
            .text_size(px(font_size))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| this.open_context_menu(Target::Output, e.position, cx)),
            )
            .child(self.line_list("output-lines", self.panel.output.len(), line_height, cx, |this, i| {
                (this.panel.output[i].as_str(), "terminal.foreground")
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_add_split_focus_remove() {
        let mut g = Groups::new();
        g.add(1, false);
        g.add(2, true); // split in group 1
        g.add(3, false); // new group
        assert_eq!(g.list, [(vec![1, 2], 1), (vec![3], 0)]);
        assert_eq!(g.active(), Some(&3));
        g.focus(&1);
        assert_eq!((g.active, g.active()), (0, Some(&1)));
        g.add(4, true);
        assert_eq!(g.list[0], (vec![1, 4, 2], 1), "split inserted next to the active session");
        assert!(g.remove(&4));
        assert_eq!(g.active(), Some(&2), "the next session becomes active");
        g.remove(&1);
        g.remove(&2);
        assert_eq!((g.list.len(), g.active()), (1, Some(&3)), "empty group removed");
        assert!(!g.remove(&9));
        g.remove(&3);
        assert!(g.is_empty() && g.active().is_none());
    }

    #[test]
    fn default_profile_prefers_setting_then_os_shell() {
        let p = |name: &str, program: &str| ShellProfile { name: name.into(), program: program.into(), args: Vec::new() };
        let list = [p("PowerShell", "pwsh.exe"), p("Git Bash", "bash.exe")];
        assert_eq!(default_profile(&list, Some("git bash"), "pwsh.exe").name, "Git Bash");
        assert_eq!(default_profile(&list, Some("nonexistent"), "pwsh.exe").name, "PowerShell");
        assert_eq!(default_profile(&list, None, "/bin/zsh").program, "/bin/zsh", "OS shell outside the list");
    }

    #[test]
    fn append_continues_last_line_and_caps() {
        let mut lines = Vec::new();
        append(&mut lines, "a", 3);
        append(&mut lines, "b\nc\n", 3);
        assert_eq!(lines, ["ab", "c", ""]);
        append(&mut lines, "d\ne", 3);
        assert_eq!(lines, ["c", "d", "e"], "oldest lines dropped");
    }
}
