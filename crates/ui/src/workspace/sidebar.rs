//! Left sidebar: file explorer and project-wide search.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use editor::{Editor, Query};
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, Focusable, FontWeight, Image, ImageFormat, IntoElement, MouseButton, MouseDownEvent, PromptLevel,
    ScrollStrategy, SharedString, SpringAnimation, Task, Transformation, UniformListScrollHandle, Window, div, prelude::*, px, radians,
    uniform_list,
};
use project::{DirEntry, FileMatches, Project};

use super::chrome::{MenuEntry, item};
use super::context_menu::Target;
use super::{DeletePermanently, SearchOption, SearchOptions, ToggleSidebar, Workspace};
use crate::EditorView;
use crate::anim;
use super::file_undo::{Stash, Step, copy_new, remove};
use crate::editor_view::{
    CollapseCursors, Copy, Cut, Delete, MoveDown, MoveLeft, MoveLineEnd, MoveLineStart, MoveRight, MoveUp, Newline, Paste, Redo, RenameSymbol,
    SelectAll, SelectDown, SelectUp, Tab, Undo,
};
use crate::icons::{self, Icon, file_icon, icon};

/// Limit on project search matches so the UI stays light.
const SEARCH_LIMIT: usize = 5000;

/// "1 file", "3 files": a count with an English singular/plural noun (plural is just `+s`).
pub(crate) fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum SidebarView {
    Explorer,
    Search,
    Git,
    Debug,
    Extensions,
    /// "Claude Code: Sessions" / "Codex: Sessions" / "Gemini: Sessions".
    Sessions(crate::agent_view::Agent),
    /// Call/type hierarchy; no activity bar icon, opened through its commands.
    Hierarchy,
}

impl SidebarView {
    /// Key in the folder session file (`recent::Layout::sidebar`).
    pub(super) fn key(self) -> String {
        match self {
            SidebarView::Explorer => "explorer".into(),
            SidebarView::Search => "search".into(),
            SidebarView::Git => "scm".into(),
            SidebarView::Debug => "debug".into(),
            SidebarView::Extensions => "extensions".into(),
            SidebarView::Sessions(agent) => format!("sessions:{}", agent.key()),
            SidebarView::Hierarchy => "hierarchy".into(),
        }
    }

    pub(super) fn from_key(key: &str) -> Option<Self> {
        use crate::agent_view::Agent;
        [Self::Explorer, Self::Search, Self::Git, Self::Debug, Self::Extensions, Self::Sessions(Agent::Claude), Self::Sessions(Agent::Codex), Self::Sessions(Agent::Gemini), Self::Hierarchy]
            .into_iter()
            .find(|v| v.key() == key)
    }
}

struct ExplorerRow {
    entry: DirEntry,
    depth: usize,
}

/// Files/folders (absolute paths) being dragged in the explorer: that row, or all selected
/// rows if the dragged one is among them.
pub(crate) struct ExplorerDrag(pub(crate) Vec<PathBuf>);

/// Image that follows the mouse while dragging explorer rows.
struct ExplorerDragPreview {
    name: String,
    /// Where the row was grabbed; the preview's origin is the row's corner.
    grab: gpui::Point<gpui::Pixels>,
    bg: gpui::Rgba,
    fg: gpui::Rgba,
}

impl Render for ExplorerDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let label = div().px_2().py_0p5().rounded_sm().bg(self.bg).text_color(self.fg).text_size(px(12.)).child(self.name.clone());
        // Below right of the cursor, so the folder it points at stays visible.
        div().pl(self.grab.x + px(14.)).pt(self.grab.y + px(12.)).child(label)
    }
}

/// Inline rename in the explorer row (like VS Code): Enter or moving focus saves,
/// Escape cancels.
struct InlineRename {
    /// Relative to the root. For a new file/folder: the temporary row `folder/PENDING`.
    path: PathBuf,
    /// `Some(folder?)`: a temporary row for creating a new file/folder, not a rename.
    create: Option<bool>,
    input: Entity<EditorView>,
    _blur: gpui::Subscription,
}

/// Name of the temporary row when creating a new file/folder in the explorer (can't be a real file name).
const PENDING: &str = "\0";

/// Insert the new file/folder input row into the contents of `dir`: folders at the top, files after the last
/// folder (like VS Code).
fn insert_pending(entries: &mut Vec<DirEntry>, dir: &Path, folder: bool) {
    let at = if folder { 0 } else { entries.iter().take_while(|e| e.is_dir).count() };
    entries.insert(at, DirEntry { name: String::new(), path: dir.join(PENDING), is_dir: folder, ignored: false });
}

/// Part of the name selected when rename starts: without the extension for files (`.env` whole,
/// like VS Code), the whole name for folders. In chars.
fn rename_selection(name: &str, is_dir: bool) -> Range<usize> {
    let len = name.chars().count();
    match name.rfind('.') {
        Some(dot) if !is_dir && dot > 0 => 0..name[..dot].chars().count(),
        _ => 0..len,
    }
}

/// Destination when `src` is dropped onto folder `target`, or `None` if it doesn't move (its own
/// source folder, or a folder into itself/its descendants).
fn drop_destination(src: &Path, target: &Path) -> Option<PathBuf> {
    let name = src.file_name()?;
    (src.parent() != Some(target) && !target.starts_with(src)).then(|| target.join(name))
}

/// An unused destination for a copy of `src` in `dir`, like VS Code: `a.rs`, then `a copy.rs`,
/// `a copy 2.rs`, ... (folders and dotfiles without splitting off the extension).
fn copy_destination(src: &Path, dir: &Path) -> Option<PathBuf> {
    let name = src.file_name()?.to_string_lossy().into_owned();
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 && !src.is_dir() => name.split_at(dot),
        _ => (name.as_str(), ""),
    };
    std::iter::once(name.clone())
        .chain((1..).map(|n| match n {
            1 => format!("{stem} copy{ext}"),
            n => format!("{stem} copy {n}{ext}"),
        }))
        .map(|n| dir.join(n))
        .find(|p| !p.exists())
}

/// What another app left on the clipboard that can be pasted as files.
#[derive(Debug, PartialEq)]
enum Outside {
    Files(Vec<PathBuf>),
    Image(Image),
}

/// Files win over an image: apps that offer both mean the same picture, and the file has a name.
fn outside(entries: &[ClipboardEntry]) -> Option<Outside> {
    let files = entries.iter().find_map(|e| match e {
        ClipboardEntry::ExternalPaths(p) => Some(p.paths().iter().filter(|p| p.exists()).cloned().collect::<Vec<_>>()).filter(|p| !p.is_empty()),
        _ => None,
    });
    files.map(Outside::Files).or_else(|| {
        entries.iter().find_map(|e| match e {
            ClipboardEntry::Image(image) => Some(Outside::Image(image.clone())),
            _ => None,
        })
    })
}

/// Extension and contents of the file for a pasted image. Windows hands screenshots over as huge BMPs: those become PNG.
fn image_file(format: ImageFormat, bytes: Vec<u8>) -> (&'static str, Vec<u8>) {
    let mut png = Vec::new();
    if format == ImageFormat::Bmp
        && let Ok(picture) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Bmp)
        && picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_ok()
    {
        return ("png", png);
    }
    (format.extension(), bytes)
}

/// Copy a file, or a folder with its contents.
// ponytail: symlinks to folders are followed (one that points to its parent repeats until the path is too long).
pub(super) fn copy_all(src: &Path, to: &Path) -> std::io::Result<()> {
    if !src.is_dir() {
        return std::fs::copy(src, to).map(drop);
    }
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        copy_all(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Copy `srcs` into `dir` (see `Workspace::copy_paths`): the steps done, and a message per item that failed.
fn copy_into(stash: &Stash, srcs: Vec<PathBuf>, dir: &Path, replace: bool) -> (Vec<Step>, Vec<String>) {
    let (mut steps, mut errors) = (Vec::new(), Vec::new());
    for src in srcs {
        let name = shown_name(&src);
        if dir.starts_with(&src) {
            errors.push(format!("Cannot copy '{name}' into itself"));
            continue;
        }
        let replacing = replace && replaces(&src, dir);
        let Some(to) = (if replacing { Some(dir.join(&name)) } else { copy_destination(&src, dir) }) else { continue };
        let old = match replacing.then(|| stash.put_away(&to)).transpose() {
            Ok(old) => old.flatten(),
            Err(e) => {
                errors.push(format!("Failed to replace '{name}': {e}"));
                continue;
            }
        };
        match copy_new(&src, &to) {
            Ok(()) => {
                if replacing {
                    steps.push(Step::Delete { path: to.clone(), held: old });
                }
                steps.push(Step::Create { path: to, held: None });
            }
            Err(e) => {
                // The old one is restored.
                let kept = old.map_or(Ok(()), |old| stash.bring_back(&old, &to));
                errors.push(format!("Failed to copy '{name}': {e}"));
                if let Err(e) = kept {
                    errors.push(format!("Could not restore the old '{name}': {e}"));
                }
            }
        }
    }
    (steps, errors)
}

fn shown_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// One name per line, for dialogs.
fn names(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| shown_name(p)).collect::<Vec<_>>().join("\n")
}

/// Contents of a folder unrolling below it, or rolling up again.
const FOLDER_SLIDE: Duration = Duration::from_millis(180);

/// A folder being opened or closed: its content rows, which stay in `Explorer::rows` until a closing
/// folder has finished.
struct FolderSlide {
    first: usize,
    count: usize,
    opening: bool,
    start: std::time::Instant,
}

impl FolderSlide {
    /// Shown part of the contents, 0..1.
    fn open(&self) -> f32 {
        let t = anim::ease_out_cubic(self.start.elapsed().as_secs_f32() / FOLDER_SLIDE.as_secs_f32());
        if self.opening { t } else { 1. - t }
    }

    /// Offset (px) and opacity of row `i`: contents appear one after another, rows below move with them.
    fn row(&self, i: usize, open: f32, row_h: f32) -> (f32, f32) {
        match i.checked_sub(self.first) {
            None => (0., 1.),
            Some(j) if j < self.count => (0., (self.count as f32 * open - j as f32).clamp(0., 1.)),
            Some(_) => (-(self.count as f32) * row_h * (1. - open), 1.),
        }
    }
}

/// File tree: only opened folders have their contents read.
#[derive(Default)]
pub(super) struct Explorer {
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Vec<DirEntry>>,
    rows: Vec<ExplorerRow>,
    slide: Option<FolderSlide>,
    /// Folders opened/closed by the user slide (off with reduce motion).
    animate: bool,
    /// Folder a dragged file would land in (relative to the root), since when.
    drop_target: Option<(PathBuf, std::time::Instant)>,
    scroll: UniformListScrollHandle,
    /// Active file highlight that slides when switching files.
    glide: anim::ListGlide,
    renaming: Option<InlineRename>,
    /// Selected rows (relative to the root): Ctrl+click adds, Shift+click/Shift+↑↓ extends a range.
    selected: Vec<PathBuf>,
    /// Row with keyboard focus; ↑/↓ move from here.
    cursor: Option<PathBuf>,
    /// Fixed end of the Shift range.
    anchor: Option<PathBuf>,
    /// Copy/Cut result (absolute); `true` = Cut (moved on Paste, its rows dimmed).
    clipboard: Option<(Vec<PathBuf>, bool)>,
    /// Active tab file last followed by `explorer.autoReveal`.
    followed: Option<PathBuf>,
    /// Undo/redo of file operations (Ctrl+Z / Ctrl+Y while the explorer is focused).
    pub(super) history: super::file_undo::FileHistory,
    /// Paths (absolute) of the file operations running in the background, one list each; their rows are dimmed.
    working: Vec<Vec<PathBuf>>,
}

impl Explorer {
    /// Rebuild the visible rows; folders never read before are read now.
    pub(super) fn rebuild(&mut self, project: &Project) {
        self.slide = None;
        self.rows.clear();
        self.push_dir(project, PathBuf::new(), 0, false);
    }

    /// Finish a closing folder now: its contents are gone for whoever reads `rows` next.
    fn settle(&mut self, project: &Project) {
        if self.slide.as_ref().is_some_and(|s| !s.opening) {
            self.glide.reset();
            self.rebuild(project);
        }
    }

    /// `ignored`: its parent folder is gitignored, so all its contents are dimmed too.
    fn push_dir(&mut self, project: &Project, dir: PathBuf, depth: usize, ignored: bool) {
        let mut entries = self.listings.entry(dir.clone()).or_insert_with(|| project.list_dir(&dir)).clone();
        if let Some(folder) = self.renaming.as_ref().filter(|r| r.path.parent() == Some(&dir)).and_then(|r| r.create) {
            insert_pending(&mut entries, &dir, folder);
        }
        for mut entry in entries {
            entry.ignored |= ignored;
            let expand = entry.is_dir && self.expanded.contains(&entry.path);
            let (path, child_ignored) = (entry.path.clone(), entry.ignored);
            self.rows.push(ExplorerRow { entry, depth });
            if expand {
                self.push_dir(project, path, depth + 1, child_ignored);
            }
        }
    }

    /// Folder contents may have changed: reread the visible folders.
    pub(super) fn refresh(&mut self, project: &Project) {
        self.listings.clear();
        self.rebuild(project);
    }

    /// A path (absolute) changed on disk: reread only the folder containing it (and that folder
    /// itself if already read). Changes in closed folders (e.g. `target/` during a build)
    /// read nothing. A changed `.gitignore` can change `ignored` flags anywhere.
    pub(super) fn paths_changed(&mut self, project: &Project, paths: &[PathBuf]) {
        let mut stale = false;
        for rel in paths.iter().filter_map(|p| p.strip_prefix(&project.root).ok()) {
            if rel.file_name().is_some_and(|n| n == ".gitignore") {
                return self.refresh(project);
            }
            stale |= self.listings.remove(rel).is_some();
            stale |= rel.parent().is_some_and(|parent| self.listings.remove(parent).is_some());
        }
        if stale {
            self.rebuild(project);
        }
    }

    /// `from` moved to `to` (relative to the root): open folders and selections inside it follow.
    pub(super) fn moved(&mut self, from: &Path, to: &Path) {
        let map = |p: PathBuf| super::refactor::moved(&p, from, to).unwrap_or(p);
        self.expanded = self.expanded.drain().map(map).collect();
        self.selected = self.selected.drain(..).map(map).collect();
        self.cursor = self.cursor.take().map(map);
        self.anchor = self.anchor.take().map(map);
    }

    fn index(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|r| r.entry.path == path)
    }

    fn cursor_index(&self) -> Option<usize> {
        self.cursor.as_deref().and_then(|c| self.index(c))
    }

    /// Plain click or ↑/↓ without Shift: only `path` is selected.
    fn select_only(&mut self, path: PathBuf) {
        self.selected = vec![path.clone()];
        self.anchor = Some(path.clone());
        self.cursor = Some(path);
    }

    /// Ctrl+click: add/remove `path` from the selection.
    fn toggle_selected(&mut self, path: PathBuf) {
        match self.selected.iter().position(|p| *p == path) {
            Some(i) => drop(self.selected.remove(i)),
            None => self.selected.push(path.clone()),
        }
        self.anchor = Some(path.clone());
        self.cursor = Some(path);
    }

    /// Shift: all rows from the anchor to `path` (anchor not visible = start from `path`).
    fn select_to(&mut self, path: PathBuf) {
        let Some(to) = self.index(&path) else { return };
        let from = match self.anchor.as_deref().and_then(|a| self.index(a)) {
            Some(from) => from,
            None => {
                self.anchor = Some(path.clone());
                to
            }
        };
        self.selected = self.rows[from.min(to)..=from.max(to)].iter().map(|r| r.entry.path.clone()).collect();
        self.cursor = Some(path);
    }

    /// Cursor to row `i` (clamped to the last row); `extend` = Shift. The new index to scroll to.
    fn move_to(&mut self, i: usize, extend: bool) -> Option<usize> {
        let i = i.min(self.rows.len().checked_sub(1)?);
        let path = self.rows[i].entry.path.clone();
        match extend {
            true => self.select_to(path),
            false => self.select_only(path),
        }
        Some(i)
    }

    /// ↑/↓; without a cursor, start from the first/last row.
    fn move_by(&mut self, delta: isize, extend: bool) -> Option<usize> {
        let i = match self.cursor_index() {
            Some(i) => i.saturating_add_signed(delta),
            None if delta > 0 => 0,
            None => self.rows.len().checked_sub(1)?,
        };
        self.move_to(i, extend)
    }

    /// ←: close an open folder, otherwise move to the parent folder.
    fn collapse_or_parent(&mut self, project: &Project) -> Option<usize> {
        let i = self.cursor_index()?;
        let path = self.rows[i].entry.path.clone();
        if self.expanded.contains(&path) {
            self.toggle(project, path);
            return Some(i);
        }
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
        let j = self.index(parent)?;
        self.move_to(j, false)
    }

    /// →: open a closed folder, otherwise move to its first child.
    fn expand_or_child(&mut self, project: &Project) -> Option<usize> {
        let i = self.cursor_index()?;
        let row = &self.rows[i];
        if !row.entry.is_dir {
            return None;
        }
        if !self.expanded.contains(&row.entry.path) {
            let path = row.entry.path.clone();
            self.toggle(project, path);
            return Some(i);
        }
        let depth = row.depth;
        self.rows.get(i + 1).filter(|r| r.depth > depth)?;
        self.move_to(i + 1, false)
    }

    fn select_all(&mut self) {
        self.selected = self.rows.iter().map(|r| r.entry.path.clone()).collect();
    }

    /// What Delete/Copy/Cut/drag act on (relative to the root): visible selected rows, in
    /// display order, without the contents of folders that are themselves selected.
    fn targets(&self) -> Vec<PathBuf> {
        self.rows
            .iter()
            .map(|r| &r.entry.path)
            .filter(|p| self.selected.contains(p) && !p.ancestors().skip(1).any(|a| self.selected.iter().any(|s| s == a)))
            .cloned()
            .collect()
    }

    /// Target folder for Paste/new file from the keyboard: the cursor row if it is a folder, otherwise its folder.
    fn cursor_dir(&self) -> PathBuf {
        match self.cursor_index().map(|i| &self.rows[i].entry) {
            Some(e) if e.is_dir => e.path.clone(),
            Some(e) => e.path.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => PathBuf::new(),
        }
    }

    /// Open folders (relative to the root), to be stored in the folder session.
    pub(super) fn expanded_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.expanded.iter().cloned().collect();
        dirs.sort();
        dirs
    }

    /// Restore open folders from the session; ones that no longer exist are skipped.
    pub(super) fn restore_expanded(&mut self, project: &Project, dirs: Vec<PathBuf>) {
        self.expanded.extend(dirs.into_iter().filter(|d| project.root.join(d).is_dir()));
        self.rebuild(project);
    }

    fn collapse_all(&mut self, project: &Project) {
        self.expanded.clear();
        self.rebuild(project);
    }

    /// Open all parent folders of `rel` (relative to the root); its row index if any.
    fn reveal(&mut self, project: &Project, rel: &Path) -> Option<usize> {
        self.expanded.extend(rel.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).map(Path::to_path_buf));
        self.rebuild(project);
        self.rows.iter().position(|r| r.entry.path == rel)
    }

    fn toggle(&mut self, project: &Project, dir: PathBuf) {
        self.settle(project);
        let start = std::time::Instant::now();
        let first = self.index(&dir).map(|i| i + 1).filter(|_| self.animate);
        // The active file's highlight moves with its row instead of gliding on its own.
        self.glide.reset();
        if self.expanded.remove(&dir) {
            let count = first.map_or(0, |i| self.rows[i..].iter().take_while(|r| r.depth > self.rows[i - 1].depth).count());
            if let Some(first) = first.filter(|_| count > 0) {
                self.slide = Some(FolderSlide { first, count, opening: false, start });
                return;
            }
            return self.rebuild(project);
        }
        self.expanded.insert(dir);
        let before = self.rows.len();
        self.rebuild(project);
        let count = self.rows.len().saturating_sub(before);
        self.slide = first.filter(|_| count > 0).map(|first| FolderSlide { first, count, opening: true, start });
    }
}

/// Sets its flag when dropped.
struct StopOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(super) struct ProjectSearch {
    pub(super) query: Entity<EditorView>,
    pub(super) replace: Entity<EditorView>,
    pub(super) options: SearchOptions,
    results: Vec<FileMatches>,
    /// Result list rows: (file index, match index; `None` = file title).
    rows: Vec<(usize, Option<usize>)>,
    status: String,
    /// (pattern, options) of the last search, so cursor moves in the input don't search again.
    last: Option<(String, SearchOptions)>,
    task: Option<Task<()>>,
}

impl ProjectSearch {
    pub(super) fn new(query: Entity<EditorView>, replace: Entity<EditorView>) -> Self {
        Self {
            query,
            replace,
            options: SearchOptions::default(),
            results: Vec::new(),
            rows: Vec::new(),
            status: String::new(),
            last: None,
            task: None,
        }
    }

    pub(super) fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.query.focus_handle(cx).is_focused(window) || self.replace.focus_handle(cx).is_focused(window)
    }

    fn compiled(&self, cx: &App) -> Option<Result<Query, String>> {
        self.options.query(&self.query.read(cx).text())
    }
}

impl Workspace {
    /// Side bar row height (`workbench.sideBar.fontSize`/`iconSize`, see `Settings::sidebar_metrics`).
    pub(super) fn sidebar_row(&self) -> f32 {
        self.settings.sidebar_metrics().2
    }

    /// File/folder icon size in the side bar (`workbench.sideBar.iconSize`).
    pub(super) fn sidebar_icon(&self) -> f32 {
        self.settings.sidebar_metrics().1
    }

    pub(super) fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        if !self.sidebar_visible {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    pub(super) fn show_sidebar(&mut self, view: SidebarView, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.sidebar_view = view;
        cx.notify();
    }

    /// Ctrl+Shift+G: open Source Control and focus the commit message.
    pub(super) fn show_scm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_sidebar(SidebarView::Git, cx);
        window.focus(&self.git.message.focus_handle(cx), cx);
    }

    /// Ctrl+Shift+F / Ctrl+Shift+H: open the search panel, filled from a single-line selection.
    pub(super) fn find_in_files(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_sidebar(SidebarView::Search, cx);
        if let Some(view) = self.active_view() {
            let selected = view.read(cx).editor.selected_text();
            if !selected.is_empty() && !selected.contains('\n') {
                self.project_search.query.update(cx, |q, cx| q.set_text(&selected, cx));
            }
        }
        let search = &self.project_search;
        let target = if replace && !search.query.read(cx).text().is_empty() { &search.replace } else { &search.query };
        target.update(cx, |t, cx| t.select_all(cx));
        window.focus(&target.focus_handle(cx), cx);
    }

    /// Run the project search in the background (with a short delay so fast typing
    /// doesn't trigger many searches). The old task is cancelled when replaced.
    pub(super) fn run_project_search(&mut self, force: bool, cx: &mut Context<Self>) {
        let search = &mut self.project_search;
        let key = (search.query.read(cx).text(), search.options);
        if !force && search.last.as_ref() == Some(&key) {
            return;
        }
        search.last = Some(key);
        search.task = None;
        let query = match search.compiled(cx) {
            None => {
                search.results.clear();
                search.rows.clear();
                search.status.clear();
                return cx.notify();
            }
            Some(Err(e)) => {
                search.status = e;
                return cx.notify();
            }
            Some(Ok(query)) => query,
        };
        let Some(project) = self.project.clone() else {
            search.status = "Open a folder first to search the project.".into();
            return cx.notify();
        };
        search.status = "Searching…".into();
        search.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            // Dropping this task (a newer query, or the search cleared) also stops the scan it started.
            let stop = StopOnDrop(Default::default());
            let cancel = stop.0.clone();
            let results = cx.background_executor().spawn(async move { project.search(&query, SEARCH_LIMIT, &cancel) }).await;
            this.update(cx, |this, cx| this.set_search_results(results, cx)).ok();
        }));
        cx.notify();
    }

    fn set_search_results(&mut self, results: Vec<FileMatches>, cx: &mut Context<Self>) {
        let search = &mut self.project_search;
        search.rows = search_rows(&results);
        search.status = search_status(&results);
        search.results = results;
        cx.notify();
    }

    /// Context menu of a search result row (file title or a single match).
    pub(super) fn search_result_menu(&self, row: usize) -> Vec<MenuEntry> {
        let (Some(project), Some(&(file, m))) = (&self.project, self.project_search.rows.get(row)) else { return Vec::new() };
        let result = &self.project_search.results[file];
        let path = project.root.join(&result.path);
        let mut entries = vec![item(if m.is_some() { "Open" } else { "Open File" }, None, move |this, window, cx| {
            this.open_search_result(row, window, cx)
        })];
        let side = path.clone();
        entries.push(item("Open to the Side", None, move |this, window, cx| this.open_to_side(side.clone(), window, cx)));
        entries.push(None);
        match m {
            Some(m) => entries.push(super::context_menu::copy_item("Copy", result.matches[m].text.trim().to_string())),
            None => entries.extend(self.path_items(&path)),
        }
        entries.extend([
            None,
            item("Dismiss", None, move |this, _, cx| {
                let search = &mut this.project_search;
                if let Some(&(file, m)) = search.rows.get(row) {
                    dismiss(&mut search.results, file, m);
                    search.rows = search_rows(&search.results);
                    search.status = search_status(&search.results);
                    cx.notify();
                }
            }),
        ]);
        entries
    }

    fn open_search_result(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = &self.project else { return };
        let (file, m) = self.project_search.rows[row];
        let result = &self.project_search.results[file];
        let path = project.root.join(&result.path);
        let target = m.map(|m| result.matches[m].clone());
        self.open_path(path.clone(), window, cx);
        let (Some(m), Some(view)) = (target, self.active_view()) else { return };
        if view.read(cx).editor.path().as_ref() != Some(&path) {
            return;
        }
        view.update(cx, |view, cx| {
            let buffer = view.editor.buffer();
            let range = buffer.point_to_offset(m.line, m.cols.start)..buffer.point_to_offset(m.line, m.cols.end);
            drop(buffer);
            view.select_with_highlight(range.clone(), range, cx);
        });
    }

    fn replace_in_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = &self.project_search;
        let (Some(project), Some(Ok(query))) = (&self.project, search.compiled(cx)) else { return };
        let replace = search.replace.read(cx).text();
        let files: Vec<PathBuf> = search.results.iter().map(|f| project.root.join(&f.path)).collect();
        let total: usize = search.results.iter().map(|f| f.matches.len()).sum();
        if files.is_empty() {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Replace {} in {}?", plural(total, "occurrence"), plural(files.len(), "file")),
            Some("Open files are changed in the editor (unsaved); other files are written to disk directly."),
            &["Replace", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.replace_in_files(files, &query, &replace, cx)).ok();
            }
        })
        .detach();
    }

    fn replace_in_files(&mut self, files: Vec<PathBuf>, query: &Query, replace: &str, cx: &mut Context<Self>) {
        let views = self.views();
        let mut failed = Vec::new();
        for path in files {
            if let Some(view) = views.iter().find(|v| v.read(cx).editor.path().as_ref() == Some(&path)) {
                view.update(cx, |view, cx| view.replace_all(query, replace, cx));
                continue;
            }
            let result = std::fs::read_to_string(&path).and_then(|text| {
                // Through the Editor so the file's line endings and BOM stay the same.
                let mut editor = Editor::from_text(&text);
                editor.replace_all(query, replace);
                platform::write_atomic(&path, editor.buffer().to_text().as_bytes())
            });
            if let Err(e) = result {
                failed.push(format!("{} ({e})", path.display()));
            }
        }
        if !failed.is_empty() {
            self.show_message(format!("Failed to replace in: {}", failed.join(", ")), cx);
        }
        self.run_project_search(true, cx);
    }

    // ---------- render ----------

    pub(super) fn render_sidebar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let (title, content) = match self.sidebar_view {
            SidebarView::Explorer => ("EXPLORER", self.render_explorer(cx)),
            SidebarView::Search => ("SEARCH", self.render_search(window, cx)),
            SidebarView::Git => ("SOURCE CONTROL", self.render_scm(window, cx)),
            SidebarView::Debug => ("RUN AND DEBUG", self.render_debug(window, cx)),
            SidebarView::Extensions => ("EXTENSIONS", self.render_extensions(cx)),
            SidebarView::Sessions(crate::agent_view::Agent::Claude) => ("CLAUDE CODE: SESSIONS", self.render_sessions(crate::agent_view::Agent::Claude, window, cx)),
            SidebarView::Sessions(crate::agent_view::Agent::Codex) => ("CODEX: SESSIONS", self.render_sessions(crate::agent_view::Agent::Codex, window, cx)),
            SidebarView::Sessions(crate::agent_view::Agent::Gemini) => ("GEMINI: SESSIONS", self.render_sessions(crate::agent_view::Agent::Gemini, window, cx)),
            SidebarView::Hierarchy => (self.hierarchy_title(), self.render_hierarchy(cx)),
        };
        let actions = match (self.sidebar_view, self.project.is_some()) {
            (SidebarView::Explorer, true) => vec![
                self.icon_button("sb-new-file", Icon::NewFile, "New File…".into(), cx, |this, window, cx| this.new_path_from_header(false, window, cx)),
                self.icon_button("sb-new-folder", Icon::NewFolder, "New Folder…".into(), cx, |this, window, cx| this.new_path_from_header(true, window, cx)),
                self.icon_button("sb-reveal", Icon::Locate, "Reveal Active File in Explorer".into(), cx, |this, _, cx| match this.active_file(cx) {
                    Some(path) => this.reveal_in_explorer(&path, cx),
                    None => this.show_message("The active editor has no file to reveal".into(), cx),
                }),
                self.icon_button("sb-refresh", Icon::Refresh, "Refresh Explorer".into(), cx, |this, _, cx| {
                    if let Some(project) = &this.project {
                        this.explorer.refresh(project);
                    }
                    cx.notify();
                }),
                self.icon_button("sb-collapse", Icon::Collapse, "Collapse Folders in Explorer".into(), cx, |this, _, cx| {
                    if let Some(project) = &this.project {
                        this.explorer.collapse_all(project);
                    }
                    cx.notify();
                }),
            ],
            (SidebarView::Search, true) => vec![self.icon_button(
                "sb-search-refresh",
                Icon::Refresh,
                "Refresh".into(),
                cx,
                |this, _, cx| this.run_project_search(true, cx),
            )],
            (SidebarView::Extensions, _) => self.extensions_actions(cx),
            (SidebarView::Sessions(agent), _) => self.sessions_actions(agent, cx),
            (SidebarView::Hierarchy, _) => self.hierarchy_actions(cx),
            _ => Vec::new(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.color("sideBar.background"))
            .text_color(self.color("sideBar.foreground"))
            .text_size(px(self.settings.sidebar_metrics().0))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(35.))
                    .pl_4()
                    .pr_2()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.color("sideBarTitle.foreground"))
                            .child(title),
                    )
                    .child(div().flex().gap(px(2.)).children(actions)),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().child(content))
    }

    fn render_explorer(&self, cx: &Context<Self>) -> AnyElement {
        let Some(project) = &self.project else {
            let button_bg = self.color("button.background");
            let button_hover = self.color("button.hoverBackground");
            return div()
                .px_4()
                .pt_2()
                .flex()
                .flex_col()
                .gap_3()
                .text_color(self.color("descriptionForeground"))
                .child("No folder opened.")
                .child(
                    div()
                        .id("open-folder")
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .h(px(30.))
                        .rounded_md()
                        .cursor_pointer()
                        .bg(button_bg)
                        .hover(move |s| s.bg(button_hover))
                        .active(|s| s.opacity(0.85))
                        .text_color(self.color("button.foreground"))
                        .font_weight(FontWeight::MEDIUM)
                        .child(icon(Icon::FolderOpen, 15., self.color("button.foreground")))
                        .child("Open Folder")
                        .on_click(cx.listener(|this, _, window, cx| this.open_folder_action(&super::OpenFolder, window, cx))),
                )
                .into_any_element();
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_1()
            .h(px(self.sidebar_row()))
            .text_size(px(11.))
            .font_weight(FontWeight::BOLD)
            .text_color(self.color("sideBarSectionHeader.foreground"))
            .child(icon(Icon::ChevronDown, 14., self.color("icon.foreground")))
            .child(project.name().to_uppercase());
        let list = uniform_list(
            "explorer",
            self.explorer.rows.len(),
            cx.processor(|this, range: Range<usize>, window, cx| {
                let active = this.active_view().and_then(|v| v.read(cx).editor.path());
                let root = this.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
                let rel = active.as_deref().and_then(|a| a.strip_prefix(&root).ok());
                let current = rel.and_then(|rel| this.explorer.rows.iter().position(|r| !r.entry.is_dir && r.entry.path == rel));
                let glide = this.explorer.glide.span(current, cx.reduce_motion(), window);
                let selection = this.color("list.activeSelectionBackground");
                let guide = this.color("tree.indentGuidesStroke");
                let muted = this.color("icon.foreground");
                let folder = this.color("focusBorder");
                let pressed = this.color("list.inactiveSelectionBackground");
                let drop_bg = this.color("list.dropBackground");
                // `workbench.tree.indent` and `workbench.tree.renderIndentGuides`.
                let indent_w = this.settings.tree_indent.clamp(4., 40.);
                let (font, icon_size, row_h) = this.settings.sidebar_metrics();
                let guides = this.settings.tree_indent_guides.clone();
                let focused = this.explorer_focus.is_focused(window);
                let selection_bg = this.color(if focused { "list.activeSelectionBackground" } else { "list.inactiveSelectionBackground" });
                let targets: Vec<PathBuf> = this.explorer.targets().into_iter().map(|p| root.join(p)).collect();
                let cut: &[PathBuf] = match &this.explorer.clipboard {
                    Some((paths, true)) => paths,
                    _ => &[],
                };
                let open = this.explorer.slide.as_ref().map_or(1., FolderSlide::open);
                // The target folder's icon swells (and opens) while a file is dragged over it.
                let swell = this.explorer.drop_target.as_ref().map_or(0., |(_, since)| {
                    let t = since.elapsed().as_secs_f32() / 0.2;
                    if t < 1. && !cx.reduce_motion() {
                        this.animate(window);
                    }
                    if cx.reduce_motion() { 1. } else { anim::ease_out_back(t) }
                });
                range
                    .map(|i| {
                        let row = &this.explorer.rows[i];
                        let (offset, alpha) = this.explorer.slide.as_ref().map_or((0., 1.), |s| s.row(i, open, row_h));
                        let entry = &row.entry;
                        let change = this.git.decoration(&root.join(&entry.path));
                        let selected = current == Some(i);
                        let picked = this.explorer.selected.contains(&entry.path);
                        let abs = root.join(&entry.path);
                        // What gets dragged: all selected rows if this row is one of them.
                        let dragged = if picked && targets.contains(&abs) { targets.clone() } else { vec![abs.clone()] };
                        let expanded = entry.is_dir && this.explorer.expanded.contains(&entry.path);
                        let drop = this.explorer.drop_target.as_ref().map(|(dir, _)| dir);
                        let target = entry.is_dir && drop == Some(&entry.path);
                        let inside = drop.is_some_and(|dir| entry.path.starts_with(dir));
                        let icon_size = if target { icon_size + 4. * swell } else { icon_size };
                        let glyph = match entry.is_dir {
                            // The icon theme provides an image and color per folder name (`src`, `app`, ...).
                            true => {
                                let name = entry.path.file_name().map_or_else(Default::default, |n| n.to_string_lossy());
                                match icons::folder_icon(&name, expanded || target) {
                                    Some(themed) => themed.element(icon_size),
                                    None => icon(if expanded || target { Icon::FolderOpen } else { Icon::Folder }, icon_size.min(15. + 4. * swell), folder).into_any_element(),
                                }
                            }
                            false => file_icon(&entry.path).element(icon_size),
                        };
                        let indent = 8. + indent_w * row.depth as f32;
                        // Id from the path (not the row index) so the chevron animation stays with
                        // the same folder when rows above it are added/removed.
                        div()
                            .id(SharedString::from(entry.path.to_string_lossy().into_owned()))
                            .relative()
                            .cursor_pointer()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .h(px(row_h))
                            .pl(px(indent))
                            .pr_2()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .when(picked && !selected, |d| d.bg(selection_bg))
                            .top(px(offset))
                            .opacity(if cut.contains(&abs) || this.explorer.working.iter().flatten().any(|p| abs.starts_with(p)) { 0.5 * alpha } else { alpha })
                            // Everything in the folder a dragged file would land in, like VS Code.
                            .when(inside, |d| d.bg(drop_bg))
                            .children(
                                anim::glide_highlight(glide, i, row_h, 0., 0., selection, this.color("focusBorder")),
                            )
                            // Border of the keyboard cursor row, only while the explorer is focused.
                            .when(focused && this.explorer.cursor.as_ref() == Some(&entry.path), |d| {
                                d.child(div().absolute().inset_0().border_1().border_color(folder))
                            })
                            .children((0..row.depth).filter(|_| guides != "none").map(|d| {
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(8. + indent_w * d as f32 + 7.))
                                    .w(px(1.))
                                    .bg(guide)
                                    .when(guides == "onHover", |d| d.opacity(0.).group_hover("explorer", |s| s.opacity(1.)))
                            }))
                            .map(|d| match entry.is_dir {
                                // The chevron rotates 90° when the folder opens/closes.
                                true => d.child(icon(Icon::ChevronRight, 14., muted).with_spring(
                                    "chevron",
                                    SpringAnimation::new(anim::SPRING).to(expanded),
                                    |svg, phase| {
                                        svg.with_transformation(Transformation::rotate(radians(
                                            phase.0 * std::f32::consts::FRAC_PI_2,
                                        )))
                                    },
                                )),
                                false => d.child(div().w(px(14.)).flex_none()),
                            })
                            // A fixed slot: the name stays put while the icon swells.
                            .child(match target {
                                true => {
                                    let (_, slot, _) = this.settings.sidebar_metrics();
                                    let out = px((slot - icon_size) / 2.);
                                    div().relative().flex_none().size(px(slot)).child(div().absolute().top(out).left(out).child(glyph)).into_any_element()
                                }
                                false => glyph,
                            })
                            .child(match this.explorer.renaming.as_ref().filter(|r| r.path == entry.path) {
                                Some(r) => div()
                                    .flex_1()
                                    .min_w_0()
                                    .border_1()
                                    .border_color(folder)
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_action(cx.listener(|this, _: &Newline, window, cx| {
                                        this.finish_inline_rename(true, window, cx);
                                        window.focus(&this.explorer_focus, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| {
                                        this.finish_inline_rename(false, window, cx);
                                        window.focus(&this.explorer_focus, cx);
                                    }))
                                    .child(r.input.clone()),
                                None => div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(entry.ignored && !selected, |d| d.text_color(this.color("gitDecoration.ignoredResourceForeground")))
                                    .when_some(change.filter(|_| !selected), |d, c| d.text_color(this.change_color(c)))
                                    .child(entry.name.clone()),
                            })
                            // Git status letter for files, a dot for folders whose contents changed.
                            .when_some(change, |d, c| {
                                let mark = if entry.is_dir { "•" } else { c.letter() };
                                d.child(div().flex_none().text_size(px(font - 2.)).text_color(this.change_color(c)).child(mark))
                            })
                            .map(|d| match selected {
                                true => d.text_color(this.color("list.activeSelectionForeground")),
                                false => d.hover(|s| s.bg(this.color("list.hoverBackground"))).active(move |s| s.bg(pressed)),
                            })
                            .on_click({
                                // A path, not an index: rows can shift if the watcher refreshes
                                // the list between render and click.
                                let (path, is_dir) = (entry.path.clone(), entry.is_dir);
                                cx.listener(move |this, e: &ClickEvent, window, cx| this.explorer_click(path.clone(), is_dir, e, window, cx))
                            })
                            .on_drag(ExplorerDrag(dragged), {
                                let (bg, fg) = (this.color("list.activeSelectionBackground"), this.color("list.activeSelectionForeground"));
                                move |drag: &ExplorerDrag, grab, _, cx| {
                                    let name = match drag.0.as_slice() {
                                        [one] => one.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                                        many => plural(many.len(), "item"),
                                    };
                                    cx.new(|_| ExplorerDragPreview { name, grab, bg, fg })
                                }
                            })
                            .drag_over::<ExplorerDrag>(move |s, _, _, _| s.bg(drop_bg))
                            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                            .map(|d| {
                                // Dropped on a folder: into that folder; on a file: into that file's folder.
                                let target = match entry.is_dir {
                                    true => root.join(&entry.path),
                                    false => root.join(entry.path.parent().unwrap_or(Path::new(""))),
                                };
                                let outside = target.clone();
                                d.on_drop(cx.listener(move |this, drag: &ExplorerDrag, window, cx| this.move_paths(drag.0.clone(), target.clone(), true, window, cx)))
                                    // Files from outside Tubruk (Windows Explorer, etc.) are copied.
                                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| this.drop_outside(paths.paths().to_vec(), outside.clone(), window, cx)))
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                {
                                    let rel = entry.path.clone();
                                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        window.focus(&this.explorer_focus, cx);
                                        // Like VS Code: right-clicking outside the selection selects only that row.
                                        if !this.explorer.selected.contains(&rel) {
                                            this.explorer.select_only(rel.clone());
                                        }
                                        let Some(root) = this.project.as_ref().map(|p| p.root.clone()) else { return };
                                        this.open_context_menu(Target::Explorer(Some(root.join(&rel))), e.position, cx);
                                    })
                                },
                            )
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.explorer.scroll)
        .on_drag_move(cx.listener(|this, e: &gpui::DragMoveEvent<ExplorerDrag>, _, cx| this.explorer_drag_over(e.event.position, e.bounds, cx)))
        .on_drag_move(cx.listener(|this, e: &gpui::DragMoveEvent<ExternalPaths>, _, cx| this.explorer_drag_over(e.event.position, e.bounds, cx)))
        .flex_1();
        // Explorer keys: the same editor actions (the `Explorer` context in `CONTEXT_KEYS`).
        fn nav<A: gpui::Action>(cx: &Context<Workspace>, f: fn(&mut Explorer, &Project) -> Option<usize>) -> impl Fn(&A, &mut Window, &mut App) + 'static {
            cx.listener(move |this, _: &A, window, cx| this.explorer_nav(f, window, cx))
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .group("explorer")
            // Dropped from outside onto the empty area: into the project folder. Rows have their own handler
            // which wins (the drop stops at the innermost handler).
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let Some(root) = this.project.as_ref().map(|p| p.root.clone()) else { return };
                this.drop_outside(paths.paths().to_vec(), root, window, cx)
            }))
            .key_context("Explorer")
            .track_focus(&self.explorer_focus)
            .on_action::<MoveUp>(nav(cx, |e, _| e.move_by(-1, false)))
            .on_action::<MoveDown>(nav(cx, |e, _| e.move_by(1, false)))
            .on_action::<SelectUp>(nav(cx, |e, _| e.move_by(-1, true)))
            .on_action::<SelectDown>(nav(cx, |e, _| e.move_by(1, true)))
            .on_action::<MoveLineStart>(nav(cx, |e, _| e.move_to(0, false)))
            .on_action::<MoveLineEnd>(nav(cx, |e, _| e.move_to(usize::MAX, false)))
            .on_action::<MoveLeft>(nav(cx, Explorer::collapse_or_parent))
            .on_action::<MoveRight>(nav(cx, Explorer::expand_or_child))
            .on_action::<SelectAll>(nav(cx, |e, _| {
                e.select_all();
                None
            }))
            .on_action::<CollapseCursors>(nav(cx, |e, _| {
                e.selected.clear();
                None
            }))
            .on_action(cx.listener(|this, _: &Newline, window, cx| this.explorer_key(window, cx, Self::explorer_open)))
            .on_action(cx.listener(|this, _: &RenameSymbol, window, cx| {
                this.explorer_key(window, cx, |this, window, cx| {
                    let (Some(root), Some(cursor)) = (this.project.as_ref().map(|p| p.root.clone()), this.explorer.cursor.clone()) else { return };
                    this.start_inline_rename(root.join(cursor), window, cx);
                })
            }))
            .on_action(cx.listener(|this, _: &Delete, window, cx| {
                this.explorer_key(window, cx, |this, window, cx| {
                    let paths = this.explorer_targets();
                    this.delete_paths(paths, false, window, cx);
                })
            }))
            .on_action(cx.listener(|this, _: &DeletePermanently, window, cx| {
                this.explorer_key(window, cx, |this, window, cx| {
                    let paths = this.explorer_targets();
                    this.delete_paths(paths, true, window, cx);
                })
            }))
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.explorer_key(window, cx, |this, window, cx| this.explorer_undo(false, window, cx))))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.explorer_key(window, cx, |this, window, cx| this.explorer_undo(true, window, cx))))
            .on_action(cx.listener(|this, _: &Copy, window, cx| this.explorer_key(window, cx, |this, _, cx| this.explorer_copy(false, cx))))
            .on_action(cx.listener(|this, _: &Cut, window, cx| this.explorer_key(window, cx, |this, _, cx| this.explorer_copy(true, cx))))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                this.explorer_key(window, cx, |this, window, cx| {
                    let Some(root) = this.project.as_ref().map(|p| p.root.clone()) else { return };
                    let dir = root.join(this.explorer.cursor_dir());
                    this.paste_paths(dir, window, cx);
                })
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| window.focus(&this.explorer_focus, cx)))
            // Dropped outside the rows: move to the project folder.
            .on_drop({
                let root = project.root.clone();
                cx.listener(move |this, drag: &ExplorerDrag, window, cx| this.move_paths(drag.0.clone(), root.clone(), true, window, cx))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.explorer_focus, cx);
                    this.open_context_menu(Target::Explorer(None), e.position, cx)
                }),
            )
            .child(header)
            .child(list)
            .child(self.render_timeline(cx))
            .into_any_element()
    }

    /// Context menu of explorer row `path` (absolute), or the empty area (`None`: the project folder).
    pub(super) fn explorer_menu(&self, path: Option<PathBuf>) -> Vec<MenuEntry> {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else { return Vec::new() };
        let target = path.clone().unwrap_or_else(|| root.clone());
        // Target folder for new files/folders and the terminal: the folder row itself, or the parent of a file row.
        let dir = if target.is_dir() { target.clone() } else { target.parent().map_or_else(|| root.clone(), Path::to_path_buf) };
        let (d1, d2, d3) = (dir.clone(), dir.clone(), dir);
        let mut entries = Vec::new();
        if let Some(file) = path.clone().filter(|p| p.is_file()) {
            entries.push(item("Open to the Side", None, move |this, window, cx| this.open_to_side(file.clone(), window, cx)));
        }
        entries.push(item("Open in Integrated Terminal", None, move |this, window, cx| {
            this.spawn_terminal_in(None, false, Some(d3.clone()), cx);
            this.show_panel(super::panel::PanelTab::Terminal, window, cx);
        }));
        entries.push(super::context_menu::reveal_in_os_item(&target));
        let d4 = d1.clone();
        entries.extend([
            None,
            item("New File…", None, move |this, window, cx| this.start_inline_create(d1.clone(), false, window, cx)),
            item("New Folder…", None, move |this, window, cx| this.start_inline_create(d2.clone(), true, window, cx)),
            None,
        ]);
        if path.is_some() {
            entries.push(item("Cut", Some(format!("{}X", crate::secondary_prefix())), |this, _, cx| this.explorer_copy(true, cx)));
            entries.push(item("Copy", Some(format!("{}C", crate::secondary_prefix())), |this, _, cx| this.explorer_copy(false, cx)));
        }
        entries.push(item("Paste", Some(format!("{}V", crate::secondary_prefix())), move |this, window, cx| this.paste_paths(d4.clone(), window, cx)));
        entries.push(None);
        entries.extend(self.path_items(&target));
        match path {
            Some(path) => {
                let p1 = path.clone();
                entries.extend([
                    None,
                    item("Rename…", Some("F2".into()), move |this, window, cx| this.start_inline_rename(p1.clone(), window, cx)),
                    item("Delete", Some("Delete".into()), move |this, window, cx| {
                        let paths = this.explorer_targets();
                        this.delete_paths(paths, false, window, cx)
                    }),
                ]);
            }
            None => entries.extend([
                None,
                item("Refresh Explorer", None, |this, _, cx| {
                    if let Some(project) = this.project.clone() {
                        this.explorer.refresh(&project);
                        cx.notify();
                    }
                }),
                item("Collapse Folders in Explorer", None, |this, _, cx| {
                    if let Some(project) = this.project.clone() {
                        this.explorer.collapse_all(&project);
                        cx.notify();
                    }
                }),
            ]),
        }
        entries
    }

    /// Show `path` (absolute) in the explorer: its parent folders are opened and its row scrolled to the center.
    pub(super) fn reveal_in_explorer(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        let Ok(rel) = path.strip_prefix(&project.root) else { return };
        if let Some(i) = self.explorer.reveal(&project, rel) {
            self.explorer.scroll.scroll_to_item(i, ScrollStrategy::Center);
        }
        self.show_sidebar(SidebarView::Explorer, cx);
    }

    /// The active tab's file (editor or asset), absolute path.
    fn active_file(&self, cx: &App) -> Option<PathBuf> {
        match self.pane(self.active).active_item() {
            Some(super::Item::Asset(a)) => Some(a.read(cx).path().to_path_buf()),
            _ => self.active_view().and_then(|v| v.read(cx).editor.path()),
        }
    }

    /// `explorer.autoReveal`: called every render, the explorer follows the active tab's file when it changes.
    pub(super) fn sync_explorer_reveal(&mut self, cx: &App) {
        if !self.settings.explorer_auto_reveal {
            return;
        }
        let path = self.active_file(cx);
        if path == self.explorer.followed {
            return;
        }
        self.explorer.followed = path.clone();
        let Some(project) = self.project.clone() else { return };
        let Some(rel) = path.as_deref().and_then(|p| p.strip_prefix(&project.root).ok()) else { return };
        if let Some(i) = self.explorer.reveal(&project, rel) {
            // Only scrolled if the row is off screen (a click in the explorer doesn't shift the list).
            self.explorer.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    /// New File/New Folder buttons in the explorer header: in the cursor row's folder, or the root.
    fn new_path_from_header(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else { return };
        let dir = root.join(self.explorer.cursor_dir());
        self.start_inline_create(dir, folder, window, cx);
    }

    /// New file or folder `name` in `dir` from the explorer menu; a file is opened immediately.
    pub(super) fn create_path(&mut self, dir: &Path, name: &str, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = new_path(dir, name) else {
            return self.show_message("Enter a valid file or folder name".into(), cx);
        };
        if path.exists() {
            return self.show_message(format!("A file or folder {} already exists", path.display()), cx);
        }
        // Topmost parent folder created along the way (`a/b.rs`): that is what gets removed on undo.
        let top = path.ancestors().take_while(|a| !a.exists()).last().map_or_else(|| path.clone(), Path::to_path_buf);
        let created = match folder {
            true => std::fs::create_dir_all(&path),
            false => path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, "")),
        };
        if let Err(e) = created {
            return self.show_message(format!("Failed to create {}: {e}", path.display()), cx);
        }
        self.explorer.history.record(vec![Step::Create { path: top, held: None }]);
        if let Some(project) = self.project.clone() {
            self.explorer.refresh(&project);
        }
        if !folder {
            self.open_path(path, window, cx);
        }
        cx.notify();
    }

    /// Run a file operation on `paths` in the background: big folders take a while, and the window must stay alive.
    /// `None` if another folder was opened in the meantime.
    fn file_work<T: Send + 'static>(&mut self, paths: Vec<PathBuf>, work: impl FnOnce(&Stash) -> T + Send + 'static, cx: &mut Context<Self>) -> Task<Option<T>> {
        let stash = self.explorer.history.stash.clone();
        self.explorer.working.push(paths.clone());
        cx.notify();
        let running = cx.background_executor().spawn({
            let stash = stash.clone();
            async move { work(&stash) }
        });
        cx.spawn(async move |this, cx| {
            let result = running.await;
            this.update(cx, |this, cx| {
                if !Arc::ptr_eq(&this.explorer.history.stash, &stash) {
                    return None;
                }
                if let Some(i) = this.explorer.working.iter().position(|w| *w == paths) {
                    this.explorer.working.remove(i);
                }
                cx.notify();
                Some(result)
            })
            .ok()
            .flatten()
        })
    }

    /// Undo (or redo) the last file operation in the explorer.
    fn explorer_undo(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        // The running operation is the last one, but isn't in the history yet.
        if !self.explorer.working.is_empty() {
            return self.show_message("Wait until the running file operation is done".into(), cx);
        }
        let Some(mut op) = self.explorer.history.take(!redo) else { return };
        let failed = move |e: String| format!("Could not {} file operation: {e}", if redo { "redo" } else { "undo" });
        // Rename/move within the project: tabs that have the file open move with it.
        if let [Step::Rename { from, to }] = op.as_slice() {
            let (from, to) = if redo { (from.clone(), to.clone()) } else { (to.clone(), from.clone()) };
            match self.apply_op(super::refactor::EditOp::Rename { from, to, overwrite: false, ignore: false }, window, cx) {
                Ok(()) => self.explorer.history.done(op, !redo),
                Err(e) => self.show_message(failed(e), cx),
            }
            return self.refresh_explorer(cx);
        }
        let mut paths = Vec::new();
        for step in &op {
            let (path, vanish) = match step {
                Step::Rename { .. } => continue,
                Step::Delete { path, .. } => (path, redo),
                Step::Create { path, .. } => (path, !redo),
            };
            if vanish {
                self.close_tabs_under(path, window, cx);
            }
            paths.push(path.clone());
        }
        let work = self.file_work(
            paths,
            move |stash| {
                let result = stash.run(&mut op, !redo);
                (op, result)
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let Some((op, result)) = work.await else { return };
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.explorer.history.done(op, !redo),
                    Err(e) => this.show_message(failed(e.to_string()), cx),
                }
                this.refresh_explorer(cx);
            })
            .ok();
        })
        .detach();
    }

    fn refresh_explorer(&mut self, cx: &mut Context<Self>) {
        if let Some(project) = self.project.clone() {
            self.explorer.refresh(&project);
        }
        cx.notify();
    }

    /// Delete files/folders from the explorer, after confirmation: to the Recycle Bin (Ctrl+Z brings them back), or
    /// for good with `permanent`.
    fn delete_paths(&mut self, paths: Vec<PathBuf>, permanent: bool, window: &mut Window, cx: &mut Context<Self>) {
        let verb = if permanent { "permanently delete" } else { "delete" };
        let message = match paths.as_slice() {
            [] => return,
            [path] => format!("Are you sure you want to {verb} '{}'{}?", shown_name(path), if path.is_dir() { " and its contents" } else { "" }),
            many => format!("Are you sure you want to {verb} the following {}?", plural(many.len(), "item")),
        };
        let (one, bin) = (paths.len() == 1, platform::trash::NAME);
        let note = match permanent {
            true => "This action is irreversible!".to_string(),
            false => format!("You can restore {} from the {bin}, or with Undo ({}Z) in the Explorer.", if one { "it" } else { "them" }, crate::secondary_prefix()),
        };
        let detail = if one { note } else { format!("{}\n\n{note}", names(&paths)) };
        let button = if permanent { "Delete Permanently" } else { "Delete" };
        let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[button, "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.delete_confirmed(paths, permanent, window, cx)).ok();
            }
        })
        .detach();
    }

    /// Items the Recycle Bin doesn't take (network drive, too big, in use) are offered to be deleted for good.
    fn delete_confirmed(&mut self, paths: Vec<PathBuf>, permanent: bool, window: &mut Window, cx: &mut Context<Self>) {
        for path in &paths {
            self.close_tabs_under(path, window, cx);
        }
        self.explorer.selected.clear();
        let targets = paths.clone();
        let work = self.file_work(
            paths,
            move |_| {
                let (mut steps, mut failed) = (Vec::new(), Vec::new());
                for path in targets.into_iter().filter(|p| p.symlink_metadata().is_ok()) {
                    let result = if permanent { remove(&path).map(|()| None) } else { platform::trash::put(&path) };
                    match result {
                        Ok(_) if permanent => {}
                        Ok(held) => steps.push(Step::Delete { path, held }),
                        Err(e) => failed.push((path, e.to_string())),
                    }
                }
                (steps, failed)
            },
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let Some((steps, failed)) = work.await else { return };
            let answer = this.update_in(cx, |this, window, cx| {
                this.explorer.history.record(steps);
                this.refresh_explorer(cx);
                let (_, error) = failed.first()?;
                let paths: Vec<PathBuf> = failed.iter().map(|(p, _)| p.clone()).collect();
                if permanent {
                    this.show_message(format!("Failed to delete {}: {error}", names(&paths)), cx);
                    return None;
                }
                let message = format!("Failed to delete using the {}. Do you want to permanently delete instead?", platform::trash::NAME);
                let detail = format!("{}\n\n{error}\n\nThis action is irreversible!", names(&paths));
                Some((window.prompt(PromptLevel::Warning, &message, Some(&detail), &["Delete Permanently", "Cancel"], cx), paths))
            });
            if let Ok(Some((answer, paths))) = answer
                && answer.await == Ok(0)
            {
                this.update_in(cx, |this, window, cx| this.delete_confirmed(paths, true, window, cx)).ok();
            }
        })
        .detach();
    }

    /// Start renaming `path` (absolute) inline in its row; its parent folders are opened first.
    pub(super) fn start_inline_rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        let Ok(rel) = path.strip_prefix(&project.root).map(Path::to_path_buf) else { return };
        let Some(row) = self.explorer.reveal(&project, &rel) else { return };
        self.explorer.scroll.scroll_to_item(row, ScrollStrategy::Center);
        let name = self.explorer.rows[row].entry.name.clone();
        let selection = rename_selection(&name, self.explorer.rows[row].entry.is_dir);
        self.explorer.renaming = Some(self.inline_input(rel, None, &name, selection, window, cx));
        cx.notify();
    }

    /// Input row for a new file (`folder` = false) or folder in `dir` (absolute), inline in the explorer;
    /// `a/b.rs` creates the folder too.
    pub(super) fn start_inline_create(&mut self, dir: PathBuf, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        let Ok(rel) = dir.strip_prefix(&project.root).map(|d| d.join(PENDING)) else { return };
        // Set before `reveal` so `push_dir` inserts its row.
        self.explorer.renaming = Some(self.inline_input(rel.clone(), Some(folder), "", 0..0, window, cx));
        if let Some(row) = self.explorer.reveal(&project, &rel) {
            self.explorer.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.show_sidebar(SidebarView::Explorer, cx);
        cx.notify();
    }

    /// Name input in the explorer row, already focused; losing focus = save.
    fn inline_input(&self, path: PathBuf, create: Option<bool>, name: &str, selection: Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> InlineRename {
        let font_size = self.settings.sidebar_metrics().0;
        let input = cx.new(|cx| {
            let mut input = EditorView::input(&self.settings, &self.theme, cx);
            // Same font and size as the name in the explorer row, so the row doesn't jump.
            input.use_ui_font(platform::default_ui_font().into(), font_size, cx);
            input.set_text(name, cx);
            input.select_range(selection, cx);
            input
        });
        let focus = input.focus_handle(cx);
        focus.focus(window, cx);
        let blur = cx.on_blur(&focus, window, |this, window, cx| this.finish_inline_rename(true, window, cx));
        InlineRename { path, create, input, _blur: blur }
    }

    /// End inline rename: save the new name (`commit`) or cancel.
    fn finish_inline_rename(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.explorer.renaming.take() else { return };
        cx.notify();
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else { return };
        let name = rename.input.read(cx).text();
        let name = name.trim();
        if let Some(folder) = rename.create {
            // The temporary row is dropped; an empty name or Escape = cancel.
            if let Some(project) = self.project.clone() {
                self.explorer.rebuild(&project);
            }
            let dir = root.join(rename.path.parent().unwrap_or(Path::new("")));
            if commit && !name.is_empty() {
                self.create_path(&dir, name, folder, window, cx);
            }
            return;
        }
        let from = root.join(&rename.path);
        if !commit || from.file_name().is_some_and(|n| n == name) {
            return;
        }
        if matches!(name, "" | "." | "..") || name.contains(['/', '\\']) {
            return self.show_message("Enter a valid file or folder name".into(), cx);
        }
        let to = from.with_file_name(name);
        self.rename_path(from, to, window, cx);
    }

    /// Move `srcs` (absolute) into folder `target`: the result of a drag (with confirmation if
    /// `confirm` and `explorer.confirmDragAndDrop`) or Paste after Cut. Through `rename_path`,
    /// so imports are updated by the server too. Ones already in `target` are skipped.
    fn move_paths(&mut self, srcs: Vec<PathBuf>, target: PathBuf, confirm: bool, window: &mut Window, cx: &mut Context<Self>) {
        let moves: Vec<(PathBuf, PathBuf)> = srcs.into_iter().filter_map(|src| drop_destination(&src, &target).map(|to| (src, to))).collect();
        if moves.is_empty() {
            return;
        }
        if !confirm || !self.settings.confirm_drag_and_drop {
            for (src, to) in moves {
                self.rename_path(src, to, window, cx);
            }
            return;
        }
        let name = |p: &Path| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        let what = match moves.as_slice() {
            [(src, _)] => format!("'{}'", name(src)),
            many => plural(many.len(), "item"),
        };
        let message = format!("Are you sure you want to move {what} into '{}'?", name(&target));
        let answer = window.prompt(PromptLevel::Info, &message, None, &["Move", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| {
                    for (src, to) in moves {
                        this.rename_path(src, to, window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Row click: Ctrl = add/remove from selection, Shift = range, otherwise select and
    /// open/close the folder or open the file. A single click leaves focus in the explorer (so
    /// ↑/↓/Delete/Ctrl+C still go to the explorer), a double click moves focus to the editor.
    /// Every render: advance the folder being opened/closed, and forget the drop target once nothing is dragged.
    pub(super) fn step_explorer(&mut self, window: &Window, cx: &App) {
        self.explorer.animate = !cx.reduce_motion();
        if !cx.has_active_drag() {
            self.explorer.drop_target = None;
        }
        let Some(slide) = &self.explorer.slide else { return };
        if slide.start.elapsed() < FOLDER_SLIDE {
            return self.animate(window);
        }
        if let Some(project) = &self.project {
            self.explorer.settle(project);
        }
        self.explorer.slide = None;
    }

    /// A file is dragged over the list at `position`: find the folder it would land in.
    fn explorer_drag_over(&mut self, position: gpui::Point<gpui::Pixels>, list: gpui::Bounds<gpui::Pixels>, cx: &mut Context<Self>) {
        let target = list.contains(&position).then(|| {
            let y = f32::from(position.y - list.top() - self.explorer.scroll.0.borrow().base_handle.offset().y);
            match self.explorer.rows.get((y / self.sidebar_row()).max(0.) as usize) {
                Some(row) if row.entry.is_dir => row.entry.path.clone(),
                Some(row) => row.entry.path.parent().map(Path::to_path_buf).unwrap_or_default(),
                None => PathBuf::new(),
            }
        });
        if target.as_ref() != self.explorer.drop_target.as_ref().map(|(p, _)| p) {
            self.explorer.drop_target = target.map(|p| (p, std::time::Instant::now()));
            cx.notify();
        }
    }

    fn explorer_click(&mut self, path: PathBuf, is_dir: bool, e: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        if path.ends_with(PENDING) {
            return;
        }
        self.explorer.settle(&project);
        window.focus(&self.explorer_focus, cx);
        let modifiers = e.modifiers();
        cx.notify();
        if modifiers.secondary(cx) {
            return self.explorer.toggle_selected(path);
        }
        if modifiers.shift {
            return self.explorer.select_to(path);
        }
        self.explorer.select_only(path.clone());
        if is_dir {
            return self.explorer.toggle(&project, path);
        }
        self.open_path(project.root.join(path), window, cx);
        if e.click_count() < 2 {
            window.focus(&self.explorer_focus, cx);
        }
    }

    /// Run explorer keyboard navigation `f` then scroll to the row it returns.
    fn explorer_nav(&mut self, f: fn(&mut Explorer, &Project) -> Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.explorer_key(window, cx, |this, _, cx| {
            let Some(project) = this.project.clone() else { return };
            this.explorer.settle(&project);
            if let Some(i) = f(&mut this.explorer, &project) {
                this.explorer.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
            }
            cx.notify();
        });
    }

    /// Keys go to the explorer only if the explorer itself is focused (not the rename input
    /// inside it); otherwise they propagate.
    fn explorer_key(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>)) {
        if !self.explorer_focus.is_focused(window) {
            return cx.propagate();
        }
        f(self, window, cx);
    }

    /// Enter: open the file at the cursor (focus moves to the editor) or open/close its folder.
    fn explorer_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        let Some(row) = self.explorer.cursor_index().map(|i| &self.explorer.rows[i].entry) else { return };
        let (path, is_dir) = (row.path.clone(), row.is_dir);
        match is_dir {
            true => self.explorer.toggle(&project, path),
            false => self.open_path(project.root.join(path), window, cx),
        }
        cx.notify();
    }

    /// Selected explorer rows (absolute).
    fn explorer_targets(&self) -> Vec<PathBuf> {
        let Some(root) = self.project.as_ref().map(|p| &p.root) else { return Vec::new() };
        self.explorer.targets().into_iter().map(|p| root.join(p)).collect()
    }

    /// Ctrl+C / Ctrl+X: remember the selected rows for Paste. Their paths also go to the OS clipboard as text, which
    /// is how `paste_paths` knows that files or an image found there were copied later.
    // ponytail: only text, GPUI can't write files to the clipboard; files copied here can't be pasted in Windows
    // Explorer. Upgrade: the CF_HDROP format in `platform`.
    fn explorer_copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.explorer_targets();
        if !paths.is_empty() {
            let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            cx.write_to_clipboard(ClipboardItem::new_string(text.join("\n")));
        }
        self.explorer.clipboard = (!paths.is_empty()).then_some((paths, cut));
        cx.notify();
    }

    /// Ctrl+V: copy (or move, after Cut) the explorer clipboard contents into folder `dir`, or what another app
    /// copied since: files, or an image (a screenshot, a picture from the browser), which becomes a file.
    /// Names already taken get a ` copy` suffix; the result is selected.
    fn paste_paths(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(outside) = cx.read_from_clipboard().and_then(|item| outside(item.entries())) {
            self.explorer.clipboard = None;
            return match outside {
                Outside::Files(srcs) => self.copy_paths(srcs, dir, false, cx).detach(),
                Outside::Image(image) => self.paste_image(image, dir, cx),
            };
        }
        let Some((srcs, cut)) = self.explorer.clipboard.clone() else {
            return self.toast("There are no files or images on the clipboard".into(), false, cx);
        };
        if cut {
            self.explorer.clipboard = None;
            return self.move_paths(srcs, dir, false, window, cx);
        }
        self.copy_paths(srcs, dir, false, cx).detach();
    }

    /// Save `image` as `image.png` (or its own format) in `dir`: written to the stash off the UI thread, then
    /// copied like any other file.
    fn paste_image(&mut self, image: Image, dir: PathBuf, cx: &mut Context<Self>) {
        let held = self.explorer.history.stash.path();
        let folder = held.clone();
        let write = cx.background_executor().spawn(async move {
            let (ext, bytes) = image_file(image.format, image.bytes);
            let path = folder.join(format!("image.{ext}"));
            std::fs::create_dir_all(&folder)?;
            std::fs::write(&path, bytes)?;
            std::io::Result::Ok(path)
        });
        cx.spawn(async move |this, cx| {
            let written = write.await;
            let copying = this.update(cx, |this, cx| match written {
                // Another folder may have been opened in the meantime.
                Ok(path) if this.project.as_ref().is_some_and(|p| dir.starts_with(&p.root)) => Some(this.copy_paths(vec![path], dir, false, cx)),
                Ok(_) => None,
                Err(e) => {
                    this.show_message(format!("Failed to paste the image: {e}"), cx);
                    None
                }
            });
            if let Ok(Some(copying)) = copying {
                copying.await;
            }
            let _ = std::fs::remove_dir_all(&held);
        })
        .detach();
    }

    /// Files/folders from outside Tubruk dropped onto `dir`: existing names are asked about first
    /// (Replace / Keep Both), like VS Code.
    fn drop_outside(&mut self, srcs: Vec<PathBuf>, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let conflicts: Vec<String> = srcs.iter().filter(|s| replaces(s, &dir)).filter_map(|s| Some(s.file_name()?.to_string_lossy().into_owned())).collect();
        let message = match conflicts.as_slice() {
            [] => return self.copy_paths(srcs, dir, false, cx).detach(),
            [name] => format!("A file or folder with the name '{name}' already exists in the destination folder. Do you want to replace it?"),
            many => format!("{} already exist in the destination folder. Do you want to replace them?", plural(many.len(), "file or folder")),
        };
        let detail = (conflicts.len() > 1).then(|| conflicts.join("\n"));
        let answer = window.prompt(PromptLevel::Warning, &message, detail.as_deref(), &["Replace", "Keep Both", "Cancel"], cx);
        cx.spawn_in(window, async move |this, cx| {
            let replace = match answer.await {
                Ok(0) => true,
                Ok(1) => false,
                _ => return,
            };
            this.update(cx, |this, cx| this.copy_paths(srcs, dir, replace, cx).detach()).ok();
        })
        .detach();
    }

    /// Copy `srcs` (absolute) into folder `dir`: Paste after Copy, or a drop from outside Tubruk.
    /// Existing names become `a copy.rs`; the result is selected in the explorer.
    /// `replace`: existing names are overwritten (the old ones are kept for undo).
    fn copy_paths(&mut self, srcs: Vec<PathBuf>, dir: PathBuf, replace: bool, cx: &mut Context<Self>) -> Task<()> {
        let replaced = srcs.iter().filter(|s| replace && replaces(s, &dir)).filter_map(|s| Some(dir.join(s.file_name()?))).collect();
        let work = self.file_work(replaced, move |stash| copy_into(stash, srcs, &dir, replace), cx);
        cx.spawn(async move |this, cx| {
            let Some((steps, errors)) = work.await else { return };
            this.update(cx, |this, cx| {
                let pasted: Vec<PathBuf> = steps.iter().filter_map(|s| if let Step::Create { path, .. } = s { Some(path.clone()) } else { None }).collect();
                this.explorer.history.record(steps);
                for e in errors {
                    this.show_message(e, cx);
                }
                this.refresh_explorer(cx);
                let Some(project) = this.project.clone() else { return };
                let pasted: Vec<PathBuf> = pasted.iter().filter_map(|p| p.strip_prefix(&project.root).ok().map(Path::to_path_buf)).collect();
                if let Some(last) = pasted.last()
                    && let Some(i) = this.explorer.reveal(&project, last)
                {
                    this.explorer.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
                    this.explorer.cursor = Some(last.clone());
                    this.explorer.anchor = Some(last.clone());
                }
                if !pasted.is_empty() {
                    this.explorer.selected = pasted;
                }
            })
            .ok();
        })
    }

    fn render_search(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let search = &self.project_search;
        let options = search.options;
        let option = |id, label, on, opt: SearchOption| {
            self.button(id, label, on, cx, move |this, _, cx| this.toggle_option(opt, true, cx))
        };
        let inputs = div()
            .key_context("ProjectSearch")
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .px_3()
            .on_action(cx.listener(|this, _: &Newline, _, cx| this.run_project_search(true, cx)))
            .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.focus_active(window, cx)))
            .on_action(cx.listener(|this, _: &Tab, window, cx| {
                let search = &this.project_search;
                let target =
                    if search.query.focus_handle(cx).is_focused(window) { &search.replace } else { &search.query };
                window.focus(&target.focus_handle(cx), cx);
            }))
            .child(
                self.input_box(&search.query, window, cx)
                    .child(option("p-case", "Aa", options.case_sensitive, SearchOption::Case))
                    .child(option("p-word", "ab", options.whole_word, SearchOption::Word))
                    .child(option("p-regex", ".*", options.regex, SearchOption::Regex)),
            )
            .child(div().flex().items_center().gap_1().child(self.input_box(&search.replace, window, cx)).child(
                self.icon_button("p-replace-all", Icon::Replace, "Replace All".into(), cx, |this, window, cx| {
                    this.replace_in_project(window, cx)
                }),
            ))
            .child(
                div()
                    .pt(px(2.))
                    .pb_1()
                    .text_size(px(12.))
                    .text_color(self.color("descriptionForeground"))
                    .child(search.status.clone()),
            );

        let list = uniform_list(
            "search-results",
            search.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                let search = &this.project_search;
                let pressed = this.color("list.inactiveSelectionBackground");
                let (font, icon_size, row_h) = this.settings.sidebar_metrics();
                range
                    .map(|i| {
                        let (file, m) = search.rows[i];
                        let result = &search.results[file];
                        let content = match m {
                            None => {
                                let name = result.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                                let dir = result.path.parent().map_or_else(String::new, |p| p.display().to_string());
                                let glyph = file_icon(&result.path);
                                let count: SharedString = result.matches.len().to_string().into();
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .pl_3()
                                    .pr_2()
                                    .child(glyph.element(icon_size))
                                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(name))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(font - 2.))
                                            .text_color(this.color("descriptionForeground"))
                                            .child(dir),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .px(px(6.))
                                            .rounded_full()
                                            .text_size(px(font - 2.))
                                            .bg(this.color("badge.background"))
                                            .text_color(this.color("badge.foreground"))
                                            .child(count),
                                    )
                            }
                            Some(m) => this.render_match_preview(&result.matches[m]),
                        };
                        div()
                            .id(i)
                            .w_full()
                            .h(px(row_h))
                            .flex()
                            .items_center()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .cursor_pointer()
                            .hover(|s| s.bg(this.color("list.hoverBackground")))
                            .active(move |s| s.bg(pressed))
                            .child(content)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_search_result(i, window, cx)))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                this.open_context_menu(Target::SearchResult(i), e.position, cx)
                            }))
                    })
                    .collect()
            }),
        )
        .flex_1();

        div().size_full().flex().flex_col().gap_1().child(inputs).child(list).into_any_element()
    }

    /// Line excerpt with the matching part highlighted.
    fn render_match_preview(&self, m: &project::LineMatch) -> gpui::Div {
        let chars: Vec<char> = m.text.chars().collect();
        let (start, end) = (m.cols.start.min(chars.len()), m.cols.end.min(chars.len()));
        let indent = chars.iter().take_while(|c| c.is_whitespace()).count().min(start);
        // Long line: start a little before the match so it stays visible.
        let from = if start - indent > 40 { start - 20 } else { indent };
        let to = (end + 120).min(chars.len());
        let text = |r: Range<usize>| chars[r].iter().collect::<String>();
        div()
            .flex()
            .pl(px(34.))
            .text_color(self.color("descriptionForeground"))
            .child(div().flex_none().child(text(from..start)))
            .child(
                div()
                    .flex_none()
                    .rounded(px(2.))
                    .bg(self.color("editor.findMatchHighlightBackground"))
                    .text_color(self.color("foreground"))
                    .child(text(start..end)),
            )
            .child(div().flex_none().child(text(end..to)))
    }
}

/// Result list rows: each file's title followed by its matches.
fn search_rows(results: &[FileMatches]) -> Vec<(usize, Option<usize>)> {
    results
        .iter()
        .enumerate()
        .flat_map(|(f, file)| std::iter::once((f, None)).chain((0..file.matches.len()).map(move |m| (f, Some(m)))))
        .collect()
}

/// "3 results in 2 files" above the result list.
fn search_status(results: &[FileMatches]) -> String {
    match results.iter().map(|f| f.matches.len()).sum() {
        0 => "No results.".into(),
        n => format!("{} in {}{}", plural(n, "result"), plural(results.len(), "file"), if n >= SEARCH_LIMIT { " (limited)" } else { "" }),
    }
}

/// Remove one match (or the whole file if `m` is empty) from the results; files with no
/// matches left are removed too.
fn dismiss(results: &mut Vec<FileMatches>, file: usize, m: Option<usize>) {
    let Some(f) = results.get_mut(file) else { return };
    if let Some(m) = m.filter(|&m| m < f.matches.len()) {
        f.matches.remove(m);
    }
    if m.is_none() || f.matches.is_empty() {
        results.remove(file);
    }
}

/// New path from a typed name (may be `a/b.rs`, `\` is also a separator) in `dir`; `None` if
/// empty or containing an empty part, `.`, or `..`.
/// Copying `src` into `dir` would overwrite another existing path (not `src` itself).
fn replaces(src: &Path, dir: &Path) -> bool {
    let Some(name) = src.file_name() else { return false };
    let to = dir.join(name);
    to.exists() && std::fs::canonicalize(&to).ok() != std::fs::canonicalize(src).ok()
}

fn new_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.trim().split(['/', '\\']).collect();
    if parts.iter().any(|p| p.trim().is_empty() || *p == "." || *p == "..") {
        return None;
    }
    Some(parts.iter().fold(dir.to_path_buf(), |path, p| path.join(p.trim())))
}

#[cfg(test)]
mod tests {
    use super::{FileMatches, Path, copy_all, copy_destination, dismiss, drop_destination, new_path, plural, rename_selection, search_rows, search_status};

    #[test]
    fn pasted_images_become_files() {
        use super::{ClipboardEntry, Image, ImageFormat, Outside, image_file, outside};
        let bmp = {
            let mut bytes = Vec::new();
            image::RgbImage::from_pixel(3, 2, image::Rgb([1, 2, 3])).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Bmp).unwrap();
            bytes
        };
        let (ext, png) = image_file(ImageFormat::Bmp, bmp.clone());
        let back = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap().into_rgb8();
        assert_eq!((ext, back.dimensions(), back.get_pixel(2, 1).0), ("png", (3, 2), [1, 2, 3]));
        assert_eq!(image_file(ImageFormat::Jpeg, vec![7]), ("jpg", vec![7]), "other formats are kept as they are");
        assert_eq!(image_file(ImageFormat::Bmp, vec![7]), ("bmp", vec![7]), "unreadable: nothing is lost");

        let image = Image::from_bytes(ImageFormat::Bmp, bmp);
        let text = ClipboardEntry::String(gpui::ClipboardString::new("a.png".into()));
        let files = |p: &Path| ClipboardEntry::ExternalPaths(gpui::ExternalPaths([p.to_path_buf()].into_iter().collect()));
        let here = std::env::temp_dir();
        let picture = ClipboardEntry::Image(image.clone());
        assert_eq!(outside(std::slice::from_ref(&text)), None, "text is left to the explorer's own clipboard");
        assert_eq!(outside(&[text, picture.clone()]), Some(Outside::Image(image.clone())));
        assert_eq!(outside(&[picture.clone(), files(&here)]), Some(Outside::Files(vec![here.clone()])));
        assert_eq!(outside(&[picture, files(&here.join("tubruk-gone.png"))]), Some(Outside::Image(image)), "the file is gone");
    }

    #[test]
    fn folder_contents_unroll_and_push_the_rows_below() {
        let slide = super::FolderSlide { first: 2, count: 4, opening: true, start: std::time::Instant::now() };
        assert_eq!(slide.row(1, 0., 20.), (0., 1.), "the folder itself stays");
        assert_eq!((slide.row(2, 0., 20.), slide.row(6, 0., 20.)), ((0., 0.), (-80., 1.)), "closed: the next row sits right below");
        assert_eq!((slide.row(3, 0.5, 20.), slide.row(4, 0.5, 20.), slide.row(6, 0.5, 20.)), ((0., 1.), (0., 0.), (-40., 1.)));
        assert_eq!((slide.row(5, 1., 20.), slide.row(6, 1., 20.)), ((0., 1.), (0., 1.)));
    }

    #[test]
    fn sidebar_view_keys_roundtrip() {
        use super::SidebarView;
        use crate::agent_view::Agent;
        for v in [SidebarView::Explorer, SidebarView::Git, SidebarView::Sessions(Agent::Claude), SidebarView::Sessions(Agent::Codex), SidebarView::Sessions(Agent::Gemini), SidebarView::Hierarchy] {
            assert_eq!(SidebarView::from_key(&v.key()), Some(v));
        }
        assert_eq!(SidebarView::from_key("sessions:nope"), None);
        assert_eq!(Agent::from_key(Agent::Codex.key()), Some(Agent::Codex));
    }

    #[test]
    fn watcher_rereads_only_affected_folders() {
        use super::{Explorer, Project};
        let root = std::env::temp_dir().join(format!("tubruk-explorer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("src/a.rs"), "").unwrap();
        let project = Project::open(&root);
        let mut explorer = Explorer::default();
        explorer.toggle(&project, "src".into());
        let names = |e: &Explorer| e.rows.iter().map(|r| r.entry.path.to_string_lossy().replace('\\', "/")).collect::<Vec<_>>();
        assert_eq!(names(&explorer), ["src", "src/a.rs", "target"]);

        std::fs::write(root.join("src/b.rs"), "").unwrap();
        std::fs::write(root.join("target/out"), "").unwrap();
        explorer.paths_changed(&project, &[root.join("target/out")]);
        assert_eq!(names(&explorer), ["src", "src/a.rs", "target"], "closed folder is not reread");
        explorer.paths_changed(&project, &[root.join("src/b.rs")]);
        assert_eq!(names(&explorer), ["src", "src/a.rs", "src/b.rs", "target"]);

        explorer.moved(Path::new("src"), Path::new("lib"));
        assert!(explorer.expanded.contains(Path::new("lib")), "open folders move along");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Temporary project: `a/x.rs`, `a/y.rs`, `b/`, `c.rs`; folder `a` open.
    fn tree(name: &str) -> (std::path::PathBuf, super::Project, super::Explorer) {
        let root = std::env::temp_dir().join(format!("tubruk-explorer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        for f in ["a/x.rs", "a/y.rs", "c.rs"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        let project = super::Project::open(&root);
        let mut explorer = super::Explorer::default();
        explorer.toggle(&project, "a".into());
        (root, project, explorer)
    }

    fn paths(list: &[std::path::PathBuf]) -> Vec<String> {
        list.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn pending_row_goes_after_folders_for_files() {
        let (_, project, _) = tree("pending");
        let names = |folder: bool| {
            let mut entries = project.list_dir(std::path::Path::new(""));
            super::insert_pending(&mut entries, std::path::Path::new(""), folder);
            entries.iter().map(|e| e.path.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(names(true), [super::PENDING, "a", "b", "c.rs"]);
        assert_eq!(names(false), ["a", "b", super::PENDING, "c.rs"]);
    }

    #[test]
    fn keyboard_and_modifier_selection() {
        let (root, project, mut e) = tree("select");
        // Rows: a, a/x.rs, a/y.rs, b, c.rs
        assert_eq!(e.move_by(1, false), Some(0), "↓ without a cursor starts from the top");
        assert_eq!(e.move_by(1, false), Some(1));
        assert_eq!(e.move_by(2, true), Some(3), "Shift extends from the anchor");
        assert_eq!(paths(&e.selected), ["a/x.rs", "a/y.rs", "b"]);
        assert_eq!(e.move_by(-10, false), Some(0), "clamped to the first row");
        assert_eq!(e.move_to(usize::MAX, false), Some(4), "End");

        e.select_only("a/x.rs".into());
        e.toggle_selected("c.rs".into());
        assert_eq!(paths(&e.targets()), ["a/x.rs", "c.rs"], "Ctrl+click adds");
        e.toggle_selected("a/x.rs".into());
        assert_eq!(paths(&e.targets()), ["c.rs"], "Ctrl+click again removes");
        e.select_to("a".into());
        assert_eq!(paths(&e.selected), ["a", "a/x.rs"], "Shift extends from the last Ctrl+click anchor");
        assert_eq!(paths(&e.targets()), ["a"], "contents of a selected folder aren't included twice");
        e.select_only("c.rs".into());
        e.select_to("a".into());
        assert_eq!(paths(&e.targets()), ["a", "b", "c.rs"]);

        e.select_only("a/y.rs".into());
        assert_eq!(e.collapse_or_parent(&project), Some(0), "← on a file moves to its folder");
        assert_eq!(e.collapse_or_parent(&project), Some(0), "← on an open folder closes it");
        assert_eq!(e.rows.len(), 3);
        assert_eq!(e.expand_or_child(&project), Some(0), "→ opens the folder");
        assert_eq!(e.expand_or_child(&project), Some(1), "→ again goes to the first child");
        assert_eq!(e.cursor_dir(), Path::new("a"), "Paste on a file goes into its folder");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn copies_get_vscode_style_names() {
        let (root, _, _) = tree("copy");
        let a = root.join("a");
        assert_eq!(copy_destination(&a.join("x.rs"), &root.join("b")), Some(root.join("b/x.rs")));
        assert_eq!(copy_destination(&a.join("x.rs"), &a), Some(a.join("x copy.rs")));
        std::fs::write(a.join("x copy.rs"), "").unwrap();
        assert_eq!(copy_destination(&a.join("x.rs"), &a), Some(a.join("x copy 2.rs")));
        assert_eq!(copy_destination(&a, &root), Some(root.join("a copy")), "folder without extension");
        copy_all(&a, &root.join("b/a")).unwrap();
        assert!(root.join("b/a/x copy.rs").is_file(), "folder contents are copied too");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inline_rename_selects_name_without_extension() {
        assert_eq!(rename_selection("DivisiService.php", false), 0..13);
        assert_eq!(rename_selection(".env", false), 0..4, "dotfile selected whole");
        assert_eq!(rename_selection("my.folder", true), 0..9, "folder selected whole");
        assert_eq!(rename_selection("é.rs", false), 0..1, "in chars, not bytes");
    }

    #[test]
    fn drop_moves_into_folder_but_not_into_itself() {
        let (src, dir) = (Path::new("/p/a/x.rs"), Path::new("/p/b"));
        assert_eq!(drop_destination(src, dir), Some(Path::new("/p/b/x.rs").to_path_buf()));
        assert_eq!(drop_destination(src, Path::new("/p/a")), None, "its own source folder");
        assert_eq!(drop_destination(Path::new("/p/a"), Path::new("/p/a/sub")), None, "folder into its descendant");
        assert_eq!(drop_destination(Path::new("/p/a"), Path::new("/p/a")), None);
    }

    #[test]
    fn dismissing_results_drops_empty_files() {
        let m = |line| project::LineMatch { line, cols: 0..1, text: "x".into() };
        let file = |name: &str, n| FileMatches { path: name.into(), matches: (0..n).map(m).collect() };
        let mut results = vec![file("a", 2), file("b", 1), file("c", 1)];
        assert_eq!(search_rows(&results), [(0, None), (0, Some(0)), (0, Some(1)), (1, None), (1, Some(0)), (2, None), (2, Some(0))]);
        dismiss(&mut results, 0, Some(1));
        assert_eq!(results[0].matches.len(), 1);
        assert_eq!(search_status(&results), "3 results in 3 files");
        dismiss(&mut results, 1, Some(0));
        assert_eq!(results.iter().map(|f| f.path.to_str().unwrap()).collect::<Vec<_>>(), ["a", "c"], "files with no matches left are removed too");
        dismiss(&mut results, 0, None);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn new_paths_from_typed_names() {
        let dir = Path::new("/p/src");
        assert_eq!(new_path(dir, " a.rs "), Some(dir.join("a.rs")));
        assert_eq!(new_path(dir, "m/b.rs"), Some(dir.join("m").join("b.rs")));
        assert_eq!(new_path(dir, r"m\b.rs"), Some(dir.join("m").join("b.rs")));
        for bad in ["", "  ", "../x", "a//b", "./a", "a/"] {
            assert_eq!(new_path(dir, bad), None, "{bad:?}");
        }
    }

    #[test]
    fn copying_reports_failures_and_goes_on() {
        use super::{Stash, Step, copy_into};
        let root = std::env::temp_dir().join(format!("tubruk-copy-into-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("dir/a.txt"), "taken").unwrap();
        let dir = root.join("dir");
        let (steps, errors) = copy_into(&Stash::default(), vec![dir.clone(), root.join("missing.txt"), root.join("a.txt")], &dir, false);
        assert_eq!(steps, vec![Step::Create { path: dir.join("a copy.txt"), held: None }]);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "taken");
        assert!(!dir.join("missing.txt").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn plural_follows_count() {
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(0, "result"), "0 results");
        assert_eq!(plural(3, "occurrence"), "3 occurrences");
    }
}
