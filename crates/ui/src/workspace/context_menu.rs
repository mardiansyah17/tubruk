//! Right-click menus for every place in the workspace: editor (text and gutter), inputs, tabs,
//! breadcrumbs, explorer, source control, problems, search results, terminal, output, debug,
//! extensions, Claude Code sessions, call/type hierarchy, activity bar, and status bar. One menu is open at a time; only its target and position are stored,
//! the menu contents are rebuilt on every render (latest shortcuts and state) by the module owning the target.

use std::path::{Path, PathBuf};

use gpui::{AnyElement, ClipboardItem, Context, Entity, MouseButton, Pixels, Point, Window, anchored, deferred, div, point, prelude::*, px};

use super::chrome::{MenuEntry, item};
use super::{Item, Workspace, problems::Problem};
use crate::terminal_view::TerminalView;
use crate::{EditorView, MenuItem, anim};

/// What was right-clicked.
#[derive(Clone)]
pub(super) enum Target {
    /// Text of a document editor.
    Editor(Entity<EditorView>),
    /// Input (find bar, search, commit message, filter, picker, Settings, Claude Code composer,
    /// peek preview).
    Input,
    /// Editor gutter at this line (0-based).
    Gutter(Entity<EditorView>, usize),
    /// Tab in a pane.
    Tab(usize, Item),
    /// Editor breadcrumb in this pane, with its file path (empty for new documents).
    Breadcrumbs(usize, Option<PathBuf>),
    /// Explorer row (absolute path), or the empty area below it (`None`).
    Explorer(Option<PathBuf>),
    /// Source Control group header.
    ScmGroup(super::scm::Group),
    /// File in Source Control: repo-relative path, staged side or not.
    ScmFile(PathBuf, bool),
    /// Git change bar in the editor gutter, this line (0-based).
    GitHunk(Entity<EditorView>, usize),
    /// Repo in the Source Control Repositories section (root).
    ScmRepo(PathBuf),
    /// Commit in the graph: hash and message.
    Commit(String, String),
    Problem(Problem),
    /// File header in Problems (absolute path).
    ProblemFile(PathBuf),
    /// Project search result row (list row index).
    SearchResult(usize),
    Terminal(Entity<TerminalView>),
    Output,
    /// Breakpoint in a file (absolute path) and line (0-based).
    Breakpoint(PathBuf, usize),
    /// Debug variable: name and value.
    Variable(String, String),
    CallStack,
    Extension(extension::Extension),
    /// Session in the Claude Code / Codex "Sessions" list.
    ClaudeSession(crate::agent_view::Agent, String),
    /// Call/type hierarchy tree node (row index).
    Hierarchy(usize),
    ActivityBar,
    StatusBar,
}

#[derive(Clone)]
pub(super) struct ContextMenu {
    target: Target,
    position: Point<Pixels>,
}

/// Document editor, similar to VS Code's context menu. `Format Selection` and `Add to Claude Code`
/// are inserted depending on state (see [`Workspace::editor_menu`]).
const EDITOR_NAVIGATION: &[MenuItem] = &[
    Some(("Go to Definition", "editor.action.revealDefinition")),
    Some(("Go to Declaration", "editor.action.revealDeclaration")),
    Some(("Go to Type Definition", "editor.action.goToTypeDefinition")),
    Some(("Go to Implementations", "editor.action.goToImplementation")),
    Some(("Go to References", "editor.action.goToReferences")),
    None,
    Some(("Show Call Hierarchy", "editor.showCallHierarchy")),
    Some(("Show Type Hierarchy", "editor.showTypeHierarchy")),
    None,
    Some(("Rename Symbol", "editor.action.rename")),
    Some(("Format Document", "editor.action.formatDocument")),
];
const FORMAT_SELECTION: MenuItem = Some(("Format Selection", "editor.action.formatSelection"));
const EDITOR_EDIT: &[MenuItem] = &[
    Some(("Quick Fix…", "editor.action.quickFix")),
    None,
    Some(("Cut", "editor.action.clipboardCutAction")),
    Some(("Copy", "editor.action.clipboardCopyAction")),
    Some(("Paste", "editor.action.clipboardPasteAction")),
    None,
];
const ADD_TO_CLAUDE: MenuItem = Some(("Add to Claude Code", "claude-vscode.insertAtMention"));
const COMMAND_PALETTE: MenuItem = Some(("Command Palette…", "workbench.action.showCommands"));
/// Single-line input.
const INPUT: &[MenuItem] = &[
    Some(("Undo", "undo")),
    Some(("Redo", "redo")),
    None,
    Some(("Cut", "editor.action.clipboardCutAction")),
    Some(("Copy", "editor.action.clipboardCopyAction")),
    Some(("Paste", "editor.action.clipboardPasteAction")),
    None,
    Some(("Select All", "editor.action.selectAll")),
];

/// Item copying `text` to the clipboard.
pub(super) fn copy_item(label: &str, text: String) -> MenuEntry {
    item(label.to_string(), None, move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
}

/// Reveal in File Explorer/Finder: `path` selected in the OS file manager.
pub(super) fn reveal_in_os_item(path: &Path) -> MenuEntry {
    let p = path.to_path_buf();
    item(format!("Reveal in {}", platform::FILE_MANAGER), None, move |this, _, cx| {
        if let Err(e) = platform::reveal_in_file_manager(&p) {
            this.show_message(format!("Failed to reveal {}: {e}", p.display()), cx);
        }
    })
}

impl Workspace {
    /// Open the context menu for `target` at `position` (window coordinates); other menus are closed.
    pub(super) fn open_context_menu(&mut self, target: Target, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu = None;
        self.panel.menu = None;
        self.context_menu = Some(ContextMenu { target, position });
        cx.notify();
    }

    /// Copy Path, Copy Relative Path (relative to the project folder).
    pub(super) fn path_items(&self, path: &Path) -> Vec<MenuEntry> {
        let root = self.project.as_ref().map(|p| p.root.as_path());
        let relative = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
        let mut entries = vec![copy_item("Copy Path", path.display().to_string())];
        // The project folder itself has no relative path.
        if !relative.as_os_str().is_empty() {
            entries.push(copy_item("Copy Relative Path", relative.display().to_string()));
        }
        entries
    }

    /// Reveal in Explorer View (if inside the project), Reveal in File Explorer.
    pub(super) fn reveal_items(&self, path: &Path) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        if self.project.as_ref().is_some_and(|p| path.starts_with(&p.root)) {
            let p = path.to_path_buf();
            entries.push(item("Reveal in Explorer View", None, move |this, _, cx| this.reveal_in_explorer(&p, cx)));
        }
        entries.push(reveal_in_os_item(path));
        entries
    }

    fn editor_menu(&self, view: &Entity<EditorView>, window: &Window, cx: &Context<Self>) -> Vec<MenuEntry> {
        let v = view.read(cx);
        let has_selection = v.editor.selections().iter().any(|s| !s.is_empty());
        let mut items: Vec<MenuItem> = EDITOR_NAVIGATION.to_vec();
        items.extend(has_selection.then_some(FORMAT_SELECTION));
        items.extend_from_slice(EDITOR_EDIT);
        items.extend(v.editor.path().is_some().then_some(ADD_TO_CLAUDE));
        items.push(COMMAND_PALETTE);
        self.command_entries(&items, window)
    }

    fn context_entries(&self, target: &Target, window: &Window, cx: &Context<Self>) -> Vec<MenuEntry> {
        match target {
            Target::Editor(view) => self.editor_menu(view, window, cx),
            Target::Input => self.command_entries(INPUT, window),
            Target::Gutter(view, line) => {
                let mut entries = self.gutter_menu(view, *line, window, cx);
                let hunk = self.hunk_menu(view, *line, window, cx);
                if !hunk.is_empty() {
                    entries.push(None);
                    entries.extend(hunk);
                }
                entries
            }
            Target::GitHunk(view, line) => self.hunk_menu(view, *line, window, cx),
            Target::Tab(pane, item) => self.tab_menu(*pane, item, window, cx),
            Target::Explorer(path) => self.explorer_menu(path.clone()),
            Target::ScmGroup(group) => self.scm_group_menu(*group),
            Target::ScmFile(path, staged) => self.scm_file_menu(path, *staged),
            Target::ScmRepo(root) => self.scm_repo_menu(root),
            Target::Commit(hash, message) => {
                let mut entries = self.commit_menu(hash);
                entries.extend([None, copy_item("Copy Commit Hash", hash.clone()), copy_item("Copy Commit Message", message.clone())]);
                entries
            }
            Target::Problem(p) => self.problem_menu(p),
            Target::ProblemFile(path) => self.problem_file_menu(path),
            Target::SearchResult(row) => self.search_result_menu(*row),
            Target::Terminal(terminal) => self.terminal_context_menu(terminal, window, cx),
            Target::Output => self.output_context_menu(),
            Target::Breakpoint(path, line) => self.breakpoint_menu(path, *line),
            Target::Variable(name, value) => {
                vec![copy_item("Copy Value", value.clone()), copy_item("Copy as Expression", name.clone())]
            }
            Target::CallStack => vec![item("Copy Call Stack", None, |this, _, cx| {
                let text = this.call_stack_text();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            })],
            Target::Extension(ext) => self.extension_menu(ext),
            Target::ClaudeSession(agent, id) => self.session_menu(*agent, id),
            Target::Hierarchy(i) => self.hierarchy_menu(*i),
            Target::Breadcrumbs(pane, path) => self.breadcrumb_menu(*pane, path.as_deref()),
            Target::ActivityBar => {
                let (label, side) = if self.settings.sidebar_right() { ("Move Primary Side Bar Left", "left") } else { ("Move Primary Side Bar Right", "right") };
                vec![
                    item(label, None, move |this, _, cx| this.save_setting("workbench.sideBar.location", side, cx)),
                    item("Hide Activity Bar", None, |this, _, cx| this.save_setting("workbench.activityBar.location", "hidden", cx)),
                ]
            }
            Target::StatusBar => {
                vec![item("Hide Status Bar", None, |this, _, cx| this.update_setting("workbench.statusBar.visible", false.into(), cx))]
            }
        }
    }

    /// Breadcrumb: file path, symbols, and hide breadcrumbs.
    fn breadcrumb_menu(&self, pane: usize, path: Option<&Path>) -> Vec<MenuEntry> {
        let mut entries = vec![item("Go to Symbol in Editor…", None, move |this, window, cx| {
            // The pane may have been closed while the menu was open.
            if this.panes.iter().any(|p| p.id == pane) {
                this.active = pane;
                this.go_to_symbol(&super::GoToSymbol, window, cx);
            }
        })];
        if let Some(path) = path {
            entries.push(None);
            entries.extend(self.path_items(path));
            entries.push(None);
            entries.extend(self.reveal_items(path));
        }
        entries.push(None);
        entries.push(item("Hide Breadcrumbs", None, |this, _, cx| this.update_setting("breadcrumbs.enabled", false.into(), cx)));
        entries
    }

    /// The open context menu (or the one just closed, while fading out). A click anywhere
    /// outside it, left or right, closes it.
    pub(super) fn render_context_menu(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let (menu, exit) = match &self.context_menu {
            Some(menu) => (menu, None),
            None => {
                let (menu, t) = self.context_menu_fade.exiting(cx.reduce_motion(), window)?;
                (menu, Some(t))
            }
        };
        let entries = self.context_entries(&menu.target, window, cx);
        if entries.is_empty() {
            return None;
        }
        let close = |this: &mut Self, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut Context<Self>| {
            this.context_menu = None;
            cx.notify();
        };
        let viewport = window.viewport_size();
        let overlay = div()
            .w(viewport.width)
            .h(viewport.height)
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(close))
            .on_mouse_down(MouseButton::Right, cx.listener(close));
        let list = anim::popup(self.menu_list("context-menu", entries, cx), "context-menu-in", -4., exit);
        Some(
            div()
                .when(exit.is_none(), |d| d.child(deferred(anchored().position(point(px(0.), px(0.))).child(overlay)).with_priority(4)))
                .child(deferred(anchored().position(menu.position).snap_to_window().child(list)).with_priority(5))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_commands_are_known() {
        let all = EDITOR_NAVIGATION.iter().chain(EDITOR_EDIT).chain(INPUT).chain([&FORMAT_SELECTION, &ADD_TO_CLAUDE, &COMMAND_PALETTE]);
        for (label, command) in all.flatten() {
            assert!(crate::command_action(command).is_some(), "{label} → {command} is not in COMMANDS");
        }
    }
}
