//! Extensions in the workspace (crate `extension`): loads extensions from `<config>/extensions`, contributed
//! themes and language servers, contributed commands in the command palette (WASM modules
//! run on a background thread), and the Extensions view (enable/disable, uninstall, install from
//! folder, reload).

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use editor::Editor;
use extension::{Action, Extension, Runtime};
use gpui::{
    AnyElement, Context, FontWeight, PathPromptOptions, PromptLevel, SharedString, WeakEntity, Window, div, prelude::*,
    px,
};
use settings::LanguageServer;
use theme::Theme;

use super::Workspace;
use super::chrome::{MenuEntry, item};
use super::context_menu::{Target, copy_item, reveal_in_os_item};
use super::sidebar::SidebarView;
use crate::EditorView;
use crate::icons::{Icon, icon};

/// ponytail: the Extensions view shows "Coming soon" and has no header buttons until extensions
/// ship; set to `true` to bring back the installed list, Install from Folder, and Reload.
const EXTENSIONS_AVAILABLE: bool = false;

/// Installed extensions along with their loaded contributions.
pub struct Extensions {
    /// `<config>/extensions`; `None` if the config folder is unknown.
    dir: Option<PathBuf>,
    list: Vec<Extension>,
    /// Folders or themes that failed to load, ready to display.
    errors: Vec<String>,
    /// Ids of disabled extensions (`extensions.disabled`).
    disabled: Vec<String>,
    /// Themes from enabled extensions: (extension name, theme).
    themes: Vec<(String, Theme)>,
    /// Created when the first extension command runs; dropped when extensions are reloaded
    /// so modules changed on disk are recompiled.
    runtime: Option<Arc<Runtime>>,
    /// Collapsed view sections: Installed, Failed to load.
    collapsed: [bool; 2],
}

impl Extensions {
    /// Load all extensions in `dir` (usually `<config>/extensions`); those whose id is in
    /// `disabled` stay registered, but their contributions are not used.
    pub fn load(dir: Option<PathBuf>, disabled: &[String]) -> Self {
        let mut this = Self {
            dir,
            list: Vec::new(),
            errors: Vec::new(),
            disabled: disabled.to_vec(),
            themes: Vec::new(),
            runtime: None,
            collapsed: [false; 2],
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        let found = self.dir.as_deref().map(extension::discover).unwrap_or_default();
        self.list = found.extensions;
        self.errors = found.errors.iter().map(|(path, e)| format!("{}: {e:#}", path.display())).collect();
        self.runtime = None;
        self.themes.clear();
        for ext in self.list.iter().filter(|e| !self.disabled.iter().any(|d| d == e.id())) {
            for theme in ext.themes() {
                match theme {
                    Ok(theme) => self.themes.push((ext.manifest.name.clone(), theme)),
                    Err(e) => self.errors.push(format!("{}: {e:#}", ext.manifest.name)),
                }
            }
        }
    }

    /// Messages for extensions or themes that failed to load.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Contributed theme named `name` (case-insensitive).
    pub fn theme(&self, name: &str) -> Option<Theme> {
        self.themes.iter().find(|(_, t)| t.name.eq_ignore_ascii_case(name)).map(|(_, t)| t.clone())
    }

    /// Theme for `workbench.colorTheme` = `name`: a built-in theme or an extension contribution. Without
    /// a name (or with an unknown name) `theme.json` in the config folder is used (custom theme in VS Code
    /// format), or the built-in dark theme. Problems encountered are added to `problems`.
    pub fn color_theme(&self, name: Option<&str>, problems: &mut Vec<String>) -> Theme {
        let named = name.and_then(|name| {
            let theme = Theme::named(name).or_else(|| self.theme(name));
            if theme.is_none() {
                problems.push(format!("Unknown theme \"{name}\""));
            }
            theme
        });
        let theme_path = platform::config_dir().unwrap_or_default().join("theme.json");
        named.unwrap_or_else(|| {
            if !theme_path.exists() {
                return Theme::default_dark();
            }
            Theme::load(&theme_path).unwrap_or_else(|e| {
                problems.push(format!("{e:#}"));
                Theme::default_dark()
            })
        })
    }

    fn is_enabled(&self, id: &str) -> bool {
        !self.disabled.iter().any(|d| d == id)
    }

    fn enabled(&self) -> impl Iterator<Item = &Extension> {
        self.list.iter().filter(|e| self.is_enabled(e.id()))
    }

    /// Language servers of enabled extensions (for `Settings::extension_lsp_servers`; user entries in
    /// `lsp.servers` still take precedence via `Settings::language_server_for`). Two extensions
    /// with the same server name: the first one wins.
    fn lsp_servers(&self) -> BTreeMap<String, LanguageServer> {
        let mut out = BTreeMap::new();
        for ext in self.enabled() {
            for (name, server) in ext.language_servers() {
                out.entry(name).or_insert(server);
            }
        }
        out
    }

    /// Commands of enabled extensions: (extension id, command, palette title "<Name>: <title>").
    pub(super) fn commands(&self) -> Vec<(String, String, String)> {
        self.enabled()
            .flat_map(|ext| {
                ext.manifest.contributes.commands.iter().map(move |c| {
                    (ext.id().to_string(), c.command.clone(), format!("{}: {}", ext.manifest.name, c.title))
                })
            })
            .collect()
    }

    /// Contributed themes for the theme picker: (extension name, theme).
    pub(super) fn themes(&self) -> &[(String, Theme)] {
        &self.themes
    }

    fn runtime(&mut self) -> Result<Arc<Runtime>> {
        if self.runtime.is_none() {
            self.runtime = Some(Arc::new(Runtime::new()?));
        }
        Ok(self.runtime.clone().expect("just filled"))
    }

    /// Mark `id` enabled/disabled; returns the new list of disabled ids.
    fn set_enabled(&mut self, id: &str, enabled: bool) -> Vec<String> {
        self.disabled.retain(|d| d != id);
        if !enabled {
            self.disabled.push(id.to_string());
        }
        self.disabled.clone()
    }
}

/// Command context from the active editor (if any).
fn command_context(command: &str, editor: Option<&Editor>, workspace: Option<PathBuf>) -> extension::Context {
    let mut ctx = extension::Context { command: command.to_string(), workspace, ..Default::default() };
    let Some(editor) = editor else { return ctx };
    let selection = editor.primary();
    let range = selection.range();
    let buffer = editor.buffer();
    let (line, column) = buffer.offset_to_point(selection.head);
    ctx.path = editor.path();
    ctx.language_id = ctx.path.as_deref().map(lsp::language_id);
    ctx.selection = buffer.slice(range.start, range.end);
    // Char count <= byte count: documents that are clearly too large are not copied at all.
    ctx.text = (buffer.len_chars() <= extension::MAX_CONTEXT_TEXT).then(|| buffer.rope().to_string());
    ctx.cursor = extension::Cursor { line, column };
    ctx
}

/// Merge edit actions into one replacement (one undo step): `replaceSelection` replaces the
/// primary selection, `insertText` inserts at the cursor; their texts are joined in action order.
// ponytail: all edits land on the primary selection. Edits at other positions or per cursor (multi-cursor)
// need new actions in the extension ABI.
fn combined_edit(actions: &[Action], selection: Range<usize>, head: usize) -> Option<(Range<usize>, String)> {
    let mut replace = false;
    let mut text: Option<String> = None;
    for action in actions {
        match action {
            Action::ReplaceSelection { text: t } => {
                replace = true;
                text.get_or_insert_default().push_str(t);
            }
            Action::InsertText { text: t } => text.get_or_insert_default().push_str(t),
            Action::ShowMessage { .. } | Action::OpenFile { .. } => {}
        }
    }
    Some((if replace { selection } else { head..head }, text?))
}

/// Copy the extension folder `src` to `dir/<id>`, replacing the old version. The manifest is validated first.
/// Contents are copied to a temporary folder first, so the old version stays intact if copying fails.
fn install(src: &Path, dir: &Path) -> Result<Extension> {
    let ext = Extension::load(src)?;
    std::fs::create_dir_all(dir)?;
    let src_real = src.canonicalize()?;
    let dir_real = dir.canonicalize()?;
    let dest = dir_real.join(ext.id());
    // The real path on disk: on NTFS the installed folder may differ in case from the id.
    let dest_real = dest.canonicalize().ok();
    if dest_real.as_ref() == Some(&src_real) {
        return Ok(ext);
    }
    if dest.starts_with(&src_real) {
        bail!("Folder {} contains the editor's extensions folder; select the extension folder itself", src.display());
    }
    if let Some(real) = &dest_real
        && src_real.starts_with(real)
    {
        bail!(
            "Folder {} is inside the installed extension {}; move it out of that folder first",
            src.display(),
            real.display()
        );
    }
    let tmp = dir_real.join(format!(".{}.tmp", ext.id()));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    if let Err(e) = copy_dir(&src_real, &tmp) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e.into());
    }
    if let Some(real) = &dest_real {
        std::fs::remove_dir_all(real)?;
    }
    std::fs::rename(&tmp, &dest)?;
    Extension::load(&dest)
}

/// Copy folder contents recursively. Symlinks are skipped because they can point outside the folder.
// ponytail: copies all folder contents, including `target/` or `.git` if present; add
// ignore patterns if extensions start being built inside their own folder.
fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// Edit target editor: view, document version when the context was created, primary selection, and cursor.
type EditTarget = (WeakEntity<EditorView>, u64, Range<usize>, usize);

impl Workspace {
    /// Install the initial extension list along with their contributed language servers.
    pub(super) fn init_extensions(&mut self, extensions: Extensions) {
        for e in extensions.errors() {
            self.panel.log(&format!("Extensions: {e}"));
        }
        self.settings.extension_lsp_servers = extensions.lsp_servers();
        self.extensions = extensions;
    }

    pub(super) fn show_extensions(&mut self, cx: &mut Context<Self>) {
        self.show_sidebar(SidebarView::Extensions, cx);
    }

    /// Reread the extensions folder, then apply its contributions (language servers restarted if
    /// their configuration changed).
    pub(super) fn reload_extensions(&mut self, cx: &mut Context<Self>) {
        self.extensions.reload();
        let errors = self.extensions.errors().to_vec();
        for e in &errors {
            self.panel.log(&format!("Extensions: {e}"));
        }
        let servers = self.extensions.lsp_servers();
        if servers != self.settings.extension_lsp_servers {
            self.settings.extension_lsp_servers = servers;
            self.restart_language_servers(cx);
        }
        let active = self.extensions.enabled().count();
        let message = match errors.len() {
            0 => format!("Extensions reloaded: {active} enabled"),
            n => format!("Extensions reloaded: {active} enabled, {n} failed to load (see Output)"),
        };
        self.show_message(message, cx);
    }

    fn set_extension_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        let disabled = self.extensions.set_enabled(id, enabled);
        self.settings.disabled_extensions = disabled.clone();
        self.edit_settings("extensions.disabled", |text| settings::set_string_list(text, "extensions.disabled", &disabled), cx);
        self.reload_extensions(cx);
    }

    fn uninstall_extension(&mut self, ext: Extension, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!("Uninstall extension {}?", ext.manifest.name);
        let detail = format!("The folder {} will be deleted.", ext.dir.display());
        let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &["Uninstall", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let removed = std::fs::remove_dir_all(&ext.dir);
            this.update(cx, |this, cx| {
                this.reload_extensions(cx);
                match removed {
                    Ok(()) => this.show_message(format!("Extension {} uninstalled", ext.manifest.name), cx),
                    Err(e) => this.show_message(format!("Failed to delete {}: {e}", ext.dir.display()), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Pick an extension folder, validate its manifest, then copy it to the extensions folder.
    pub(super) fn install_extension_from_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.extensions.dir.clone() else {
            return self.show_message("Config folder not found; extensions cannot be installed".into(), cx);
        };
        let prompt = Some("Install Extension".into());
        let paths = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else { return };
            let Some(src) = paths.pop() else { return };
            let ext = match Extension::load(&src) {
                Ok(ext) => ext,
                Err(e) => {
                    this.update(cx, |this, cx| this.show_message(format!("Not a valid extension: {e:#}"), cx)).ok();
                    return;
                }
            };
            let dest = dir.join(ext.id());
            let same = dest.canonicalize().ok() == src.canonicalize().ok();
            if dest.exists() && !same {
                let message = format!("Extension {} is already installed. Replace it?", ext.manifest.name);
                let Ok(answer) = this.update_in(cx, |_, window, cx| {
                    window.prompt(PromptLevel::Warning, &message, None, &["Replace", "Cancel"], cx)
                }) else {
                    return;
                };
                if answer.await != Ok(0) {
                    return;
                }
            }
            let result = cx.background_executor().spawn(async move { install(&src, &dir) }).await;
            this.update(cx, |this, cx| {
                this.reload_extensions(cx);
                match result {
                    Ok(ext) => {
                        let m = &ext.manifest;
                        this.show_message(format!("Extension {} {} installed", m.name, m.version), cx)
                    }
                    Err(e) => this.show_message(format!("Failed to install extension: {e:#}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Run an extension command with the active editor's context on a background thread, then apply
    /// its actions.
    pub(super) fn run_extension_command(&mut self, id: &str, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ext) = self.extensions.enabled().find(|e| e.id() == id).cloned() else {
            return self.show_message(format!("Extension `{id}` is not installed or is disabled"), cx);
        };
        let runtime = match self.extensions.runtime() {
            Ok(runtime) => runtime,
            Err(e) => return self.show_message(format!("{e:#}"), cx),
        };
        let workspace = self.project.as_ref().map(|p| p.root.clone());
        let view = self.active_view();
        let editor = view.as_ref().map(|v| &v.read(cx).editor);
        let ctx = command_context(command, editor, workspace);
        let target: Option<EditTarget> = view.as_ref().map(|v| {
            let e = &v.read(cx).editor;
            let s = e.primary();
            (v.downgrade(), e.version(), s.range(), s.head)
        });
        let name = ext.manifest.name.clone();
        let task = cx.background_executor().spawn(async move { runtime.run(&ext, &ctx) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| this.finish_extension_command(&name, target, result, window, cx)).ok();
        })
        .detach();
    }

    fn finish_extension_command(
        &mut self,
        name: &str,
        target: Option<EditTarget>,
        result: Result<Vec<Action>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = match result {
            Ok(actions) => actions,
            Err(e) => return self.show_message(format!("{name}: {e:#}"), cx),
        };
        let mut messages = Vec::new();
        if let Some((view, version, selection, head)) = target.clone()
            && let Some(edit) = combined_edit(&actions, selection, head)
        {
            match view.upgrade().filter(|v| v.read(cx).editor.version() == version) {
                Some(view) => view.update(cx, |v, cx| v.replace_ranges(vec![edit], cx)),
                None => messages.push("document changed or was closed while the command was running; edit not applied".into()),
            }
        } else if target.is_none() && combined_edit(&actions, 0..0, 0).is_some() {
            messages.push("no active editor; edit not applied".into());
        }
        for action in actions {
            match action {
                Action::OpenFile { path } => self.open_path(path, window, cx),
                Action::ShowMessage { message } => messages.push(message),
                Action::ReplaceSelection { .. } | Action::InsertText { .. } => {}
            }
        }
        // After `open_path`, because opening a tab clears the status bar message.
        if !messages.is_empty() {
            self.show_message(format!("{name}: {}", messages.join(" | ")), cx);
        }
    }

    // ---------- render ----------

    /// Sidebar header buttons for the Extensions view.
    pub(super) fn extensions_actions(&self, cx: &Context<Self>) -> Vec<gpui::Stateful<gpui::Div>> {
        if !EXTENSIONS_AVAILABLE {
            return Vec::new();
        }
        vec![
            self.icon_button("ext-install", Icon::FolderOpen, "Install from Folder…".into(), cx, |this, window, cx| {
                this.install_extension_from_folder(window, cx)
            }),
            self.icon_button("ext-reload", Icon::Refresh, "Reload Extensions".into(), cx, |this, _, cx| {
                this.reload_extensions(cx)
            }),
        ]
    }

    fn extensions_section(&self, i: usize, title: &'static str, count: usize, body: impl FnOnce() -> AnyElement, cx: &Context<Self>) -> gpui::Div {
        let open = !self.extensions.collapsed[i];
        let header = div()
            .id(("ext-section", i))
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(self.sidebar_row()))
            .pl_1()
            .pr_2()
            .cursor_pointer()
            .font_weight(FontWeight::BOLD)
            .text_size(px(11.))
            .child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 14., self.color("icon.foreground")))
            .child(div().flex_1().child(title))
            .child(self.badge(count.to_string()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.extensions.collapsed[i] = !this.extensions.collapsed[i];
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .map(|d| if open { d.flex_1() } else { d.flex_none() })
            .when(i > 0, |d| d.border_t_1().border_color(self.hairline()))
            .child(header)
            .when(open, |d| d.child(div().id(("ext-section-body", i)).flex_1().min_h_0().overflow_y_scroll().child(body())))
    }

    fn badge(&self, text: String) -> gpui::Div {
        div()
            .flex_none()
            .px(px(6.))
            .rounded_full()
            .text_size(px(11.))
            .font_weight(FontWeight::NORMAL)
            .bg(self.color("badge.background"))
            .text_color(self.color("badge.foreground"))
            .child(text)
    }

    /// Small bordered text button in an extension row.
    fn text_button(&self, id: impl Into<gpui::ElementId>, label: &'static str, cx: &Context<Self>, on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> AnyElement {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex_none()
            .h(px(20.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(self.color("widget.border"))
            .text_size(px(11.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on_click(this, window, cx);
            }))
            .into_any_element()
    }

    /// Context menu of an installed extension.
    pub(super) fn extension_menu(&self, ext: &Extension) -> Vec<MenuEntry> {
        let enabled = self.extensions.is_enabled(ext.id());
        let (id, uninstall) = (ext.id().to_string(), ext.clone());
        let manifest = ext.dir.join(extension::MANIFEST_FILE);
        vec![
            item(if enabled { "Disable" } else { "Enable" }, None, move |this, _, cx| this.set_extension_enabled(&id, !enabled, cx)),
            item("Uninstall", None, move |this, window, cx| this.uninstall_extension(uninstall.clone(), window, cx)),
            None,
            item("Open Manifest", None, move |this, window, cx| this.open_path(manifest.clone(), window, cx)),
            reveal_in_os_item(&ext.dir),
            None,
            copy_item("Copy Extension ID", ext.id().to_string()),
        ]
    }

    fn render_extension_row(&self, i: usize, ext: &Extension, cx: &Context<Self>) -> AnyElement {
        let muted = self.color("descriptionForeground");
        let m = &ext.manifest;
        let enabled = self.extensions.is_enabled(ext.id());
        let c = &m.contributes;
        let count = |n: usize, label: &str| (n > 0).then(|| super::sidebar::plural(n, label));
        let summary = [count(c.commands.len(), "command"), count(c.themes.len(), "theme"), count(c.language_servers.len(), "language server")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let summary = if summary.is_empty() { "No contributions".to_string() } else { summary };
        let id = ext.id().to_string();
        let toggle = self.text_button(("ext-toggle", i), if enabled { "Disable" } else { "Enable" }, cx, move |this, _, cx| {
            this.set_extension_enabled(&id, !enabled, cx)
        });
        let uninstall_ext = ext.clone();
        let uninstall = self.row_button(("ext-uninstall", i), Icon::Trash, "Uninstall", cx, move |this, window, cx| {
            this.uninstall_extension(uninstall_ext.clone(), window, cx)
        });
        let manifest = ext.dir.join(extension::MANIFEST_FILE);
        let menu_ext = ext.clone();
        div()
            .id(("ext-row", i))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                this.open_context_menu(Target::Extension(menu_ext.clone()), e.position, cx)
            }))
            .flex()
            .flex_none()
            .gap(px(10.))
            .mx_1()
            .px_2()
            .py(px(8.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(self.color("list.hoverBackground")))
            .active(|s| s.bg(self.color("list.inactiveSelectionBackground")))
            .on_click(cx.listener(move |this, _, window, cx| this.open_path(manifest.clone(), window, cx)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(36.))
                    .rounded_md()
                    .bg(self.color("list.inactiveSelectionBackground"))
                    .child(icon(Icon::Extensions, 20., if enabled { self.color("focusBorder") } else { muted })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(!enabled, |d| d.opacity(0.65))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .whitespace_nowrap()
                            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(m.name.clone()))
                            .child(div().flex_none().text_size(px(11.)).text_color(muted).child(format!("v{}", m.version)))
                            .when(!enabled, |d| d.child(self.badge("Disabled".into()))),
                    )
                    .when(!m.description.is_empty(), |d| {
                        d.child(div().truncate().text_size(px(12.)).child(m.description.clone()))
                    })
                    .child(div().truncate().text_size(px(11.)).text_color(muted).child(summary))
                    .child(div().flex().gap(px(4.)).pt(px(4.)).child(toggle).child(uninstall)),
            )
            .into_any_element()
    }

    pub(super) fn render_extensions(&self, cx: &Context<Self>) -> AnyElement {
        let muted = self.color("descriptionForeground");
        if !EXTENSIONS_AVAILABLE {
            return div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .px_4()
                .pt_8()
                .text_color(muted)
                .child(icon(Icon::Extensions, 32., muted))
                .child(div().text_color(self.color("sideBar.foreground")).font_weight(FontWeight::MEDIUM).child("Coming soon"))
                .child(div().text_center().child("Extensions aren't available yet."))
                .into_any_element();
        }
        let exts = &self.extensions;
        let installed = self.extensions_section(
            0,
            "INSTALLED",
            exts.list.len(),
            || {
                if exts.list.is_empty() {
                    let button_bg = self.color("button.background");
                    let button_fg = self.color("button.foreground");
                    let hover = self.color("button.hoverBackground");
                    let folder: SharedString =
                        exts.dir.as_ref().map_or_else(|| "Config folder not found".into(), |d| d.display().to_string().into());
                    return div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .px_4()
                        .pt_1()
                        .text_color(muted)
                        .child("No extensions installed.")
                        .child(
                            div()
                                .id("ext-install-empty")
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .h(px(28.))
                                .rounded_md()
                                .cursor_pointer()
                                .bg(button_bg)
                                .text_color(button_fg)
                                .font_weight(FontWeight::MEDIUM)
                                .hover(move |s| s.bg(hover))
                                .child(icon(Icon::FolderOpen, 14., button_fg))
                                .child("Install from Folder…")
                                .on_click(cx.listener(|this, _, window, cx| this.install_extension_from_folder(window, cx))),
                        )
                        .child(div().text_size(px(11.)).child(folder))
                        .into_any_element();
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(exts.list.iter().enumerate().map(|(i, ext)| self.render_extension_row(i, ext, cx)))
                    .into_any_element()
            },
            cx,
        );
        let errors = (!exts.errors.is_empty()).then(|| {
            let color = self.color("errorForeground");
            self.extensions_section(
                1,
                "FAILED TO LOAD",
                exts.errors.len(),
                || {
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .px_4()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(color)
                        .children(exts.errors.iter().map(|e| div().child(e.clone())))
                        .into_any_element()
                },
                cx,
            )
            .flex_none()
            .max_h(px(220.))
        });
        div().size_full().flex().flex_col().child(installed).children(errors).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/examples/hello-ext")
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ui-ext-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_copies_and_validates() {
        let dir = temp_dir("install");
        let ext = install(&hello_dir(), &dir).unwrap();
        assert_eq!(ext.id(), "hello-ext");
        assert!(dir.join("hello-ext/themes/hello-dusk.json").is_file());
        // Reinstalling replaces the old version; leftover files of the old version are gone.
        std::fs::write(dir.join("hello-ext/leftover.txt"), "x").unwrap();
        install(&hello_dir(), &dir).unwrap();
        assert!(!dir.join("hello-ext/leftover.txt").exists());
        // Installing from its own target folder deletes nothing.
        install(&dir.join("hello-ext"), &dir).unwrap();
        assert!(dir.join("hello-ext/extension.json").is_file());

        let bad = temp_dir("install-bad");
        std::fs::write(bad.join(extension::MANIFEST_FILE), r#"{ "id": "Not Valid" }"#).unwrap();
        assert!(install(&bad, &dir).is_err());
        // A folder containing the editor's extensions folder is rejected (endless copying).
        std::fs::write(dir.join(extension::MANIFEST_FILE), r#"{ "id": "outside", "name": "L", "version": "1", "api": 1 }"#).unwrap();
        assert!(install(&dir, &dir.join("extensions")).unwrap_err().to_string().contains("contains the editor's extensions folder"));
        // A source inside an installed extension folder is rejected without deleting anything.
        let nested = dir.join("hello-ext/hello-ext-1.0");
        copy_dir(&hello_dir(), &nested).unwrap();
        assert!(install(&nested, &dir).unwrap_err().to_string().contains("is inside the installed extension"));
        assert!(nested.join(extension::MANIFEST_FILE).is_file() && dir.join("hello-ext/extension.json").is_file());
        assert!(!dir.join(".hello-ext.tmp").exists(), "temporary folder is not left behind");
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&bad).unwrap();
    }

    #[test]
    fn contributions_follow_disabled_list() {
        let dir = temp_dir("contrib");
        install(&hello_dir(), &dir).unwrap();

        let mut exts = Extensions::load(Some(dir.clone()), &[]);
        assert!(exts.errors().is_empty(), "{:?}", exts.errors());
        assert_eq!(exts.theme("hello dusk").map(|t| t.name), Some("Hello Dusk".into()));
        let commands = exts.commands();
        assert_eq!(commands[0], ("hello-ext".into(), "helloExt.upperCase".into(), "Hello Extension: Hello: Transform Selection to Uppercase".into()));

        assert_eq!(exts.lsp_servers()["hello-ls"].command.as_deref(), Some("hello-language-server"));

        assert_eq!(exts.set_enabled("hello-ext", false), ["hello-ext"]);
        exts.reload();
        assert!(exts.theme("Hello Dusk").is_none() && exts.commands().is_empty() && exts.lsp_servers().is_empty());
        assert_eq!(exts.list.len(), 1, "a disabled extension stays registered");
        assert!(exts.set_enabled("hello-ext", true).is_empty());

        let none = Extensions::load(None, &[]);
        assert!(none.list.is_empty() && none.errors().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn context_comes_from_primary_selection() {
        let mut editor = Editor::new(editor::Buffer::from_text("zero\ntwo three\n"), Some(PathBuf::from("/x/a.rs")));
        editor.select(5, 8);
        let ctx = command_context("a.b", Some(&editor), Some(PathBuf::from("/x")));
        assert_eq!(ctx.selection, "two");
        assert_eq!(ctx.cursor, extension::Cursor { line: 1, column: 3 });
        assert_eq!(ctx.language_id.as_deref(), Some("rust"));
        assert_eq!(ctx.text.as_deref(), Some("zero\ntwo three\n"));
        assert_eq!(ctx.workspace, Some(PathBuf::from("/x")));
        let empty = command_context("a.b", None, None);
        assert_eq!((empty.selection.as_str(), empty.path, empty.text), ("", None, None));
    }

    #[test]
    fn edit_actions_are_combined() {
        let replace = |t: &str| Action::ReplaceSelection { text: t.into() };
        let insert = |t: &str| Action::InsertText { text: t.into() };
        let msg = Action::ShowMessage { message: "hi".into() };
        assert_eq!(combined_edit(&[replace("A")], 2..5, 5), Some((2..5, "A".into())));
        assert_eq!(combined_edit(&[insert("x")], 2..5, 5), Some((5..5, "x".into())), "insert doesn't delete the selection");
        assert_eq!(combined_edit(&[insert("x"), msg.clone(), replace("y")], 2..5, 2), Some((2..5, "xy".into())));
        assert_eq!(combined_edit(&[replace("")], 2..5, 5), Some((2..5, String::new())), "replace with empty text = delete");
        assert_eq!(combined_edit(&[msg], 2..5, 5), None);
    }
}
