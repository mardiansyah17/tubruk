//! Picker at the top center of the window: quick open (Ctrl+P), command palette (Ctrl+Shift+P), and
//! theme chooser (Ctrl+K Ctrl+T, the theme is previewed immediately when selected with the arrows), plus
//! the new-name input for symbol rename (F2), the terminal shell profile chooser, and the list of
//! code actions (Ctrl+.) from the language server. Quick open switches
//! mode via a prefix like VS Code: `@` symbols of the active file (Ctrl+Shift+O), `#` workspace
//! symbols (Ctrl+T).

use std::cmp::Reverse;
use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui::{
    App, Context, Entity, Focusable, FontWeight, HighlightStyle, IntoElement, MouseDownEvent,
    ScrollStrategy, SharedString, StyledText, Task, UniformListScrollHandle, Window, div, prelude::*, px, rgba, uniform_list,
};
use platform::ShellProfile;
use serde_json::Value;
use theme::Theme;

use super::chrome::{MenuRun, TITLE_BAR_HEIGHT, key_label};
use super::debug::BpField;
use super::panel::ProfileAction;
use super::language::SymbolEntry;
use super::{CommandPalette, GoToLine, GoToSymbol, OpenRecent, QuickOpen, SelectTheme, ShowAllSymbols, Workspace};
use crate::anim;
use crate::editor_view::{CollapseCursors, MoveDown, MoveUp, Newline};
use crate::icons::{FileIcon, Icon, file_icon, icon};
use crate::{ActionFn, EditorView, PALETTE, command_action};

const ROW_HEIGHT: f32 = 30.;
const MAX_ROWS: usize = 13;
/// Highlighted code line in the location preview.
const PREVIEW_LINES: usize = 9;

/// Code snippet around the location of the highlighted item.
struct Preview {
    /// First line number (0-based) of the snippet and its location line.
    first: usize,
    line: usize,
    lines: Vec<String>,
}

/// Range of `size` lines around `target` (centered if possible) in a document of `total` lines.
fn preview_window(total: usize, target: usize, size: usize) -> Range<usize> {
    let start = target.saturating_sub(size / 2).min(total.saturating_sub(size));
    start..(start + size).min(total)
}

enum Target {
    File(PathBuf),
    Command(ActionFn),
    /// Extension command: (extension id, command name).
    Extension(String, String),
    Theme(Box<Theme>),
    Profile(ShellProfile, ProfileAction),
    /// File and raw LSP range (reference results).
    Location(PathBuf, Value),
    /// Code action (or `Command`) for that editor's document.
    CodeAction(Entity<EditorView>, Value),
    /// Send this prompt to Claude Code ("Fix with Claude").
    AskClaude(String),
    /// Local History snapshot of that editor's document.
    History(Entity<EditorView>, project::HistoryEntry),
    /// Go to Line (`:`): target offset in that editor; `None` = hint row, Enter does nothing.
    Line(Option<(Entity<EditorView>, usize)>),
    /// Arbitrary action (`show_action_picker`).
    Run(MenuRun),
}

/// Picker item holding an action (`set_picker_runs`).
pub(super) struct RunItem {
    pub icon: Icon,
    /// Theme color key for the icon.
    pub color: &'static str,
    pub label: String,
    /// Dim description right after the label, truncated if it doesn't fit.
    pub detail: String,
    /// Short right-aligned description.
    pub aside: String,
    pub run: MenuRun,
}

/// Run with the input contents on Enter (`show_text_input`).
pub(super) type InputRun = Box<dyn Fn(&mut Workspace, String, &mut Window, &mut Context<Workspace>)>;

struct Item {
    /// Icon and its color (`0xRRGGBBAA`); commands have no icon.
    icon: Option<FileIcon>,
    label: String,
    detail: String,
    /// Short right-aligned description (e.g. stars and repo visibility); empty for most items.
    aside: String,
    /// Text matched fuzzily.
    match_text: String,
    target: Target,
}

impl Item {
    /// The icon to draw: its own, or for a file the one of its name.
    fn glyph(&self) -> Option<FileIcon> {
        match (&self.icon, &self.target) {
            (None, Target::File(path)) => Some(file_icon(path)),
            (icon, _) => icon.clone(),
        }
    }
}

/// What gets renamed via the picker input.
enum Rename {
    /// Symbol at this offset (F2).
    Symbol(Entity<EditorView>, usize),
    /// Condition, hit count, or log message of the breakpoint at this file and line (0-based).
    Breakpoint(PathBuf, usize, BpField),
    /// Arbitrary input (`show_text_input`).
    Input(InputRun),
}

pub(super) struct Picker {
    title: &'static str,
    kind_icon: Icon,
    pub(super) input: Entity<EditorView>,
    items: Vec<Item>,
    /// Indices into `items`, sorted by score.
    matches: Vec<usize>,
    selected: usize,
    /// Highlight of `selected` that slides on ↑/↓.
    glide: anim::ListGlide,
    /// On open: its edge lights up from here.
    opened: std::time::Instant,
    scroll: UniformListScrollHandle,
    last_query: Option<String>,
    pub(super) loading: bool,
    /// Theme chooser: theme before the picker opened, restored if the picker is cancelled.
    revert: Option<Theme>,
    /// Rename: what gets renamed; the input contents become the new name.
    rename: Option<Rename>,
    /// Quick open: mode follows the input prefix (see `quick_mode`).
    quick: bool,
    /// `None` = files, `Some('@')` = symbols of the active file, `Some('#')` = workspace symbols,
    /// `Some(':')` = go to line in the active file. Outside quick open: `Some('g')` = GitHub/GitLab
    /// repos to clone (list filled by `request_host_repos` based on the text).
    pub(super) mode: Option<char>,
    /// Text last requested from `workspace/symbol` (mode `#`) or from GitHub/GitLab (mode `g`).
    pub(super) symbol_query: Option<String>,
    /// Message replacing "No results" (e.g. no server).
    pub(super) notice: Option<&'static str>,
    /// Request filling the list; replaced (cancelled) by the next request.
    pub(super) task: Option<Task<()>>,
    /// Preview of the highlighted location item, and the file contents already read for it.
    preview: Option<Preview>,
    texts: std::collections::HashMap<PathBuf, Option<editor::Buffer>>,
}

/// Length of the quick open mode prefix (`@`, `#`, `:`) in the input text; 0 outside quick open.
fn prefix_len(p: &Picker) -> usize {
    p.mode.filter(|_| p.quick).map_or(0, char::len_utf8)
}

/// Quick open mode from the input text prefix.
fn quick_mode(query: &str) -> Option<char> {
    query.chars().next().filter(|c| matches!(c, '@' | '#' | ':'))
}

/// Text after `:`: `12`, `12:5`, `12,5`, `-1` (from the bottom) → 0-based (line, column), the line
/// clamped to a document of `lines` lines. `None` if it's not a line number.
fn parse_line_target(text: &str, lines: usize) -> Option<(usize, usize)> {
    let mut parts = text.trim().splitn(2, [':', ',']);
    let line: isize = parts.next()?.trim().parse().ok()?;
    let col: usize = match parts.next() {
        Some(c) => c.trim().parse().ok()?,
        None => 1,
    };
    let line = if line < 0 { lines as isize + line } else { line - 1 };
    Some((line.clamp(0, lines as isize - 1) as usize, col.saturating_sub(1)))
}

/// Icon and theme color key for an LSP `SymbolKind`.
pub(super) fn symbol_icon(kind: u64) -> (Icon, &'static str) {
    match kind {
        6 | 9 | 12 | 24 | 25 => (Icon::SymbolMethod, "symbolIcon.methodForeground"),
        7 | 8 | 20 | 22 => (Icon::SymbolField, "symbolIcon.fieldForeground"),
        5 | 10 | 11 | 23 | 26 => (Icon::SymbolClass, "symbolIcon.classForeground"),
        2..=4 | 19 => (Icon::Braces, "symbolIcon.keywordForeground"),
        _ => (Icon::SymbolVariable, "symbolIcon.variableForeground"),
    }
}

fn file_item(root: &Path, path: &Path) -> Item {
    let rel = path.strip_prefix(root).unwrap_or(path);
    Item {
        aside: String::new(),
        // Looked up when the row is drawn (`Item::glyph`): a project has far more files than the list shows.
        icon: None,
        label: rel.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        detail: rel.parent().map_or_else(String::new, |p| p.display().to_string()),
        match_text: rel.display().to_string(),
        target: Target::File(path.to_path_buf()),
    }
}

/// Byte ranges in `text` that match the letters of `query` in order (greedy,
/// case-insensitive, same as `project::fuzzy_score`). Empty if
/// not all letters were found, e.g. because the match is in the folder, not in the name.
pub(crate) fn match_ranges(query: &str, text: &str) -> Vec<Range<usize>> {
    let mut q = query.chars().flat_map(char::to_lowercase).peekable();
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, c) in text.char_indices() {
        let Some(&want) = q.peek() else { break };
        if c.to_lowercase().eq(std::iter::once(want)) {
            let end = i + c.len_utf8();
            match out.last_mut() {
                Some(r) if r.end == i => r.end = end,
                _ => out.push(i..end),
            }
            q.next();
        }
    }
    if q.peek().is_some() { Vec::new() } else { out }
}

fn file_items(root: &Path, files: &[PathBuf]) -> Vec<Item> {
    files.iter().map(|f| file_item(root, &root.join(f))).collect()
}

/// Theme description in the list: "Dark"/"Light", plus the name of the contributing extension.
pub(super) fn theme_detail(theme: &Theme, ext: Option<&str>) -> String {
    let kind = if theme.is_light() { "Light" } else { "Dark" };
    match ext {
        Some(ext) => format!("{kind} · {ext}"),
        None => kind.into(),
    }
}

impl Workspace {
    /// Built-in themes, then themes contributed by active extensions (with their extension names).
    pub(super) fn all_themes(&self) -> Vec<(Option<String>, Theme)> {
        let builtin = Theme::builtin().into_iter().map(|t| (None, t));
        let contributed = self.extensions.themes().iter().map(|(ext, t)| (Some(ext.clone()), t.clone()));
        builtin.chain(contributed).collect()
    }

    fn show_picker(
        &mut self,
        title: &'static str,
        kind_icon: Icon,
        items: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| EditorView::input(&self.settings, &self.theme, cx));
        cx.observe(&input, |this, _, cx| this.filter_picker(cx)).detach();
        window.focus(&input.focus_handle(cx), cx);
        self.picker = Some(Picker {
            title,
            kind_icon,
            input,
            items,
            matches: Vec::new(),
            selected: 0,
            glide: anim::ListGlide::default(),
            opened: std::time::Instant::now(),
            scroll: UniformListScrollHandle::new(),
            last_query: None,
            loading: false,
            revert: None,
            rename: None,
            quick: false,
            mode: None,
            symbol_query: None,
            notice: None,
            task: None,
            preview: None,
            texts: Default::default(),
        });
        self.filter_picker(cx);
    }

    /// Ctrl+K Ctrl+T: choose a built-in theme. The highlighted theme is applied immediately; Esc
    /// restores the original theme, Enter saves it to settings.json.
    pub(super) fn select_theme(&mut self, _: &SelectTheme, window: &mut Window, cx: &mut Context<Self>) {
        let themes = self.all_themes();
        let current = themes.iter().position(|(_, t)| t.name == self.theme.name);
        let items = themes
            .into_iter()
            .map(|(ext, t)| Item {
                aside: String::new(),
                icon: None,
                label: t.name.clone(),
                detail: theme_detail(&t, ext.as_deref()),
                match_text: t.name.clone(),
                target: Target::Theme(Box::new(t)),
            })
            .collect();
        self.show_picker("Select Color Theme", Icon::Palette, items, window, cx);
        let revert = self.theme.clone();
        if let Some(p) = &mut self.picker {
            p.revert = Some(revert);
            if let Some(i) = current {
                p.selected = i;
                p.glide.reset();
                p.scroll.scroll_to_item(i, ScrollStrategy::Center);
            }
        }
    }

    /// Choose a shell profile for a new terminal, split, or as the default.
    pub(super) fn pick_profile(&mut self, action: ProfileAction, window: &mut Window, cx: &mut Context<Self>) {
        let default = self.default_profile().name;
        let color = self.theme.color("icon.foreground");
        let items = platform::shell_profiles()
            .iter()
            .map(|p| Item {
                aside: String::new(),
                icon: Some(FileIcon::Glyph(Icon::Terminal, color)),
                label: if p.name == default { format!("{} (Default)", p.name) } else { p.name.clone() },
                detail: std::iter::once(p.program.as_str()).chain(p.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" "),
                match_text: p.name.clone(),
                target: Target::Profile(p.clone(), action),
            })
            .collect();
        let title = match action {
            ProfileAction::New => "New Terminal with Profile",
            ProfileAction::Split => "Split Terminal with Profile",
            ProfileAction::SetDefault => "Select Default Profile",
        };
        self.show_picker(title, Icon::Terminal, items, window, cx);
    }

    /// Local History of the active file, newest snapshot first; Enter opens a diff of that snapshot with
    /// the current contents.
    pub(super) fn show_local_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let Some(path) = view.read(cx).editor.path() else {
            return self.show_message("Local history is only kept for saved files".into(), cx);
        };
        let entries = self.local_history.as_ref().map(|h| h.entries(&path)).unwrap_or_default();
        if entries.is_empty() {
            return self.show_message(format!("No local history for {}", path.display()), cx);
        }
        let (now, offset) = (std::time::SystemTime::now(), platform::utc_offset_seconds());
        let color = self.theme.color("icon.foreground");
        let items = entries
            .into_iter()
            .map(|e| {
                let label = git::relative_time(now.duration_since(e.time).map_or(0, |d| d.as_secs() as i64));
                Item {
                    aside: String::new(),
                    icon: Some(FileIcon::Glyph(Icon::Clock, color)),
                    match_text: label.clone(),
                    label,
                    detail: format!("{}{}", super::history::time_of_day(e.time, offset), if e.auto { " · auto save" } else { "" }),
                    target: Target::History(view.clone(), e),
                }
            })
            .collect();
        self.show_picker("Local History", Icon::Clock, items, window, cx);
    }

    /// Ctrl+R: previously opened folders, newest first; Enter opens it in this window.
    pub(super) fn open_recent(&mut self, _: &OpenRecent, window: &mut Window, cx: &mut Context<Self>) {
        let color = self.theme.color("icon.foreground");
        let items = super::recent_folders()
            .into_iter()
            .map(|path| {
                let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                Item {
                    aside: String::new(),
                    icon: Some(FileIcon::Glyph(Icon::FolderOpen, color)),
                    match_text: path.display().to_string(),
                    detail: path.parent().map_or_else(String::new, |p| p.display().to_string()),
                    label: name,
                    target: Target::File(path),
                }
            })
            .collect();
        self.show_picker("Open Recent", Icon::History, items, window, cx);
    }

    /// Code snippet for the highlighted location item (`@`/`#` symbol, reference): from an open
    /// tab, otherwise from disk.
    fn preview_location(&mut self, cx: &mut Context<Self>) {
        let open: Vec<(PathBuf, editor::Buffer)> =
            self.views().iter().filter_map(|v| Some((v.read(cx).editor.path()?, v.read(cx).editor.buffer().clone()))).collect();
        let Some(p) = &mut self.picker else { return };
        p.preview = None;
        let Some(Target::Location(path, range)) = p.matches.get(p.selected).map(|&i| &p.items[i].target) else { return };
        let buffer = match open.into_iter().find(|(o, _)| o == path) {
            Some((_, buffer)) => Some(buffer),
            None => p
                .texts
                .entry(path.clone())
                .or_insert_with(|| std::fs::read_to_string(path).ok().map(|t| editor::Buffer::from_text(&t)))
                .clone(),
        };
        let Some(buffer) = buffer else { return };
        let line = (range["start"]["line"].as_u64().unwrap_or(0) as usize).min(buffer.len_lines().saturating_sub(1));
        let window = preview_window(buffer.len_lines(), line, PREVIEW_LINES);
        let lines = window.clone().map(|l| buffer.line(l).replace('\t', "    ")).collect();
        p.preview = Some(Preview { first: window.start, line, lines });
    }

    /// Theme chooser: apply the highlighted theme.
    fn preview_theme(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.picker.as_ref().filter(|p| p.revert.is_some()) else { return };
        let Some(Target::Theme(theme)) = p.matches.get(p.selected).map(|&i| &p.items[i].target) else { return };
        if theme.name != self.theme.name {
            let theme = (**theme).clone();
            self.set_theme(theme, cx);
        }
    }

    pub(super) fn quick_open(&mut self, _: &QuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick("", window, cx);
    }

    /// Ctrl+Shift+O: quick open with the `@` prefix.
    pub(super) fn go_to_symbol(&mut self, _: &GoToSymbol, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick("@", window, cx);
    }

    /// Ctrl+T: quick open with the `#` prefix.
    pub(super) fn show_all_symbols(&mut self, _: &ShowAllSymbols, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick("#", window, cx);
    }

    /// Ctrl+G: quick open with the `:` prefix.
    pub(super) fn go_to_line(&mut self, _: &GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick(":", window, cx);
    }

    /// The only item of mode `:`: the target from text `needle`, or a hint with the current position.
    // ponytail: the editor only moves on Enter; VS Code already scrolls to that line while typing.
    fn go_to_line_item(&self, needle: &str, cx: &App) -> Item {
        let item = |label: String, target| Item { aside: String::new(), icon: None, label, detail: String::new(), match_text: String::new(), target: Target::Line(target) };
        let Some(view) = self.active_view() else { return item("Open a text editor first to go to a line.".into(), None) };
        let editor = &view.read(cx).editor;
        let buf = editor.buffer();
        let lines = buf.len_lines();
        match parse_line_target(needle, lines) {
            Some((line, col)) => {
                let col = col.min(buf.line_len(line));
                let label = match needle.contains([':', ',']) {
                    true => format!("Go to line {}, character {}.", line + 1, col + 1),
                    false => format!("Go to line {}.", line + 1),
                };
                item(label, Some((view.clone(), buf.line_start(line) + col)))
            }
            None => {
                let (line, col) = buf.offset_to_point(editor.primary().head);
                item(format!("Current Line: {}, Character: {}. Type a line number between 1 and {lines} to navigate to.", line + 1, col + 1), None)
            }
        }
    }

    fn open_quick(&mut self, prefix: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_picker("Go to File", Icon::Search, Vec::new(), window, cx);
        let Some(p) = &mut self.picker else { return };
        p.quick = true;
        let input = p.input.clone();
        self.load_quick_items(quick_mode(prefix), cx);
        if !prefix.is_empty() {
            let end = prefix.chars().count();
            input.update(cx, |input, cx| {
                input.set_text(prefix, cx);
                input.select_range(end..end, cx);
            });
        }
        self.filter_picker(cx);
    }

    /// Clear the quick open list then fill it for `mode`.
    fn load_quick_items(&mut self, mode: Option<char>, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        (p.title, p.kind_icon) = match mode {
            Some('@') => ("Go to Symbol in Editor", Icon::At),
            Some('#') => ("Go to Symbol in Workspace", Icon::Hash),
            Some(':') => ("Go to Line/Column", Icon::Menu),
            _ => ("Go to File", Icon::Search),
        };
        p.mode = mode;
        p.items.clear();
        p.loading = false;
        p.notice = None;
        p.task = None;
        p.symbol_query = None;
        p.last_query = None;
        match mode {
            Some('@') => self.load_document_symbols(cx),
            // Requested by `filter_picker` based on the typed text.
            Some(_) => {}
            None => self.load_files(cx),
        }
    }

    fn load_files(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else {
            // Without a folder: choose among the currently open files.
            let mut paths: Vec<PathBuf> = self.views().iter().filter_map(|v| v.read(cx).editor.path()).collect();
            paths.sort();
            paths.dedup();
            if let Some(p) = &mut self.picker {
                p.items = paths.iter().map(|p| file_item(Path::new(""), p)).collect();
            }
            return;
        };
        let root = project.root.clone();
        if let Some(files) = &self.files_cache {
            let items = file_items(&root, files);
            if let Some(p) = &mut self.picker {
                p.items = items;
            }
            return;
        }
        if let Some(p) = &mut self.picker {
            p.loading = true;
        }
        cx.spawn(async move |this, cx| {
            let files = cx.background_executor().spawn(async move { project.files() }).await;
            this.update(cx, |this, cx| {
                let items = file_items(&root, &files);
                this.files_cache = Some(files);
                if let Some(p) = this.picker.as_mut().filter(|p| p.loading && p.quick && p.mode.is_none()) {
                    p.items = items;
                    p.loading = false;
                    p.last_query = None;
                    this.filter_picker(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Fill the list of mode `mode` with symbols (ignored if the picker has switched modes).
    pub(super) fn set_picker_symbols(&mut self, mode: char, entries: Vec<SymbolEntry>, cx: &mut Context<Self>) {
        if self.picker.as_ref().is_none_or(|p| p.mode != Some(mode)) {
            return;
        }
        let root = self.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
        let items = entries
            .into_iter()
            .map(|e| {
                let (glyph, key) = symbol_icon(e.kind);
                let detail = match mode {
                    '#' => {
                        let rel = e.path.strip_prefix(&root).unwrap_or(&e.path).display().to_string();
                        if e.container.is_empty() { rel } else { format!("{} · {rel}", e.container) }
                    }
                    _ => e.container,
                };
                Item {
                    aside: String::new(),
                    icon: Some(FileIcon::Glyph(glyph, self.theme.color(key))),
                    match_text: e.name.clone(),
                    label: e.name,
                    detail,
                    target: Target::Location(e.path, e.range),
                }
            })
            .collect();
        let Some(p) = &mut self.picker else { return };
        p.items = items;
        p.loading = false;
        p.last_query = None;
        self.filter_picker(cx);
    }

    pub(super) fn command_palette(&mut self, _: &CommandPalette, window: &mut Window, cx: &mut Context<Self>) {
        let items = PALETTE
            .iter()
            .filter_map(|(name, title)| {
                let action = command_action(name)?;
                // Shortcut that applies from the focused element (before the picker opened).
                let key = window
                    .highest_precedence_binding_for_action(&*action())
                    .map(|b| b.keystrokes().iter().map(|k| key_label(k.inner())).collect::<Vec<_>>().join(" "));
                Some(Item {
                    aside: String::new(),
                    icon: None,
                    label: title.to_string(),
                    detail: key.unwrap_or_default(),
                    match_text: title.to_string(),
                    target: Target::Command(action),
                })
            })
            .chain(self.extensions.commands().into_iter().map(|(id, command, title)| Item {
                aside: String::new(),
                icon: None,
                match_text: title.clone(),
                label: title,
                detail: String::new(),
                target: Target::Extension(id, command),
            }))
            .collect();
        self.show_picker("Commands", Icon::Command, items, window, cx);
    }

    /// New-name input for symbol rename (F2), pre-filled with `name`.
    pub(super) fn show_rename_input(&mut self, view: Entity<EditorView>, offset: usize, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_rename(Rename::Symbol(view, offset), "Rename Symbol", &name, window, cx);
    }

    /// Input for breakpoint `field` at `path`:`line` (gutter, Breakpoints list), pre-filled with the current value.
    pub(super) fn show_breakpoint_input(&mut self, path: PathBuf, line: usize, field: BpField, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.breakpoint_field(&path, line, field).unwrap_or_default();
        let title = match field {
            BpField::Condition => "Breakpoint Condition",
            BpField::HitCount => "Breakpoint Hit Count",
            BpField::LogMessage => "Logpoint Message",
        };
        self.show_rename(Rename::Breakpoint(path, line, field), title, &text, window, cx);
    }

    /// Picker holding arbitrary actions: (icon, label, description, action).
    pub(super) fn show_action_picker(
        &mut self,
        title: &'static str,
        kind_icon: Icon,
        actions: Vec<(Icon, String, String, MenuRun)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let color = self.theme.color("icon.foreground");
        let items = actions
            .into_iter()
            .map(|(glyph, label, detail, run)| Item {
                aside: String::new(),
                icon: Some(FileIcon::Glyph(glyph, color)),
                match_text: label.clone(),
                label,
                detail,
                target: Target::Run(run),
            })
            .collect();
        self.show_picker(title, kind_icon, items, window, cx);
    }

    /// Picker whose list is filled based on the typed text (`filter_picker` calls the filler
    /// for `mode`, see `Picker::mode`).
    pub(super) fn show_search_picker(&mut self, title: &'static str, kind_icon: Icon, mode: char, window: &mut Window, cx: &mut Context<Self>) {
        self.show_picker(title, kind_icon, Vec::new(), window, cx);
        if let Some(p) = &mut self.picker {
            p.mode = Some(mode);
            p.last_query = None;
        }
        self.filter_picker(cx);
    }

    /// Replace the contents of the mode `mode` picker with actions; ignored if the picker was closed or
    /// switched modes. `loading` = results still pending, `notice` = message replacing
    /// "No results".
    pub(super) fn set_picker_runs(
        &mut self,
        mode: char,
        runs: Vec<RunItem>,
        loading: bool,
        notice: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        if self.picker.as_ref().is_none_or(|p| p.mode != Some(mode)) {
            return;
        }
        let items = runs
            .into_iter()
            .map(|r| Item {
                icon: Some(FileIcon::Glyph(r.icon, self.theme.color(r.color))),
                match_text: r.label.clone(),
                label: r.label,
                detail: r.detail,
                aside: r.aside,
                target: Target::Run(r.run),
            })
            .collect();
        let Some(p) = &mut self.picker else { return };
        (p.items, p.loading, p.notice, p.last_query) = (items, loading, notice, None);
        self.filter_picker(cx);
    }

    /// Single-line input titled `title`, pre-filled with `text`; Enter runs `run` with its contents.
    pub(super) fn show_text_input(&mut self, title: &'static str, text: &str, run: InputRun, window: &mut Window, cx: &mut Context<Self>) {
        self.show_rename(Rename::Input(run), title, text, window, cx);
    }

    fn show_rename(&mut self, rename: Rename, title: &'static str, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_picker(title, Icon::Replace, Vec::new(), window, cx);
        if let Some(p) = &mut self.picker {
            p.rename = Some(rename);
            p.input.update(cx, |input, cx| input.set_text(text, cx));
        }
    }

    pub(super) fn show_code_actions(
        &mut self,
        view: Entity<EditorView>,
        actions: Vec<Value>,
        claude: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // "Fix with Claude" last: Enter still picks the fix from the language server.
        let ask = claude.map(|prompt| Item {
            aside: String::new(),
            icon: None,
            detail: "Claude Code".into(),
            match_text: "Fix with Claude".into(),
            label: "Fix with Claude".into(),
            target: Target::AskClaude(prompt),
        });
        let items = actions
            .into_iter()
            .map(|a| {
                let title = a["title"].as_str().unwrap_or("").to_string();
                Item {
                    aside: String::new(),
                    icon: None,
                    detail: a["kind"].as_str().unwrap_or("").to_string(),
                    match_text: title.clone(),
                    label: title,
                    target: Target::CodeAction(view.clone(), a),
                }
            })
            .chain(ask)
            .collect();
        self.show_picker("Code Actions", Icon::Command, items, window, cx);
    }

    fn filter_picker(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        let query = p.input.read(cx).text();
        if p.last_query.as_ref() == Some(&query) {
            return;
        }
        if p.quick && quick_mode(&query) != p.mode {
            self.load_quick_items(quick_mode(&query), cx);
        }
        let Some(p) = &mut self.picker else { return };
        let needle = query[prefix_len(p)..].to_string();
        if p.mode == Some(':') {
            let item = self.go_to_line_item(&needle, cx);
            let Some(p) = &mut self.picker else { return };
            (p.items, p.matches, p.selected, p.last_query) = (vec![item], vec![0], 0, Some(query));
            p.glide.reset();
            return cx.notify();
        }
        if matches!(p.mode, Some('#' | 'g')) && p.symbol_query.as_ref() != Some(&needle) {
            p.symbol_query = Some(needle.clone());
            match p.mode {
                Some('#') => self.request_workspace_symbols(needle.clone(), cx),
                _ => self.request_host_repos(needle.clone(), cx),
            }
        }
        let Some(p) = &mut self.picker else { return };
        // `workspace/symbol` and repo search results are already filtered by the server (which may have
        // its own syntax, e.g. `name#` in rust-analyzer): all stay visible, fuzzy matches
        // on top.
        let keep_all = matches!(p.mode, Some('#' | 'g'));
        let mut scored: Vec<(i64, usize)> = p
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let score = project::fuzzy_score(&needle, &item.match_text).or(keep_all.then_some(i64::MIN));
                score.map(|s| (s, i))
            })
            .collect();
        if !needle.is_empty() {
            scored.sort_by_key(|&(score, i)| (Reverse(score), i));
        }
        p.matches = scored.into_iter().map(|(_, i)| i).collect();
        p.selected = 0;
        p.glide.reset();
        p.scroll.scroll_to_item(0, ScrollStrategy::Top);
        p.last_query = Some(query);
        self.preview_theme(cx);
        self.preview_location(cx);
        cx.notify();
    }

    fn move_picker(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        if p.matches.is_empty() {
            return;
        }
        p.selected = (p.selected as isize + delta).rem_euclid(p.matches.len() as isize) as usize;
        p.scroll.scroll_to_item(p.selected, ScrollStrategy::Center);
        self.preview_theme(cx);
        self.preview_location(cx);
        cx.notify();
    }

    /// Picker being drawn: the open one, or one just closed and still fading.
    fn shown_picker(&self) -> Option<&Picker> {
        self.picker.as_ref().or(self.closing_picker.as_ref().map(|c| &c.value))
    }

    /// Cancel (Esc / click outside): the theme chooser restores the original theme.
    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A click outside a picker that's fading out must not move focus again.
        let Some(p) = self.picker.take() else { return };
        if let Some(theme) = p.revert.clone() {
            self.set_theme(theme, cx);
        }
        self.closing_picker = Some(anim::Closing::new(p));
        self.focus_active(window, cx);
        cx.notify();
    }

    fn confirm_picker(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.picker.take() else { return };
        self.focus_active(window, cx);
        cx.notify();
        self.run_picker(&p, row, window, cx);
        self.closing_picker = Some(anim::Closing::new(p));
    }

    fn run_picker(&mut self, p: &Picker, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(rename) = &p.rename {
            let name = p.input.read(cx).text();
            return match rename {
                Rename::Symbol(view, offset) => self.rename_symbol(view.clone(), *offset, name, window, cx),
                Rename::Breakpoint(path, line, field) => self.set_breakpoint_field(path.clone(), *line, *field, &name, cx),
                Rename::Input(run) => run(self, name, window, cx),
            };
        }
        let Some(item) = p.matches.get(row.unwrap_or(p.selected)).map(|&i| &p.items[i]) else { return };
        match &item.target {
            Target::File(path) => self.open_path(path.clone(), window, cx),
            // Sent to the focused element (editor), as if its shortcut were pressed.
            Target::Command(action) => window.dispatch_action(action(), cx),
            Target::Extension(id, command) => {
                let (id, command) = (id.clone(), command.clone());
                self.run_extension_command(&id, &command, window, cx)
            }
            Target::Theme(theme) => {
                let theme = (**theme).clone();
                let name = theme.name.clone();
                self.set_theme(theme, cx);
                self.save_color_theme(&name, cx);
            }
            Target::Profile(profile, action) => {
                let profile = profile.clone();
                match action {
                    ProfileAction::New => self.new_terminal_with(Some(profile), window, cx),
                    ProfileAction::Split => self.split_terminal(Some(profile), window, cx),
                    ProfileAction::SetDefault => self.set_default_profile(&profile, cx),
                }
            }
            Target::Location(path, range) => self.open_location(path.clone(), range, window, cx),
            Target::CodeAction(view, action) => self.run_code_action(view.clone(), action.clone(), window, cx),
            Target::AskClaude(prompt) => self.ask_claude(prompt.clone(), window, cx),
            Target::History(view, entry) => self.open_history_entry(view.clone(), entry.clone(), window, cx),
            Target::Line(Some((view, offset))) => view.update(cx, |v, cx| v.select_range(*offset..*offset, cx)),
            Target::Line(None) => {}
            Target::Run(run) => run(self, window, cx),
        }
    }

    /// Open picker, or (`exit` = exit progress) one just closed and fading.
    pub(super) fn render_picker(&self, p: &Picker, exit: Option<f32>, cx: &Context<Self>) -> impl IntoElement {
        let status = if let Some(notice) = p.notice {
            Some(notice)
        } else if p.loading {
            Some(match p.mode {
                Some('g') => "Searching repositories…",
                Some(_) => "Loading symbols…",
                None => "Loading file list…",
            })
        } else if let Some(rename) = &p.rename {
            Some(match rename {
                Rename::Symbol(..) => "New name for this symbol, across all files",
                Rename::Breakpoint(.., BpField::Condition) => "Break when this expression is true; empty removes the condition",
                Rename::Breakpoint(.., BpField::HitCount) => "Break when the hit count condition is met (e.g. 5 or >= 5); empty removes it",
                Rename::Breakpoint(.., BpField::LogMessage) => "Log this message instead of breaking; {expression} is evaluated; empty makes it a breakpoint",
                Rename::Input(_) => "Press Enter to confirm or Escape to cancel",
            })
        } else if p.matches.is_empty() {
            Some("No results")
        } else {
            None
        };
        let rows = p.matches.len().min(MAX_ROWS);
        let list = uniform_list(
            "picker-items",
            p.matches.len(),
            cx.processor(|this, range: Range<usize>, window, cx| {
                let Some(p) = this.shown_picker() else { return Vec::new() };
                let glide = p.glide.span((!p.matches.is_empty()).then_some(p.selected), cx.reduce_motion(), window);
                let selection = this.color("list.activeSelectionBackground");
                let mut query = p.last_query.clone().unwrap_or_default();
                query.drain(..prefix_len(p).min(query.len()));
                let highlight = HighlightStyle {
                    color: Some(this.color("list.highlightForeground").into()),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                };
                let hover = this.color("list.hoverBackground");
                let pressed = this.color("list.activeSelectionBackground");
                range
                    .map(|row| {
                        let item = &p.items[p.matches[row]];
                        let selected = row == p.selected;
                        let label = StyledText::new(item.label.clone())
                            .with_highlights(match_ranges(&query, &item.label).into_iter().map(|r| (r, highlight)));
                        let detail = match item.target {
                            Target::Command(_) | Target::Extension(..) => {
                                if item.detail.is_empty() { div() } else { this.kbd(&item.detail) }
                            }
                            Target::Theme(_) | Target::CodeAction(..) | Target::AskClaude(_) | Target::History(..) | Target::Line(_) => div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(this.color("descriptionForeground"))
                                .child(item.detail.clone()),
                            Target::File(_) | Target::Profile(..) | Target::Location(..) | Target::Run(_) => div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(this.color("descriptionForeground"))
                                .child(item.detail.clone()),
                        };
                        let aside = (!item.aside.is_empty()).then(|| {
                            div().flex_none().pl_2().text_size(px(12.)).text_color(this.color("descriptionForeground")).child(item.aside.clone())
                        });
                        // Theme color sample: editor background with an accent color dot.
                        let swatch = match &item.target {
                            Target::Theme(t) => Some(
                                div()
                                    .size(px(16.))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(this.color("widget.border"))
                                    .bg(rgba(t.color("editor.background")))
                                    .child(div().size(px(6.)).rounded_full().bg(rgba(t.color("focusBorder")))),
                            ),
                            _ => None,
                        };
                        // The selection highlight is drawn separately from the row contents so it can slide.
                        let slice = anim::glide_highlight(glide, row, ROW_HEIGHT, 4., 6., selection, this.color("focusBorder"));
                        div().id(row).relative().overflow_hidden().w_full().h(px(ROW_HEIGHT)).px_1().cursor_pointer().children(slice).child(
                            div()
                                .id("item")
                                .size_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .rounded_md()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .map(|d| match selected {
                                    true => d.text_color(this.color("list.activeSelectionForeground")),
                                    false => d.hover(move |s| s.bg(hover)).active(move |s| s.bg(pressed)),
                                })
                                .when_some(item.glyph(), |d, glyph| d.child(glyph.element(16.)))
                                .children(swatch)
                                .child(div().flex_none().child(label))
                                .when(!matches!(item.target, Target::File(_) | Target::Profile(..) | Target::Location(..) | Target::Run(_)), |d| {
                                    d.child(div().flex_1())
                                })
                                .child(detail)
                                .children(aside)
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.confirm_picker(Some(row), window, cx)
                                    }),
                                )
                                // Contents of the selected item are pushed slightly to the right, bouncing gently.
                                .map(|d| gpui::AnimationExt::with_spring(d, ("pick-nudge", row), gpui::SpringAnimation::new(anim::SPRING).to(selected), |d, v| {
                                    d.pl(px(8. + 3. * v.0))
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.scroll)
        .h(px(ROW_HEIGHT * rows as f32));

        let muted = self.color("descriptionForeground");
        let hint = |keys: &str, label: &'static str| {
            div().flex().items_center().gap_1().child(self.kbd(keys)).child(label)
        };
        let top = if self.title_bar.custom { TITLE_BAR_HEIGHT + 6. } else { 8. };
        let line_height = (self.settings.font_size * 1.5).round();

        let card = div()
            .id("picker")
            .key_context("Picker")
            .occlude()
            .relative()
            .child(crate::pets::solid("picker"))
            .w(px(620.))
            .flex()
            .flex_col()
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(self.color("widget.border"))
            .bg(self.color("quickInput.background"))
            .text_color(self.color("foreground"))
            .text_size(px(13.))
            .shadow_xl()
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_picker(-1, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_picker(1, cx)))
            .on_action(cx.listener(|this, _: &Newline, window, cx| this.confirm_picker(None, window, cx)))
            .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.close_picker(window, cx)))
            // A click in the input's right-click menu (outside this box) isn't a click outside the picker.
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                if !this.menu_open.get() {
                    this.close_picker(window, cx)
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(44.))
                    .bg(self.color("input.background"))
                    // GPUI content mask is rectangular: the background at the card edge (rounded_lg 8 px) is rounded manually.
                    .rounded_t(px(7.))
                    .border_b_1()
                    .border_color(self.color("widget.border"))
                    .child(icon(p.kind_icon, 16., self.color("icon.foreground")))
                    .child(div().flex_1().min_w_0().h(px(line_height)).overflow_hidden().child(p.input.clone())),
            )
            .when_some(status, |d, s| d.child(div().px_4().py_2().text_color(muted).child(s)))
            .child(div().py_1().child(list))
            .when_some(p.preview.as_ref(), |d, preview| {
                let current = self.color("editor.lineHighlightBackground");
                let number_width = px(9. * (preview.first + preview.lines.len()).to_string().len().max(3) as f32);
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .py_1()
                        .border_t_1()
                        .border_color(self.color("widget.border"))
                        .bg(self.color("editor.background"))
                        .rounded_b(px(7.))
                        .font_family(SharedString::from(self.settings.font_family.clone()))
                        .text_size(px(12.))
                        .children(preview.lines.iter().enumerate().map(|(i, text)| {
                            let n = preview.first + i;
                            div()
                                .flex()
                                .h(px(18.))
                                .items_center()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .when(n == preview.line, |d| d.bg(current))
                                .child(div().flex_none().w(number_width).mr_3().text_right().text_color(muted).child((n + 1).to_string()))
                                .child(text.clone())
                        })),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.))
                    .px_3()
                    .border_t_1()
                    .border_color(self.color("widget.border"))
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(p.title)
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(hint("↑ ↓", "select"))
                            .child(hint(
                                "Enter",
                                match (&p.revert, &p.rename) {
                                    (Some(_), _) => "apply",
                                    (_, Some(Rename::Breakpoint(..))) => "apply",
                                    (_, Some(Rename::Input(_))) => "confirm",
                                    (_, Some(_)) => "rename",
                                    _ => "open",
                                },
                            ))
                            .child(hint("Esc", "close")),
                    ),
        );
        // Ember edge outside the box (the box's `overflow_hidden` clips the ember glow).
        let card = div().relative().child(card).child(crate::agent_view::ember_border(self.color("focusBorder"), 8., p.opened, cx.reduce_motion()));
        // Appear: fade in while moving down a little; exit is the reverse.
        div().absolute().top(px(top)).left_0().right_0().flex().justify_center().child(anim::popup(card, "picker-in", -10., exit))
    }
}

#[cfg(test)]
mod tests {
    use super::{match_ranges, parse_line_target, preview_window, quick_mode, symbol_icon};
    use crate::icons::Icon;

    #[test]
    fn match_ranges_merge_and_require_all_chars() {
        assert_eq!(match_ranges("mai", "main.rs"), vec![0..3]);
        assert_eq!(match_ranges("mrs", "main.rs"), vec![0..1, 5..7]);
        assert_eq!(match_ranges("MR", "main.rs"), vec![0..1, 5..6], "case-insensitive");
        assert!(match_ranges("xyz", "main.rs").is_empty());
        assert_eq!(match_ranges("é", "café"), vec![3..5], "byte ranges, not chars");
    }

    #[test]
    fn preview_window_centers_and_clamps() {
        assert_eq!(preview_window(100, 50, 9), 46..55);
        assert_eq!(preview_window(100, 2, 9), 0..9, "start of document");
        assert_eq!(preview_window(100, 99, 9), 91..100, "end of document");
        assert_eq!(preview_window(4, 3, 9), 0..4, "short document");
    }

    #[test]
    fn quick_open_modes_and_symbol_icons() {
        assert_eq!((quick_mode("@foo"), quick_mode("#"), quick_mode("main.rs"), quick_mode("")), (Some('@'), Some('#'), None, None));
        assert_eq!(symbol_icon(6).0, Icon::SymbolMethod);
        assert_eq!(symbol_icon(23).0, Icon::SymbolClass);
        assert_eq!(symbol_icon(0).0, Icon::SymbolVariable);
    }

    #[test]
    fn go_to_line_targets() {
        assert_eq!(quick_mode(":12"), Some(':'));
        assert_eq!(parse_line_target("12", 100), Some((11, 0)));
        assert_eq!(parse_line_target(" 12:5 ", 100), Some((11, 4)));
        assert_eq!(parse_line_target("12,5", 100), Some((11, 4)));
        assert_eq!(parse_line_target("-1", 100), Some((99, 0)), "counted from the bottom");
        assert_eq!(parse_line_target("500", 100), Some((99, 0)), "clamped to the last line");
        assert_eq!(parse_line_target("0", 100), Some((0, 0)));
        assert_eq!((parse_line_target("", 100), parse_line_target("abc", 100), parse_line_target("3:x", 100)), (None, None, None));
    }
}
