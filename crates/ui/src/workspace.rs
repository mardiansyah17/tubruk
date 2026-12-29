//! Workspace: splittable panes (tab groups), sidebar (explorer & project search),
//! find bar, picker (quick open & command palette), Settings dialog, window frame, and the
//! open/save/close flow.

mod activity_bar;
mod chrome;
mod agent_tools;
mod agent_sessions;
mod context_menu;
mod debug;
mod extensions;
mod file_undo;
mod find;
mod formatter;
mod hierarchy;
mod history;
mod language;
mod lens;
mod panel;
mod peek;
mod problems;
mod refactor;
mod semantic;
mod server_config;
mod picker;
pub(crate) mod folder_drop;
mod prompt;
pub use prompt::install_prompts;
mod recent;
mod scm;
pub use scm::start_askpass;
mod symbol_index;
mod templates;
mod settings_ui;
mod sidebar;
mod tabs;
mod timeline;
mod trust;
mod update;
pub(crate) use update::parse_version;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long to wait for formatting before the file is saved anyway (`editor.formatOnSave`), like
/// VS Code's built-in `editor.formatOnSaveTimeout`.
const FORMAT_ON_SAVE_TIMEOUT: Duration = Duration::from_millis(750);

/// How long a toast is shown before it disappears by itself.
const TOAST_TIMEOUT: Duration = Duration::from_secs(10);
/// Toasts shown at once; the oldest is dropped first.
const MAX_TOASTS: usize = 3;

/// Notification in the bottom right corner, like VS Code notifications.
struct Toast {
    id: u64,
    text: SharedString,
    /// Success news: a green check icon, not a warning triangle.
    ok: bool,
    /// Already closed, fading out; removed from the list afterwards.
    closing: Option<anim::Closing<()>>,
}

/// Add toast `text` at the bottom of the stack and return its id. Text identical to a toast
/// still showing replaces it (moves to the bottom, new timer), rather than stacking.
fn push_toast(toasts: &mut Vec<Toast>, next_id: &mut u64, text: SharedString) -> u64 {
    toasts.retain(|t| t.text != text);
    let id = *next_id;
    *next_id += 1;
    toasts.push(Toast { id, text, ok: false, closing: None });
    let excess = toasts.len().saturating_sub(MAX_TOASTS);
    toasts.drain(..excess);
    id
}

use crate::anim::{self, Tween};

use editor::{Buffer, Editor, Query};
use find::FindBar;
use language::{GoTo, Lsp};
pub(crate) use chrome::{long_tooltip, tooltip};
pub(crate) use picker::match_ranges;
pub(crate) use sidebar::{ExplorerDrag, plural};
pub(crate) use semantic::semantic_scopes;
use futures::StreamExt;
use gpui::{
    AnimationExt, App, Axis, BoxShadow, Context, CursorStyle, Div, Entity, ExternalPaths, FocusHandle, Focusable, Hsla, MouseButton,
    MouseMoveEvent, PathPromptOptions, PromptLevel, SharedString, SpringAnimation, Stateful, Task, Window, actions,
    div, point, prelude::*, px, rgba,
};
use panel::{Panel, PanelTab, ProfileAction};
use picker::Picker;
use project::Project;
use settings::Settings;
use agent_sessions::AgentSessions;
use sidebar::{Explorer, ProjectSearch, SidebarView};
use theme::Theme;

pub use extensions::Extensions;
pub use recent::{folder_to_restore, recent_folders};

use crate::EditorView;
use crate::agent_view::{AccountChanged, Agent, AgentView, AskTrust, CliUpdateEvent, NewSession, OpenClaudeSettings, OpenDiff, OpenFile, ResumePreview, RunInTerminal};
use crate::diff_view::{CloseDiff, DiffView};
use crate::asset_view::AssetView;
use crate::markdown_preview::MarkdownPreview;
use crate::editor_view::{
    FindReferences, FormatDocument, FormatSelection, GoToDeclaration, GoToDefinition, GoToImplementation, GoToTypeDefinition, QuickFix, StartLinkedEditing, RunCodeLens, ShowHover, TriggerParameterHints, TriggerSuggest,
};

actions!(
    workspace,
    [
        NewFile,
        Open,
        Save,
        SaveAs,
        CloseActiveEditor,
        ToggleTabLock,
        NextEditor,
        PreviousEditor,
        SplitRight,
        SplitDown,
        FocusNextGroup,
        FocusPreviousGroup,
        FocusGroup1,
        FocusGroup2,
        FocusGroup3,
        OpenFolder,
        CloseFolder,
        OpenRecent,
        ManageTrust,
        NewWindow,
        QuickOpen,
        GoToSymbol,
        ShowAllSymbols,
        GoToLine,
        CommandPalette,
        OpenSettings,
        OpenSettingsUi,
        OpenKeybindings,
        SelectTheme,
        DeletePermanently,
        ToggleSidebar,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ShowExplorer,
        TogglePanel,
        ToggleTerminal,
        NewTerminal,
        KillTerminal,
        SplitTerminal,
        NewTerminalWithProfile,
        SelectDefaultProfile,
        ToggleMaximizedPanel,
        ShowOutput,
        ShowProblems,
        ShowCallHierarchy,
        ShowLocalHistory,
        ShowMarkdownPreview,
        ShowMarkdownPreviewToSide,
        ShowMarkdownSource,
        ConfigureSnippets,
        ManagePets,
        MediaPlayPause,
        MediaNext,
        MediaPrevious,
        ShowTypeHierarchy,
        NextProblem,
        PreviousProblem,
        FindInFiles,
        ReplaceInFiles,
        Find,
        FindReplace,
        FindNext,
        FindPrevious,
        ToggleCaseSensitive,
        ToggleWholeWord,
        ToggleRegex,
        ReplaceOne,
        ReplaceAll,
        RestartLanguageServers,
        ShowScm,
        GitCommit,
        GitRefresh,
        GitStageAll,
        GitUnstageAll,
        GitStage,
        GitUnstage,
        GitFetch,
        GitPull,
        GitPush,
        GitSync,
        GitPublish,
        GitCheckout,
        GitBranch,
        GitDeleteBranch,
        GitRenameBranch,
        GitStageSelectedRanges,
        GitRevertSelectedRanges,
        GitMergeAbort,
        GitStageAllMerge,
        GitStash,
        GitStashIncludeUntracked,
        GitStashStaged,
        GitStashApply,
        GitStashApplyLatest,
        GitStashPop,
        GitStashPopLatest,
        GitStashDrop,
        GitStashView,
        GitUndoCommit,
        GitShowOutput,
        ToggleDiffInline,
        GitViewFileHistory,
        GitInit,
        GitClone,
        GitHubSignIn,
        GitHubSignOut,
        PublishToGitHub,
        GitLabSignIn,
        GitLabSignOut,
        PublishToGitLab,
        GitOpenRepository,
        GitCloseRepository,
        GitCreateTag,
        GitDeleteTag,
        GitPushTags,
        GitAddRemote,
        GitRemoveRemote,
        GitCreateWorktree,
        GitOpenWorktree,
        GitDeleteWorktree,
        NextChange,
        PreviousChange,
        ShowDebug,
        DebugStart,
        DebugContinue,
        DebugStop,
        DebugRestart,
        DebugStepOver,
        DebugStepInto,
        DebugStepOut,
        DebugPause,
        ToggleBreakpoint,
        OpenLaunchJson,
        ToggleDebugConsole,
        ShowExtensions,
        InstallExtensionFromFolder,
        ReloadExtensions,
        OpenClaude,
        OpenCodex,
        OpenGemini,
        OpenClaudeSidebar,
        OpenCodexSidebar,
        OpenGeminiSidebar,
        ShowClaudeSessions,
        ShowCodexSessions,
        ShowGeminiSessions,
        FocusClaude,
        InsertAtMention,
        SendTerminalOutput,
        ToggleAuxiliaryBar,
        CheckForUpdates,
        ShowAbout,
        RestartToUpdate,
    ]
);

/// Search options (the find bar and project search each have their own copy).
#[derive(Clone, Copy, Default, PartialEq)]
struct SearchOptions {
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
}

#[derive(Clone, Copy)]
enum SearchOption {
    Case,
    Word,
    Regex,
}

impl SearchOptions {
    /// `None` for an empty pattern; `Err` holds a message if the regex is invalid.
    fn query(self, pattern: &str) -> Option<Result<Query, String>> {
        (!pattern.is_empty()).then(|| Query::new(pattern, self.case_sensitive, self.whole_word, self.regex))
    }

    fn toggle(&mut self, option: SearchOption) {
        let flag = match option {
            SearchOption::Case => &mut self.case_sensitive,
            SearchOption::Word => &mut self.whole_word,
            SearchOption::Regex => &mut self.regex,
        };
        *flag = !*flag;
    }
}

/// Minimum size of one pane while a split border is dragged (px).
const MIN_PANE_SIZE: f32 = 120.;
/// Longest time the per-render syncing (language servers, blame, diffs, ...) is skipped while frames only animate.
const SYNC_GAP: Duration = Duration::from_millis(250);

/// Whether this render runs the syncing: always when `Workspace` was notified (`fresh`); frames that only
/// animate skip it, but not for longer than [`SYNC_GAP`], so a change that didn't notify is still picked up.
fn sync_due(fresh: bool, since_last: Duration) -> bool {
    fresh || since_last > SYNC_GAP
}
/// How long the sidebar and bottom panel take to slide in/out.
const DRAWER: Duration = Duration::from_millis(220);

/// Pane arrangement as a split tree; its leaves are pane ids. Each split child has a size weight
/// (used as `flex_grow`), so sizes scale along when the window is resized.
#[derive(Debug, PartialEq)]
enum Layout {
    Pane(usize),
    Split(Axis, Vec<Layout>, Vec<f32>),
}

impl Layout {
    /// Pane ids in display order (left→right, top→bottom).
    fn panes(&self) -> Vec<usize> {
        match self {
            Layout::Pane(id) => vec![*id],
            Layout::Split(_, children, _) => children.iter().flat_map(Layout::panes).collect(),
        }
    }

    /// Insert pane `new` right after `target` along `axis`; both share `target`'s size
    /// equally.
    fn split(&mut self, target: usize, new: usize, axis: Axis) -> bool {
        match self {
            Layout::Pane(id) if *id == target => {
                *self = Layout::Split(axis, vec![Layout::Pane(target), Layout::Pane(new)], vec![1., 1.]);
                true
            }
            Layout::Pane(_) => false,
            Layout::Split(a, children, sizes) => {
                if *a == axis
                    && let Some(i) = children.iter().position(|c| *c == Layout::Pane(target))
                {
                    sizes[i] /= 2.;
                    children.insert(i + 1, Layout::Pane(new));
                    sizes.insert(i + 1, sizes[i]);
                    return true;
                }
                children.iter_mut().any(|c| c.split(target, new, axis))
            }
        }
    }

    /// Remove pane `target`; its size is given to the previous (or next) neighbor.
    /// A split left with one child is replaced by that child. The last pane can't be removed.
    fn remove(&mut self, target: usize) -> bool {
        let Layout::Split(_, children, sizes) = self else { return false };
        if let Some(i) = children.iter().position(|c| *c == Layout::Pane(target)) {
            children.remove(i);
            let size = sizes.remove(i);
            let neighbor = i.saturating_sub(1).min(sizes.len() - 1);
            sizes[neighbor] += size;
        } else if !children.iter_mut().any(|c| c.remove(target)) {
            return false;
        }
        if children.len() == 1 {
            let only = children.pop().unwrap();
            *self = only;
        }
        true
    }

    /// Node at the child index path `path` from the root.
    fn node_mut(&mut self, path: &[usize]) -> Option<&mut Layout> {
        match (path.split_first(), self) {
            (None, node) => Some(node),
            (Some((&i, rest)), Layout::Split(_, children, _)) => children.get_mut(i)?.node_mut(rest),
            _ => None,
        }
    }
}

/// Move the border between children `index - 1` and `index` to position `at` (px from the start of
/// a container `len` px long). Other children don't change; each child is at least `min` px.
fn resize_pair(sizes: &mut [f32], index: usize, at: f32, len: f32, min: f32) {
    let total: f32 = sizes.iter().sum();
    if index == 0 || index >= sizes.len() || total <= 0. || len <= 0. {
        return;
    }
    let px_per_weight = len / total;
    let start = sizes[..index - 1].iter().sum::<f32>() * px_per_weight;
    let pair = sizes[index - 1] + sizes[index];
    let span = pair * px_per_weight;
    if span < 2. * min {
        return;
    }
    let first = (at - start).clamp(min, span - min);
    sizes[index - 1] = pair * first / span;
    sizes[index] = pair - sizes[index - 1];
}

/// The split border being dragged: path to the split node and the index of the child to its right/below.
struct SplitDrag {
    path: Vec<usize>,
    index: usize,
}

/// Contents of one tab: a document editor, Claude Code chat, side-by-side diff, Markdown Preview, or an asset
/// (image/video).
#[derive(Clone, PartialEq)]
enum Item {
    Editor(Entity<EditorView>),
    Claude(Entity<AgentView>),
    Diff(Entity<DiffView>),
    Preview(Entity<MarkdownPreview>),
    Asset(Entity<AssetView>),
}

/// Documents with a preview tab.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Previewable {
    Markdown,
    Svg,
}

fn previewable(view: &EditorView) -> Option<Previewable> {
    if view.editor.language().is_some_and(|l| l.name == "Markdown") {
        return Some(Previewable::Markdown);
    }
    let svg = view.editor.path().is_some_and(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")));
    svg.then_some(Previewable::Svg)
}

impl Item {
    fn editor(&self) -> Option<&Entity<EditorView>> {
        match self {
            Item::Editor(view) => Some(view),
            _ => None,
        }
    }

    /// The editor a preview tab (Markdown or SVG) is drawn from.
    fn preview_source(&self, cx: &App) -> Option<Entity<EditorView>> {
        match self {
            Item::Preview(view) => Some(view.read(cx).source().clone()),
            Item::Asset(view) => view.read(cx).source().cloned(),
            _ => None,
        }
    }

    fn entity_id(&self) -> gpui::EntityId {
        match self {
            Item::Editor(view) => view.entity_id(),
            Item::Claude(view) => view.entity_id(),
            Item::Diff(view) => view.entity_id(),
            Item::Preview(view) => view.entity_id(),
            Item::Asset(view) => view.entity_id(),
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Item::Editor(view) => view.focus_handle(cx),
            Item::Claude(view) => view.focus_handle(cx),
            Item::Diff(view) => view.focus_handle(cx),
            Item::Preview(view) => view.focus_handle(cx),
            Item::Asset(view) => view.focus_handle(cx),
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        match self {
            Item::Editor(view) => view.read(cx).title().into(),
            Item::Claude(view) => view.read(cx).title(),
            Item::Diff(view) => view.read(cx).title(),
            Item::Preview(view) => view.read(cx).title(),
            Item::Asset(view) => view.read(cx).title(),
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.document(cx).is_some_and(|v| v.read(cx).editor.is_dirty())
    }

    /// The document editor in this tab: an editor tab, or the new side of an editable diff tab.
    fn document(&self, cx: &App) -> Option<Entity<EditorView>> {
        match self {
            Item::Diff(view) => view.read(cx).editor(),
            _ => self.editor().cloned(),
        }
    }

    /// Tab icon.
    fn glyph(&self, cx: &App) -> crate::icons::FileIcon {
        match self {
            Item::Editor(view) => {
                crate::icons::file_icon(view.read(cx).editor.path().as_deref().unwrap_or(Path::new("untitled")))
            }
            Item::Claude(view) => crate::icons::FileIcon::Image(view.read(cx).agent().color_logo_path().into()),
            Item::Diff(view) => crate::icons::file_icon(view.read(cx).path()),
            Item::Preview(_) => crate::icons::FileIcon::Glyph(crate::icons::Icon::Preview, crate::icons::MARKDOWN),
            Item::Asset(view) if view.read(cx).source().is_some() => crate::icons::FileIcon::Glyph(crate::icons::Icon::Preview, crate::icons::MARKDOWN),
            Item::Asset(view) => crate::icons::file_icon(view.read(cx).path()),
        }
    }

    fn tooltip(&self, cx: &App) -> SharedString {
        match self {
            Item::Editor(view) => {
                let view = view.read(cx);
                view.editor.path().map_or_else(|| view.title().into(), |p| p.display().to_string().into())
            }
            Item::Claude(view) => view.read(cx).title_tip().into(),
            Item::Diff(view) => view.read(cx).title(),
            Item::Preview(view) => view.read(cx).path().map_or_else(|| "Markdown Preview".into(), |p| format!("Preview of {}", p.display()).into()),
            Item::Asset(view) if view.read(cx).source().is_some() => format!("Preview of {}", view.read(cx).path().display()).into(),
            Item::Asset(view) => view.read(cx).path().display().to_string().into(),
        }
    }
}

/// Memory for decoded images of hidden tabs (a 24 MP photo is 96 MB).
const HIDDEN_IMAGE_BYTES: usize = 200 << 20;

/// One tab group.
struct Pane {
    id: usize,
    items: Vec<Item>,
    active: usize,
    /// Focus when the pane is empty, so keyboard commands still reach the workspace.
    focus: FocusHandle,
    /// Tab strip scroll, and the active tab already scrolled into view.
    tab_scroll: gpui::ScrollHandle,
    tab_revealed: std::cell::Cell<Option<gpui::EntityId>>,
}

impl Pane {
    fn new(id: usize, cx: &mut App) -> Self {
        Self { id, items: Vec::new(), active: 0, focus: cx.focus_handle(), tab_scroll: Default::default(), tab_revealed: Default::default() }
    }

    fn active_item(&self) -> Option<&Item> {
        self.items.get(self.active)
    }
}

pub struct Workspace {
    panes: Vec<Pane>,
    layout: Layout,
    /// Id of the active pane: target for new files and tab commands.
    active: usize,
    next_pane: usize,
    settings: Settings,
    theme: Theme,
    /// Notifications in the bottom right corner (read/write errors, failed servers, etc.), oldest on top.
    toasts: Vec<Toast>,
    next_toast: u64,
    /// Toast under the mouse: doesn't disappear by itself while being read.
    toast_hovered: Option<u64>,
    /// Toast whose text was just copied: the Copy button briefly becomes a check.
    toast_copied: Option<u64>,
    title: String,
    /// Unsaved changes and active file last reported to the OS (macOS: dot in the close button, window document).
    os_document: (bool, Option<PathBuf>),
    project: Option<Project>,
    /// The user trusts the open folder; `false` = Restricted Mode, nothing that can run its code is started (`trust.rs`).
    trusted: bool,
    /// The watcher and the task receiving its events; stop when replaced/dropped.
    _watcher: Option<project::Watcher>,
    _watch_task: Option<Task<()>>,
    /// Project file list for quick open; cleared when any file changes.
    files_cache: Option<Vec<PathBuf>>,
    /// Project-wide tree-sitter symbols (fallback for the `#` picker), dropped together with `files_cache`.
    symbol_index: Option<std::sync::Arc<Vec<language::SymbolEntry>>>,
    symbol_index_task: Option<Task<()>>,
    /// File snapshot on every save (`workbench.localHistory.*`); `None` without a config folder.
    local_history: Option<project::LocalHistory>,
    /// An already downloaded update: release tag and installer path (`workspace/update.rs`).
    update: Option<(String, PathBuf)>,
    /// Live templates and postfix (`workspace/templates.rs`); `None` = not (or needs to be) read yet.
    templates: Option<std::rc::Rc<Vec<templates::Template>>>,
    /// `files.autoSave` = `afterDelay`: the scheduled (view, document version) and its timer.
    autosave: Option<((gpui::EntityId, u64), Task<()>)>,
    /// The last active editor, for `files.autoSave` = `onFocusChange`.
    last_editor: Option<gpui::WeakEntity<EditorView>>,
    /// The OS reduce motion value at startup, for `workbench.reduceMotion` = `auto`.
    os_reduce_motion: bool,
    sidebar_visible: bool,
    /// Open/close animation of the sidebar and bottom panel (0 = closed, 1 = open) along with their values
    /// in this frame.
    sidebar_anim: Tween,
    sidebar_open: f32,
    panel_anim: Tween,
    panel_open: f32,
    sidebar_view: SidebarView,
    /// Sidebar width (px), draggable via its right edge.
    sidebar_width: f32,
    resizing_sidebar: bool,
    /// Claude Code in the right side bar (`claudeCode.preferredLocation: "sidebar"`), along with
    /// its open/close animation and width (dragged via its left edge).
    claude_dock: Option<Entity<AgentView>>,
    /// Codex in the right side bar (`codex.preferredLocation: "sidebar"`); it shares its place with
    /// `claude_dock`, the one shown is chosen by `dock_agent`.
    codex_dock: Option<Entity<AgentView>>,
    gemini_dock: Option<Entity<AgentView>>,
    dock_agent: Agent,
    /// The "Sessions" view of each agent in the left sidebar.
    claude_sessions: AgentSessions,
    codex_sessions: AgentSessions,
    gemini_sessions: AgentSessions,
    dock_visible: bool,
    dock_anim: Tween,
    dock_open: f32,
    dock_width: f32,
    resizing_dock: bool,
    split_drag: Option<SplitDrag>,
    /// Bounds of each split node in the last frame (key: path from the root), to
    /// turn the mouse position into size weights while its border is dragged.
    split_bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<Vec<usize>, gpui::Bounds<gpui::Pixels>>>>,
    ui_font: SharedString,
    title_bar: platform::TitleBarStyle,
    /// Left button pressed on empty titlebar space; the next mouse move drags the window (macOS).
    title_bar_pressed: bool,
    explorer: Explorer,
    /// Explorer keyboard focus (key context `Explorer`); outside `Explorer` because that one is
    /// replaced every time a folder is opened.
    explorer_focus: FocusHandle,
    timeline: timeline::Timeline,
    project_search: ProjectSearch,
    find: FindBar,
    picker: Option<Picker>,
    /// A just-closed picker, still drawn briefly while fading out.
    closing_picker: Option<anim::Closing<Picker>>,
    /// Location peek (references, implementations) below the cursor line of the active editor.
    peek: Option<peek::Peek>,
    /// The currently open context menu (target and position).
    context_menu: Option<context_menu::ContextMenu>,
    /// Copy of `context_menu.is_some()` from the last render, for the tooltip builder (see
    /// `Workspace::tooltip`) and `on_mouse_down_out` handlers (picker, peek) that must
    /// ignore clicks on the menu; its value doesn't change in the middle of one mouse event.
    menu_open: std::rc::Rc<std::cell::Cell<bool>>,
    /// Call/type hierarchy tree in the sidebar.
    hierarchy: Option<hierarchy::Hierarchy>,
    settings_ui: Option<settings_ui::SettingsUi>,
    closing_settings_ui: Option<anim::Closing<settings_ui::SettingsUi>>,
    panel: Panel,
    /// Index of the currently open titlebar menu (`crate::MENUS`).
    menu: Option<usize>,
    /// Titlebar menus, context menus, and panel dropdowns that were just closed.
    menu_fade: anim::Fade<usize>,
    context_menu_fade: anim::Fade<context_menu::ContextMenu>,
    panel_menu_fade: anim::Fade<panel::PanelMenu>,
    /// The tab being pressed/dragged.
    tab_drag: Option<tabs::TabDrag>,
    activity: activity_bar::ActivityBar,
    /// Animated offset of each tab (px), toward 0 or the gap for the dragged tab.
    tab_offsets: std::collections::HashMap<gpui::EntityId, f32>,
    tab_anim_at: Option<std::time::Instant>,
    closed_tabs: Vec<tabs::ClosedTab>,
    /// Tabs locked by the user: closing one asks first.
    locked_tabs: std::collections::HashSet<gpui::EntityId>,
    /// Editor just saved by the user: its tab icon pulses.
    saved_tab: Option<(gpui::EntityId, std::time::Instant)>,
    /// Counters that roll to their new value (badge, problems): (value, previous value, since).
    rolls: std::cell::RefCell<std::collections::HashMap<&'static str, (usize, usize, std::time::Instant)>>,
    /// Height of each toast from the last frame, so the stack can close the gap of a leaving one.
    toast_heights: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<u64, f32>>>,
    /// Left (without offset) and width of each tab, plus the strip bounds of each pane, from the last frame.
    tab_bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<gpui::EntityId, (f32, f32)>>>,
    strip_bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<usize, gpui::Bounds<gpui::Pixels>>>>,
    /// The sliding active tab body per pane: left (relative to the strip) and width.
    tab_glide: std::cell::RefCell<std::collections::HashMap<usize, (anim::Tween, anim::Tween)>>,
    /// Tick of the picker's ember edge while it is open.
    picker_tick: anim::Ticker,
    /// Tick of the occasional shine of the New session button in the agent sessions side bar ([`anim::shine`]).
    shine_tick: anim::Ticker,
    /// A folder dragged over the window from outside.
    folder_drop: Option<folder_drop::FolderDrop>,
    /// Target of animation ticks drawn by `Workspace` itself (picker edge, sliding side bars, tab
    /// glide, ...): waking this empty child redraws the window without setting `changed`, so pane
    /// contents stay cached during those frames.
    frame: Entity<crate::agent_view::Pulse>,
    lsp: Lsp,
    git: scm::GitState,
    debug: debug::DebugState,
    extensions: Extensions,
    /// Pets around the window (`tubruk.pets.enabled`); opened on the first tick.
    pets: Option<crate::pets::Pets>,
    /// Bounds of each panel card from the last frame (filled by `card`), as footholds for pets.
    card_bounds: std::rc::Rc<std::cell::RefCell<Vec<gpui::Bounds<gpui::Pixels>>>>,
    /// The "Now Playing" status bar item (`tubruk.media.enabled`).
    media: Entity<crate::media::MediaControl>,
    /// `Workspace` was notified since the last render (set by `observe_self`). The root is always re-rendered
    /// every frame, including animation frames of child views (audio tab, Now Playing, ...); pane contents
    /// and agent side bars are mounted `cached` so such frames reuse the previous frame's
    /// result. `EditorView` render reads changes to the shared document, diffs, etc. itself, and
    /// any change in an editor reaches here via `observe`, so after `Workspace` is
    /// notified all contents are fully rendered as if there were no cache.
    changed: bool,
    /// Copy of `changed` for rendering this frame (`render_pane` etc. only borrow `&self`).
    fresh: bool,
    /// When the syncing in `render` last ran (see [`sync_due`]).
    synced_at: Instant,
}

/// Open a new workspace window containing `paths` (files become tabs, folders a project). Settings,
/// extensions, and themes are read from the config folder every time, so a new window (Ctrl+Shift+N)
/// uses the latest config. `problems`: other startup problems for toasts (e.g. keybindings).
pub fn open_window(paths: Vec<PathBuf>, problems: Vec<String>, cx: &mut App) -> anyhow::Result<()> {
    open_window_at(paths, problems, None, cx)
}

/// Like [`open_window`], but the new window takes the monitor and position of `like` (the window that
/// opened it), including the maximized state; without this GPUI always uses the primary monitor.
pub(crate) fn open_window_like(paths: Vec<PathBuf>, like: &Window, cx: &mut App) -> anyhow::Result<()> {
    let bounds = match like.window_bounds() {
        // A new window doesn't inherit full screen.
        gpui::WindowBounds::Fullscreen(b) => gpui::WindowBounds::Windowed(b),
        b => b,
    };
    let display = like.display(cx).map(|d| d.id());
    open_window_at(paths, Vec::new(), Some((bounds, display)), cx)
}

fn open_window_at(
    paths: Vec<PathBuf>,
    problems: Vec<String>,
    place: Option<(gpui::WindowBounds, Option<gpui::DisplayId>)>,
    cx: &mut App,
) -> anyhow::Result<()> {
    let (settings, theme, message, extensions) = load_config(problems);
    platform::zoom::set_level(settings.zoom_level);
    let (bounds, display_id) = place.unwrap_or_else(|| (gpui::WindowBounds::Windowed(gpui::Bounds::centered(None, gpui::size(px(1280.), px(820.)), cx)), None));
    let custom_titlebar = platform::title_bar_style().custom;
    let options = gpui::WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        window_min_size: Some(gpui::size(px(640.), px(400.))),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(crate::APP_NAME.into()),
            appears_transparent: custom_titlebar,
            traffic_light_position: custom_titlebar.then(|| point(px(12.), px(12.))),
        }),
        // Dragging and double-clicking the titlebar are handled in `render_title_bar` (macOS only).
        app_owns_titlebar_drag: custom_titlebar,
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            let mut workspace = Workspace::new(settings, theme, message, extensions, window, cx);
            for path in paths {
                workspace.open_path(path, window, cx);
            }
            workspace
        })
    })?;
    Ok(())
}

/// Settings, theme, problem messages for toasts, and extensions from the config folder.
fn load_config(mut problems: Vec<String>) -> (Settings, Theme, Option<String>, Extensions) {
    let config = platform::config_dir().unwrap_or_default();
    let settings: Settings = settings::load(&config.join("settings.json")).unwrap_or_else(|e| {
        problems.push(format!("{e:#}"));
        Settings::default()
    });
    syntax::set_associations(&settings.files_associations);
    // Extensions in `<config>/extensions`; those in `extensions.disabled` are not used.
    let extensions = Extensions::load(platform::config_dir().map(|d| d.join("extensions")), &settings.disabled_extensions);
    if !extensions.errors().is_empty() {
        let n = extensions.errors().len();
        problems.push(format!("{n} extension{} failed to load (see Output)", if n == 1 { "" } else { "s" }));
    }
    let theme = extensions.color_theme(settings.color_theme.as_deref(), &mut problems);

    let message = (!problems.is_empty()).then(|| problems.join(" | "));
    (settings, theme, message, extensions)
}

impl Workspace {
    /// `extensions`: installed extensions (see [`Extensions::load`]); their contributed language
    /// servers are merged into `settings.lsp.servers` here, user entries still win.
    pub fn new(
        settings: Settings,
        theme: Theme,
        message: Option<String>,
        extensions: Extensions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pane = Pane::new(0, cx);
        window.focus(&pane.focus, cx);

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(this) = this.upgrade() else { return true };
            // A dialog is modal: it has to be answered first (Alt+F4, closing from the taskbar).
            if window.has_active_prompt() {
                window.activate_window();
                return false;
            }
            let dirty = this.read(cx).dirty_documents(cx);
            if dirty.is_empty() {
                return true;
            }
            let confirm = this.update(cx, |this, cx| this.confirm_save(dirty, window, cx));
            window
                .spawn(cx, async move |cx| {
                    if confirm.await {
                        cx.update(|window, _| window.remove_window()).ok();
                    }
                })
                .detach();
            false
        });

        // The folder session (and completion suggestion memory) is saved when the workspace is dropped (window
        // closed, Close Folder, update restart) and when the app quits.
        cx.on_release(|this, cx| {
            if let Some(pets) = this.pets.take() {
                pets.close(cx);
            }
            this.save_session(cx);
            crate::editor_view::save_suggest_memory(cx);
        })
        .detach();
        cx.on_app_quit(|this, cx| {
            this.save_session(cx);
            crate::editor_view::save_suggest_memory(cx);
            async {}
        })
        .detach();

        let input = |cx: &mut Context<Self>| cx.new(|cx| EditorView::input(&settings, &theme, cx));
        let find = FindBar::new(input(cx), input(cx));
        let project_search = ProjectSearch::new(input(cx), input(cx));
        cx.observe(&find.query, |this, _, cx| this.update_find(cx)).detach();
        cx.observe(&project_search.query, |this, _, cx| this.run_project_search(false, cx)).detach();
        let problems_filter = input(cx);
        problems_filter.update(cx, |v, cx| v.set_placeholder("Filter (text, file, source)".into(), cx));
        cx.observe(&problems_filter, |_, _, cx| cx.notify()).detach();
        let panel = Panel::new(problems_filter);
        let lsp = Lsp::new(window, cx);
        let git = scm::GitState::new(cx.new(|cx| EditorView::multiline_input(&settings, &theme, cx)));
        let debug = debug::DebugState::new(input(cx));
        let claude_search = input(cx);
        claude_search.update(cx, |v, cx| {
            v.set_placeholder("Search sessions".into(), cx);
            v.use_ui_font(platform::default_ui_font().into(), 12.5, cx);
        });
        cx.observe(&claude_search, |_, _, cx| cx.notify()).detach();
        let codex_search = input(cx);
        codex_search.update(cx, |v, cx| {
            v.set_placeholder("Search sessions".into(), cx);
            v.use_ui_font(platform::default_ui_font().into(), 12.5, cx);
        });
        cx.observe(&codex_search, |_, _, cx| cx.notify()).detach();
        let gemini_search = input(cx);
        gemini_search.update(cx, |v, cx| {
            v.set_placeholder("Search sessions".into(), cx);
            v.use_ui_font(platform::default_ui_font().into(), 12.5, cx);
        });
        cx.observe(&gemini_search, |_, _, cx| cx.notify()).detach();

        let media = cx.new(|cx| crate::media::MediaControl::new(&theme, platform::default_ui_font().into(), settings.media_enabled, &settings.media_palette, cx));
        let mut this = Self {
            panes: vec![pane],
            layout: Layout::Pane(0),
            active: 0,
            next_pane: 1,
            settings,
            theme,
            // Startup problems (config, theme, keybindings) don't disappear by themselves.
            toasts: message.map(|text| Toast { id: 0, text: text.into(), ok: false, closing: None }).into_iter().collect(),
            next_toast: 1,
            toast_hovered: None,
            toast_copied: None,
            title: String::new(),
            os_document: Default::default(),
            project: None,
            trusted: true,
            _watcher: None,
            _watch_task: None,
            files_cache: None,
            symbol_index: None,
            symbol_index_task: None,
            templates: None,
            local_history: platform::config_dir().map(|d| project::LocalHistory::new(d.join("History"))),
            update: None,
            autosave: None,
            last_editor: None,
            os_reduce_motion: cx.reduce_motion(),
            sidebar_visible: true,
            sidebar_anim: Tween::new(1., DRAWER),
            sidebar_open: 1.,
            panel_anim: Tween::new(0., DRAWER),
            panel_open: 0.,
            sidebar_view: SidebarView::Explorer,
            sidebar_width: 260.,
            resizing_sidebar: false,
            claude_dock: None,
            codex_dock: None,
            gemini_dock: None,
            dock_agent: Agent::Claude,
            claude_sessions: AgentSessions::new(Agent::Claude, claude_search),
            codex_sessions: AgentSessions::new(Agent::Codex, codex_search),
            gemini_sessions: AgentSessions::new(Agent::Gemini, gemini_search),
            dock_visible: false,
            dock_anim: Tween::new(0., DRAWER),
            dock_open: 0.,
            dock_width: 420.,
            resizing_dock: false,
            split_drag: None,
            split_bounds: Default::default(),
            ui_font: platform::default_ui_font().into(),
            title_bar: platform::title_bar_style(),
            title_bar_pressed: false,
            explorer: Explorer::default(),
            explorer_focus: cx.focus_handle(),
            timeline: Default::default(),
            project_search,
            find,
            picker: None,
            closing_picker: None,
            peek: None,
            context_menu: None,
            menu_open: Default::default(),
            hierarchy: None,
            settings_ui: None,
            closing_settings_ui: None,
            panel,
            menu: None,
            menu_fade: Default::default(),
            context_menu_fade: Default::default(),
            panel_menu_fade: Default::default(),
            tab_drag: None,
            activity: Default::default(),
            tab_offsets: Default::default(),
            tab_anim_at: None,
            tab_bounds: Default::default(),
            strip_bounds: Default::default(),
            closed_tabs: Vec::new(),
            locked_tabs: Default::default(),
            saved_tab: None,
            rolls: Default::default(),
            toast_heights: Default::default(),
            tab_glide: Default::default(),
            picker_tick: Default::default(),
            folder_drop: None,
            shine_tick: Default::default(),
            frame: cx.new(|_| crate::agent_view::Pulse),
            lsp,
            git,
            debug,
            extensions: Extensions::load(None, &[]),
            pets: None,
            card_bounds: Default::default(),
            media,
            changed: true,
            fresh: true,
            synced_at: Instant::now(),
        };
        cx.observe_self(|this, _| this.changed = true).detach();
        this.init_extensions(extensions);
        this.apply_reduce_motion(cx);
        // The window loses focus: `onWindowChange` and `onFocusChange` save all documents.
        // Active again: git status is reread, because the watcher doesn't see `.git` outside the
        // project folder (project = repo subfolder, worktree, submodule).
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_git(Duration::ZERO, cx);
            } else if matches!(this.settings.auto_save.as_str(), "onFocusChange" | "onWindowChange") {
                this.save_dirty_files(cx);
            }
        })
        .detach();
        if !cfg!(debug_assertions) {
            this.check_updates_periodically(cx);
        }
        this.configure_icons();
        this.start_pets(window, cx);
        this
    }

    /// Pet animation loop (~60 fps while shown, sparse when off or minimized). Pets are opened/closed following
    /// `tubruk.pets.list`; `tubruk.pets.enabled` only hides/shows them.
    fn start_pets(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let mut last = std::time::Instant::now();
            loop {
                let now = std::time::Instant::now();
                let dt = (now - last).as_secs_f32();
                last = now;
                let Ok(active) = this.update_in(cx, |this, window, cx| this.tick_pets(dt, window, cx)) else { break };
                cx.background_executor().timer(Duration::from_millis(if active { 16 } else { 500 })).await;
            }
        })
        .detach();
    }

    fn tick_pets(&mut self, dt: f32, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.settings.pets_enabled {
            if let Some(pets) = &mut self.pets {
                pets.set_visible(false);
            }
            return false;
        }
        let wanted = &self.settings.pets[..];
        if wanted.is_empty() {
            if let Some(pets) = self.pets.take() {
                pets.close(cx);
            }
            return false;
        }
        if self.pets.is_none() {
            self.pets = crate::pets::Pets::new(window);
        }
        // The pet list in settings changed: only changed pets are replaced/opened.
        if let Some(pets) = &mut self.pets
            && pets.config.as_slice() != &wanted[..wanted.len().min(crate::pets::MAX_PETS)]
        {
            pets.sync(wanted, cx);
        }
        let input = crate::pets::PetInput {
            cards: self.card_bounds.borrow().clone(),
            caret: self.active_view().and_then(|v| v.read(cx).caret_point()),
            errors: self.lsp.counts().0,
        };
        let Some(pets) = &mut self.pets else { return false };
        pets.set_visible(true);
        let pending = pets.pending();
        let shown = pets.tick(dt, window, input, cx);
        // The "Adding" indicator in the Settings UI changes along.
        if pets.pending() != pending {
            cx.notify();
        }
        // Minimized: ticks sparsely (the brain limits `dt`, so time jumps are safe).
        shown
    }

    /// `workbench.reduceMotion`: `on`/`off`, or follow the OS (`auto`).
    fn apply_reduce_motion(&self, cx: &mut Context<Self>) {
        let reduce = match self.settings.reduce_motion.as_str() {
            "on" => true,
            "off" => false,
            _ => self.os_reduce_motion,
        };
        cx.set_reduce_motion(reduce);
    }

    /// `files.autoSave` = `afterDelay`: save `files.autoSaveDelay` after the last edit.
    /// Called every time a view changes; the schedule is only restarted if its document version changed.
    fn schedule_autosave(&mut self, view: &Entity<EditorView>, cx: &mut Context<Self>) {
        if self.settings.auto_save != "afterDelay" {
            return;
        }
        let editor = &view.read(cx).editor;
        if !editor.is_dirty() || editor.path().is_none() {
            return;
        }
        let key = (view.entity_id(), editor.version());
        if self.autosave.as_ref().is_some_and(|(k, _)| *k == key) {
            return;
        }
        let delay = Duration::from_millis(self.settings.auto_save_delay);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| this.save_dirty_files(cx)).ok();
        });
        self.autosave = Some((key, task));
    }

    /// `onFocusChange`: the active editor changed, save the previous editor.
    fn autosave_on_focus_change(&mut self, cx: &mut Context<Self>) {
        let active = self.active_view();
        let previous = self.last_editor.as_ref().and_then(|w| w.upgrade());
        if previous.as_ref().map(|v| v.entity_id()) == active.as_ref().map(|v| v.entity_id()) {
            return;
        }
        self.last_editor = active.map(|v| v.downgrade());
        if self.settings.auto_save == "onFocusChange"
            && let Some(view) = previous
            && let Some(path) = view.read(cx).editor.path().filter(|_| view.read(cx).editor.is_dirty())
        {
            self.write_to(&view, path, true, cx);
        }
    }

    /// Save all changed documents that already have a path (auto save).
    fn save_dirty_files(&mut self, cx: &mut Context<Self>) {
        self.autosave = None;
        for view in self.dirty_documents(cx) {
            if let Some(path) = view.read(cx).editor.path() {
                self.write_to(&view, path, true, cx);
            }
        }
    }

    /// All editors in all panes.
    fn views(&self) -> Vec<Entity<EditorView>> {
        self.panes.iter().flat_map(|p| p.items.iter().filter_map(Item::editor).cloned()).collect()
    }

    fn claude_views(&self) -> Vec<Entity<AgentView>> {
        let claude = |item: &Item| match item {
            Item::Claude(view) => Some(view.clone()),
            _ => None,
        };
        let docks = self.claude_dock.iter().chain(&self.codex_dock).chain(&self.gemini_dock).cloned();
        docks.chain(self.panes.iter().flat_map(|p| p.items.iter().filter_map(claude))).collect()
    }

    /// The `agent` view in the right side bar (exists even while the side bar shows another agent).
    fn dock(&self, agent: Agent) -> Option<&Entity<AgentView>> {
        match agent {
            Agent::Claude => self.claude_dock.as_ref(),
            Agent::Codex => self.codex_dock.as_ref(),
            Agent::Gemini => self.gemini_dock.as_ref(),
        }
    }

    /// The view shown in the right side bar if that side bar is open.
    fn visible_dock(&self) -> Option<&Entity<AgentView>> {
        self.dock(self.dock_agent).filter(|_| self.dock_visible)
    }

    /// `claudeCode.preferredLocation` / `codex.preferredLocation` / `gemini.preferredLocation`.
    fn agent_location(&self, agent: Agent) -> &str {
        match agent {
            Agent::Claude => &self.settings.claude_location,
            Agent::Codex => &self.settings.codex_location,
            Agent::Gemini => &self.settings.gemini_location,
        }
    }

    /// A new Claude Code tab.
    fn open_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        self.open_agent(Agent::Claude, window, cx)
    }

    /// A new chat tab for `agent` (Claude Code, Codex, or Gemini).
    fn open_agent(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        let view = self.new_agent(agent, window, cx);
        self.add_item(Item::Claude(view.clone()), window, cx);
        view
    }

    /// Show Claude Code in the right side bar (created if missing) and focus its input.
    fn open_claude_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        self.open_agent_sidebar(Agent::Claude, window, cx)
    }

    /// Show `agent` in the right side bar (created if missing) and focus its input.
    pub(super) fn open_agent_sidebar(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        let view = match self.dock(agent) {
            Some(view) => view.clone(),
            None => self.new_agent(agent, window, cx),
        };
        match agent {
            Agent::Claude => self.claude_dock = Some(view.clone()),
            Agent::Codex => self.codex_dock = Some(view.clone()),
            Agent::Gemini => self.gemini_dock = Some(view.clone()),
        }
        self.dock_agent = agent;
        self.dock_visible = true;
        window.focus(&view.focus_handle(cx), cx);
        cx.notify();
        view
    }

    /// The Claude Code button (status bar, pane toolbar): open in the place chosen by
    /// `claudeCode.preferredLocation`.
    pub(super) fn open_claude_preferred(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_agent_preferred(Agent::Claude, window, cx);
    }

    /// Open `agent` in its chosen place: the right side bar or a new tab.
    pub(super) fn open_agent_preferred(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) {
        match self.agent_location(agent) {
            "sidebar" => self.open_agent_sidebar(agent, window, cx),
            _ => self.open_agent(agent, window, cx),
        };
    }

    /// Ctrl+Alt+B: open/close the right side bar (the agent last shown there).
    fn toggle_claude_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dock_visible {
            self.open_agent_sidebar(self.dock_agent, window, cx);
            return;
        }
        self.dock_visible = false;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Show the existing Claude Code (side bar first, then the first tab), or open a
    /// new one in the place chosen by `claudeCode.preferredLocation`.
    fn reveal_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        if self.claude_dock.is_some() {
            return self.open_claude_sidebar(window, cx);
        }
        let tab = self.panes.iter().find_map(|p| {
            p.items.iter().enumerate().find_map(|(i, item)| match item {
                Item::Claude(view) if view.read(cx).agent() == Agent::Claude => Some((p.id, i, view.clone())),
                _ => None,
            })
        });
        if let Some((pane, i, view)) = tab {
            self.activate(pane, Some(i), window, cx);
            return view;
        }
        if self.settings.claude_location == "sidebar" {
            return self.open_claude_sidebar(window, cx);
        }
        self.open_claude(window, cx)
    }

    /// Ctrl+Esc: from the editor to the Claude Code input; from Claude Code back to the last editor.
    fn focus_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focused) = self.claude_views().into_iter().find(|c| c.focus_handle(cx).contains_focused(window, cx)) else {
            self.reveal_claude(window, cx);
            return;
        };
        match focused.read(cx).context_editor().filter(|e| self.views().contains(e)) {
            Some(editor) => self.reveal(&editor, window, cx),
            None => self.focus_active(window, cx),
        }
    }

    /// Alt+K: insert `@file#line` from the active editor into the Claude Code input.
    fn insert_at_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_view().filter(|v| v.read(cx).editor.path().is_some()) else { return };
        let claude = self.reveal_claude(window, cx);
        claude.update(cx, |c, cx| {
            c.set_context_editor(&editor, cx);
            c.insert_context_mention(cx);
        });
    }

    /// Send `prompt` to Claude Code (the existing one, or opened in the user's chosen place) with
    /// the active editor as its context.
    pub(super) fn ask_claude(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.active_view();
        let claude = self.reveal_claude(window, cx);
        claude.update(cx, |c, cx| {
            if let Some(editor) = &editor {
                c.set_context_editor(editor, cx);
            }
            c.submit(prompt, cx);
        });
    }

    /// A new chat tab (`agent`) in the project folder (or working folder), connected to the workspace.
    fn new_agent(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentView> {
        let cwd = self.claude_cwd();
        let view = cx.new(|cx| AgentView::new(agent, cwd, self.trusted, &self.settings, &self.theme, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&view, window, |this, claude, e: &OpenDiff, window, cx| this.open_diff(claude, e, window, cx)).detach();
        cx.subscribe_in(&view, window, |this, _, e: &OpenFile, window, cx| {
            // 1-based position from the link → LSP range (0-based).
            let (line, column) = (e.line.unwrap_or(1) - 1, e.column.unwrap_or(1) - 1);
            let at = serde_json::json!({"start": {"line": line, "character": column}});
            this.open_location(e.path.clone(), &at, window, cx);
        })
        .detach();
        cx.subscribe_in(&view, window, |this, _, _: &OpenClaudeSettings, window, cx| this.open_settings_search("claudeCode", window, cx)).detach();
        cx.subscribe_in(&view, window, |this, view, _: &AccountChanged, _, cx| this.account_changed(view.read(cx).agent(), cx)).detach();
        cx.subscribe_in(&view, window, |this, view, e: &ResumePreview, window, cx| this.resume_preview(view, e.0.clone(), window, cx)).detach();
        cx.subscribe_in(&view, window, |this, _, e: &RunInTerminal, window, cx| this.run_in_terminal(None, e.0.clone(), window, cx)).detach();
        cx.subscribe_in(&view, window, |this, _, _: &AskTrust, window, cx| this.ask_trust(window, cx)).detach();
        cx.subscribe_in(&view, window, |this, view, e: &CliUpdateEvent, window, cx| {
            let agent = view.read(cx).agent();
            match e {
                CliUpdateEvent::Start(installed) => this.update_cli(agent, installed.clone(), window, cx),
                CliUpdateEvent::Cancel => this.end_cli_update(agent, None, cx),
            }
        })
        .detach();
        cx.subscribe_in(&view, window, |this, view, _: &NewSession, window, cx| {
            let agent = view.read(cx).agent();
            this.open_agent(agent, window, cx);
        })
        .detach();
        cx.subscribe(&view, |this, claude, call: &agent_protocol::ToolCall, cx| {
            let task = this.agent_tool(call, cx);
            let call = call.clone();
            cx.spawn(async move |_, cx| {
                let result = task.await;
                claude.update(cx, |claude, _| claude.answer(&call, result));
            })
            .detach();
        })
        .detach();
        if let Some(editor) = self.active_view() {
            view.update(cx, |c, cx| c.set_context_editor(&editor, cx));
        }
        view
    }

    fn diff_views(&self) -> Vec<Entity<DiffView>> {
        let diff = |item: &Item| match item {
            Item::Diff(view) => Some(view.clone()),
            _ => None,
        };
        self.panes.iter().flat_map(|p| p.items.iter().filter_map(diff)).collect()
    }

    fn markdown_previews(&self) -> Vec<Entity<MarkdownPreview>> {
        let preview = |item: &Item| match item {
            Item::Preview(view) => Some(view.clone()),
            _ => None,
        };
        self.panes.iter().flat_map(|p| p.items.iter().filter_map(preview)).collect()
    }

    fn asset_views(&self) -> Vec<Entity<AssetView>> {
        let asset = |item: &Item| match item {
            Item::Asset(view) => Some(view.clone()),
            _ => None,
        };
        self.panes.iter().flat_map(|p| p.items.iter().filter_map(asset)).collect()
    }

    /// Preview for the active editor (Markdown or SVG): a new tab in the same pane, or in the next pane
    /// (`to_side`; a new pane on the right if there is none) with focus staying in the editor. A preview
    /// already open for that editor is shown again.
    pub(super) fn open_markdown_preview(&mut self, to_side: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let Some(kind) = previewable(view.read(cx)) else {
            return self.show_message("Preview is only available for Markdown and SVG files".into(), cx);
        };
        let source = self.active;
        let open = self.panes.iter().find_map(|p| {
            let i = p.items.iter().position(|item| item.preview_source(cx).as_ref() == Some(&view))?;
            Some((p.id, i))
        });
        if let Some((pane, i)) = open {
            self.activate(pane, Some(i), window, cx);
            if to_side && pane != source {
                self.activate(source, None, window, cx);
            }
            return;
        }
        let item = match kind {
            Previewable::Svg => Item::Asset(cx.new(|cx| AssetView::svg_preview(&view, &self.theme, window, cx))),
            Previewable::Markdown => {
                let search = self.find.active_query();
                let preview = cx.new(|cx| {
                    let mut preview = MarkdownPreview::new(&view, &self.settings, &self.theme, cx);
                    preview.set_search(search, cx);
                    preview
                });
                cx.subscribe_in(&preview, window, |this, _, e: &OpenFile, window, cx| this.open_path(e.path.clone(), window, cx)).detach();
                Item::Preview(preview)
            }
        };
        if to_side {
            let order = self.layout.panes();
            self.active = match order.iter().position(|p| *p == source).and_then(|i| order.get(i + 1)) {
                Some(&next) => next,
                None => {
                    let id = self.next_pane;
                    self.next_pane += 1;
                    self.panes.push(Pane::new(id, cx));
                    self.layout.split(source, id, Axis::Horizontal);
                    id
                }
            };
        }
        self.add_item(item, window, cx);
        if to_side {
            self.activate(source, None, window, cx);
        }
    }

    /// Show Source from the active preview tab: its source editor tab is activated (mounted again in this pane
    /// if already closed) with the cursor at the visible/selected block.
    pub(super) fn show_markdown_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.pane(self.active).active_item().cloned() else { return };
        let Some(source) = item.preview_source(cx) else { return };
        if self.views().contains(&source) {
            self.reveal(&source, window, cx);
        } else {
            self.add_item(Item::Editor(source.clone()), window, cx);
        }
        if let Item::Preview(preview) = item {
            let at = preview.read(cx).source_offset();
            source.update(cx, |v, cx| v.select_range(at..at, cx));
        }
    }

    /// Preview source editors that no longer have a tab (their tab closed, the preview still open).
    fn hidden_preview_sources(&self, cx: &App) -> Vec<Entity<EditorView>> {
        let views = self.views();
        let mut hidden: Vec<Entity<EditorView>> = self.panes.iter().flat_map(|p| &p.items).filter_map(|i| i.preview_source(cx)).filter(|s| !views.contains(s)).collect();
        hidden.dedup();
        hidden
    }

    /// Diff tab of a file change from Claude; if already open for the same tool, that tab
    /// is activated.
    fn open_diff(&mut self, claude: &Entity<AgentView>, e: &OpenDiff, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.panes.iter().find_map(|p| {
            let i = p.items.iter().position(|item| matches!(item, Item::Diff(d) if d.read(cx).key == e.key))?;
            Some((p.id, i))
        });
        if let Some((pane, i)) = open {
            return self.activate(pane, Some(i), window, cx);
        }
        let view = cx.new(|cx| {
            let mut view = DiffView::new(e.key.clone(), e.path.clone(), &e.before, &e.after, e.label, &self.settings, &self.theme, cx);
            if e.pending {
                view.watch(claude, cx);
            }
            view
        });
        self.add_diff(view, window, cx);
    }

    /// A new diff tab; the tab is closed when its view asks (`CloseDiff`).
    fn add_diff(&mut self, view: Entity<DiffView>, window: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(&view, window, |this, _, e: &crate::diff_view::OpenLocation, window, cx| {
            this.open_beside_diff(e.0.clone(), e.1, window, cx);
        })
        .detach();
        cx.subscribe_in(&view, window, |this, view, e: &crate::diff_view::BlockAction, window, cx| this.diff_block(view, e, window, cx)).detach();
        cx.subscribe_in(&view, window, |this, view, _: &CloseDiff, window, cx| {
            let item = Item::Diff(view.clone());
            if let Some(pane) = this.panes.iter().find(|p| p.items.contains(&item)).map(|p| p.id) {
                this.remove_item(pane, &item, window, cx);
            }
        })
        .detach();
        self.add_item(Item::Diff(view), window, cx);
    }

    /// The last active editor becomes the context source (file and selection) for the Claude Code tab.
    fn sync_claude_context(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_view() {
            for c in self.claude_views() {
                c.update(cx, |c, cx| c.set_context_editor(&editor, cx));
            }
        }
    }

    /// Open a folder as a project: explorer, quick open, search, and file watching.
    pub fn open_folder(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let root = std::path::absolute(&root).unwrap_or(root);
        // This window already has a folder: replace the whole Workspace like Close Folder, so the
        // tabs, terminals, Claude sessions, debugging, and language servers of the old folder aren't carried over.
        if self.project.is_some() {
            let confirm = self.confirm_save(self.dirty_documents(cx), window, cx);
            cx.spawn_in(window, async move |this, cx| {
                if confirm.await {
                    cx.update(|window, cx| {
                        // Save the session before the new folder restores its session (could be the same folder).
                        let dropped = this.update(cx, |this, cx| {
                            this.save_session(cx);
                            this.folder_drop.take()
                        });
                        let (settings, theme, message, extensions) = load_config(Vec::new());
                        window.replace_root(cx, |window, cx| {
                            let mut workspace = Workspace::new(settings, theme, message, extensions, window, cx);
                            workspace.open_folder(root, window, cx);
                            // The folder was dropped: its stage fades away over the new workspace.
                            workspace.folder_drop = dropped.ok().flatten();
                            workspace
                        });
                    })
                    .ok();
                }
            })
            .detach();
            return;
        }
        // Before the folder becomes a recent one.
        self.trusted = trust::is_trusted(&root);
        let mut project = Project::open(root.clone());
        project.exclude = self.settings.excluded_globs();
        project.exclude_git_ignore = self.settings.exclude_git_ignore;
        self.explorer = Explorer::default();
        self.explorer.rebuild(&project);
        self.files_cache = None;
        self.symbol_index = None;

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<(Vec<PathBuf>, Vec<PathBuf>)>();
        match project::watch(&root, move |paths, created| {
            let _ = tx.unbounded_send((paths, created));
        }) {
            Ok(watcher) => self._watcher = Some(watcher),
            Err(e) => self.show_message(format!("Failed to watch file changes: {e}"), cx),
        }
        self._watch_task = Some(cx.spawn(async move |this, cx| {
            while let Some((mut paths, mut created)) = rx.next().await {
                // Merge a burst of events (e.g. during a build) into one update.
                cx.background_executor().timer(Duration::from_millis(200)).await;
                while let Ok((more, more_created)) = rx.try_recv() {
                    paths.extend(more);
                    created.extend(more_created);
                }
                if this.update(cx, |this, cx| this.files_changed(paths, &created, cx)).is_err() {
                    break;
                }
            }
        }));

        for view in self.views() {
            view.update(cx, |v, _| v.project = Some(root.clone()));
        }
        self.project = Some(project);
        // Dock > right click > recent folders.
        if platform::MACOS {
            cx.add_recent_document(&root);
        }
        if let Err(e) = recent::remember(&root) {
            self.show_message(format!("Failed to save recent folders: {e}"), cx);
        }
        // Server roots follow the new folder.
        if self.lsp.is_running() {
            self.restart_language_servers(cx);
        }
        self.sidebar_visible = true;
        self.sidebar_view = SidebarView::Explorer;
        self.run_project_search(true, cx);
        self.refresh_git(Duration::ZERO, cx);
        self.restore_session(&root, window, cx);
        self.ask_trust(window, cx);
        cx.notify();
    }

    /// Save this folder's editor tabs along with their cursors and scroll, the open explorer folders,
    /// agent tabs and right side bar, and the left side bar view (`recent::save_session`).
    // ponytail: the split layout isn't saved, all tabs are restored into one pane (agent tabs after
    // editor tabs).
    fn save_session(&self, cx: &App) {
        let Some(project) = &self.project else { return };
        let tabs = self
            .views()
            .iter()
            .filter_map(|v| {
                let v = v.read(cx);
                let (cursor, top) = v.view_state();
                Some((v.editor.path()?, cursor, top))
            })
            .collect();
        let active = self.active_view().and_then(|v| v.read(cx).editor.path());
        let locked = self
            .panes
            .iter()
            .flat_map(|p| &p.items)
            .filter(|item| self.is_locked(item))
            .filter_map(|item| item.editor()?.read(cx).editor.path())
            .collect();
        let saved = |v: &Entity<AgentView>| {
            let locked = self.locked_tabs.contains(&v.entity_id());
            let v = v.read(cx);
            recent::SavedAgent { agent: v.agent().key().into(), id: v.session_id().map(Into::into), title: v.session_title().map(Into::into), locked }
        };
        let agent_tabs: Vec<&Entity<AgentView>> = self
            .panes
            .iter()
            .flat_map(|p| &p.items)
            .filter_map(|item| match item {
                Item::Claude(v) => Some(v),
                _ => None,
            })
            .collect();
        let active_agent = match self.pane(self.active).active_item() {
            Some(Item::Claude(active)) => agent_tabs.iter().position(|v| **v == *active),
            _ => None,
        };
        // A right side bar that is still empty and hidden doesn't need to be reopened.
        let docks = Agent::ALL
            .into_iter()
            .filter_map(|a| self.dock(a).filter(|v| v.read(cx).session_id().is_some() || (self.dock_visible && self.dock_agent == a)))
            .map(saved)
            .collect();
        let layout = recent::Layout {
            agents: agent_tabs.into_iter().map(saved).collect(),
            active_agent,
            docks,
            dock_shown: self.dock_visible.then(|| self.dock_agent.key().to_string()),
            sidebar: Some(self.sidebar_view.key()),
            sidebar_visible: self.sidebar_visible,
            locked,
        };
        // ponytail: called when the workspace is dropped, so a write failure can't be shown.
        let _ = recent::save_session(&project.root, (tabs, active, self.explorer.expanded_dirs(), layout));
    }

    /// Reopen the tabs saved for `root`; files that are gone are skipped.
    fn restore_session(&mut self, root: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tabs, active, expanded, layout)) = recent::session(root) else { return };
        if let Some(project) = &self.project {
            self.explorer.restore_expanded(project, expanded);
        }
        for (path, cursor, top) in tabs.into_iter().filter(|t| t.0.is_file()) {
            self.open_path(path.clone(), window, cx);
            let locked = layout.locked.contains(&path);
            if let Some(view) = self.active_view().filter(|v| v.read(cx).editor.path() == Some(path)) {
                if locked {
                    self.locked_tabs.insert(view.entity_id());
                }
                view.update(cx, |v, cx| v.restore_view_state(cursor, top, cx));
            }
        }
        if let Some(path) = active.filter(|p| p.is_file()) {
            self.open_path(path, window, cx);
        }
        self.restore_layout(layout, window, cx);
    }

    /// Agent tabs and right side bar (their sessions resumed), then the left side bar view.
    fn restore_layout(&mut self, layout: recent::Layout, window: &mut Window, cx: &mut Context<Self>) {
        let resume = |view: &Entity<AgentView>, agent: Agent, saved: recent::SavedAgent, cx: &mut Context<Self>| {
            if let Some(id) = saved.id {
                let title = saved.title.filter(|t| !t.is_empty()).unwrap_or_else(|| agent.name().into());
                let info = agent_protocol::SessionInfo::new(id, title, std::time::SystemTime::now());
                view.update(cx, |v, cx| v.resume(info, cx));
            }
        };
        let mut tabs = Vec::new();
        for saved in layout.agents {
            let Some(agent) = Agent::from_key(&saved.agent) else { continue };
            let view = self.open_agent(agent, window, cx);
            if saved.locked {
                self.locked_tabs.insert(view.entity_id());
            }
            resume(&view, agent, saved, cx);
            tabs.push(view);
        }
        let docks_open = self.dock_visible;
        let focused_dock = self.dock_agent;
        for saved in layout.docks {
            let Some(agent) = Agent::from_key(&saved.agent) else { continue };
            let view = self.open_agent_sidebar(agent, window, cx);
            resume(&view, agent, saved, cx);
        }
        match layout.dock_shown.as_deref().and_then(Agent::from_key) {
            Some(agent) if self.dock(agent).is_some() => (self.dock_agent, self.dock_visible) = (agent, true),
            _ => (self.dock_agent, self.dock_visible) = (focused_dock, docks_open),
        }
        // The last active tab: that agent tab; if it's an editor tab, `open_path` above already activated it.
        if let Some(view) = layout.active_agent.and_then(|i| tabs.get(i)) {
            let id = view.entity_id();
            let place = self.panes.iter().find_map(|p| Some((p.id, p.items.iter().position(|item| item.entity_id() == id)?)));
            if let Some((pane, i)) = place {
                self.activate(pane, Some(i), window, cx);
            }
        } else if let Some(view) = self.active_view() {
            window.focus(&view.focus_handle(cx), cx);
        }
        if let Some(view) = layout.sidebar.as_deref().and_then(SidebarView::from_key) {
            match view {
                SidebarView::Sessions(agent) => self.show_sessions(agent, cx),
                SidebarView::Debug => self.show_debug(cx),
                SidebarView::Extensions => self.show_extensions(cx),
                view => self.show_sidebar(view, cx),
            }
            self.sidebar_visible = layout.sidebar_visible;
        }
    }

    fn open_folder_action(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                this.update_in(cx, |this, window, cx| this.open_folder(path, window, cx)).ok();
            }
        })
        .detach();
    }

    /// Files/folders dragged into the window from outside. Files are opened as tabs. Folders: if this window
    /// has no folder yet it's opened right here; if it does, the target it was dropped on decides (this
    /// window, replacing the current folder, or a new one, see `folder_drop`); dropped elsewhere the user is asked. Other folders from the same drop
    /// always go to new windows (one window only holds one folder).
    fn drop_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let (mut folders, files): (Vec<PathBuf>, Vec<PathBuf>) = paths.iter().cloned().partition(|p| p.is_dir());
        for file in files {
            self.open_path(file, window, cx);
        }
        if folders.is_empty() {
            return;
        }
        let place = self.land_folder_drop();
        let first = folders.remove(0);
        let open_new = move |paths: Vec<PathBuf>, this: &mut Self, window: &Window, cx: &mut Context<Self>| {
            for path in paths {
                if let Err(e) = open_window_like(vec![path], window, cx) {
                    this.show_message(format!("Failed to open window: {e:#}"), cx);
                }
            }
        };
        let name = first.file_name().map_or_else(|| first.display().to_string(), |n| n.to_string_lossy().into_owned());
        let detail = match folders.len() {
            0 => "Open it in this window (replacing the current folder) or in a new window?".to_string(),
            n => format!("Open it in this window (replacing the current folder) or in a new window? The other {n} folder(s) open in new windows."),
        };
        let open = move |place: folder_drop::Place, this: &mut Self, window: &mut Window, cx: &mut Context<Self>| match place {
            folder_drop::Place::ThisWindow => {
                this.open_folder(first.clone(), window, cx);
                open_new(folders.clone(), this, window, cx);
            }
            folder_drop::Place::NewWindow => open_new(std::iter::once(&first).chain(&folders).cloned().collect(), this, window, cx),
        };
        if place.is_some() && !cx.reduce_motion() {
            cx.spawn_in(window, async move |this, cx| {
                // A little longer than the dive: its clock starts with the next frame.
                cx.background_executor().timer(folder_drop::DIVE + Duration::from_millis(40)).await;
                this.update_in(cx, |this, window, cx| {
                    open(place.expect("checked above"), this, window, cx);
                    this.folder_drop_opened(cx);
                })
                .ok();
            })
            .detach();
            return;
        }
        if let Some(place) = place.or(self.project.is_none().then_some(folder_drop::Place::ThisWindow)) {
            open(place, self, window, cx);
            return self.folder_drop_opened(cx);
        }
        // Dropped outside both targets (on the terminal, a side bar): ask.
        let answer = window.prompt(
            PromptLevel::Info,
            &format!("Open folder \"{name}\"?"),
            Some(&detail),
            &["This Window", "New Window", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let choice = answer.await;
            this.update_in(cx, |this, window, cx| match choice {
                Ok(0) => open(folder_drop::Place::ThisWindow, this, window, cx),
                Ok(1) => open(folder_drop::Place::NewWindow, this, window, cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Close the folder like VS Code: after unsaved files are confirmed, the window is filled with
    /// a new empty `Workspace`. The old workspace is dropped along with its language servers, terminals, Claude
    /// sessions, debugging, watcher, and tabs, just like when its window is closed.
    fn close_folder(&mut self, _: &CloseFolder, window: &mut Window, cx: &mut Context<Self>) {
        if self.project.is_none() {
            return;
        }
        let confirm = self.confirm_save(self.dirty_documents(cx), window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if confirm.await {
                cx.update(|window, cx| {
                    // ponytail: failing to write the marker only means the folder is restored again on start.
                    let _ = recent::forget_last();
                    let (settings, theme, message, extensions) = load_config(Vec::new());
                    window.replace_root(cx, |window, cx| Workspace::new(settings, theme, message, extensions, window, cx));
                })
                .ok();
            }
        })
        .detach();
    }

    /// Files changed on disk: refresh the explorer and reload documents that have no
    /// unsaved changes.
    // ponytail: documents being edited are left alone (no conflict dialog), and files outside the
    // project folder are not watched.
    fn files_changed(&mut self, paths: Vec<PathBuf>, created: &[PathBuf], cx: &mut Context<Self>) {
        self.reload_settings_if_changed(&paths, cx);
        // A build writing into a gitignored folder (`target/`, `node_modules/`) changes neither the
        // file list nor, unless git tracks files there, any status: the next Ctrl+P doesn't walk the
        // disk again and no `git` processes are started for it.
        let ignored = self.project.as_ref().and_then(|p| p.ignored_top_dirs(&paths));
        if ignored.is_none() {
            self.files_cache = None;
            self.symbol_index = None;
            // Anything in `.git` may change what is tracked.
            if paths.iter().any(|p| p.components().any(|c| c.as_os_str() == ".git")) {
                self.git.tracked_in.clear();
            }
        }
        self.debug_files_changed(&paths);
        self.lsp_files_changed(&paths, created);
        self.git_paths_changed(&paths);
        if !ignored.is_some_and(|dirs| self.git_untouched_by(&dirs, cx)) {
            self.refresh_git(Duration::from_millis(300), cx);
        }
        if let Some(project) = &self.project {
            self.explorer.paths_changed(project, &paths);
        }
        let mut reloaded: Vec<Entity<EditorView>> = Vec::new();
        // Including preview sources whose editor tab is already closed, so the preview keeps following
        // the file on disk.
        for view in self.views().into_iter().chain(self.hidden_preview_sources(cx)) {
            let editor = &view.read(cx).editor;
            let Some(path) = editor.path() else { continue };
            if editor.is_dirty()
                || !paths.contains(&path)
                || reloaded.iter().any(|r| r.read(cx).editor.same_document(editor))
            {
                continue;
            }
            reloaded.push(view.clone());
            if let Ok(text) = std::fs::read_to_string(&path) {
                view.update(cx, |view, cx| view.reload_from_disk(&text, cx));
            }
        }
        // The document contents match the disk again, as if just saved: servers that check on
        // save (rust-analyzer → cargo check) update diagnostics, e.g. after a Claude edit.
        for path in reloaded.iter().filter_map(|v| v.read(cx).editor.path()).collect::<Vec<_>>() {
            self.lsp_did_save(&path, cx);
        }
        cx.notify();
    }

    fn pane(&self, id: usize) -> &Pane {
        self.panes.iter().find(|p| p.id == id).expect("pane registered")
    }

    fn pane_mut(&mut self, id: usize) -> &mut Pane {
        self.panes.iter_mut().find(|p| p.id == id).expect("pane registered")
    }

    /// The editor in the active tab (`None` if the active tab is not an editor).
    fn active_view(&self) -> Option<Entity<EditorView>> {
        self.pane(self.active).active_item().and_then(Item::editor).cloned()
    }

    /// The active tab's document for Save/Save As: also the new side of an editable diff tab.
    fn active_document(&self, cx: &App) -> Option<Entity<EditorView>> {
        self.pane(self.active).active_item().and_then(|i| i.document(cx))
    }

    /// Editors of the new side of all editable diff tabs.
    fn diff_editors(&self, cx: &App) -> Vec<Entity<EditorView>> {
        self.diff_views().into_iter().filter_map(|d| d.read(cx).editor()).collect()
    }

    fn focus_active(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle(cx), cx);
    }

    fn new_view(&self, editor: Editor, cx: &mut Context<Self>) -> Entity<EditorView> {
        let search = self.find.active_query();
        let view = cx.new(|cx| {
            let mut view = EditorView::new(editor, &self.settings, &self.theme, cx);
            view.project = self.project.as_ref().map(|p| p.root.clone());
            view.set_search(search, cx);
            view
        });
        cx.observe(&view, |this, view, cx| {
            this.schedule_autosave(&view, cx);
            // A task checkbox in a preview whose source no longer has a tab: there is no tab to
            // save it, so it is saved directly.
            let editor = &view.read(cx).editor;
            if editor.is_dirty() && editor.path().is_some() && this.hidden_preview_sources(cx).contains(&view) {
                this.save_view(&view, false, cx).detach();
            }
            // A preview whose source is another split of the same document also needs the new text.
            for preview in this.markdown_previews() {
                preview.update(cx, |p, cx| p.refresh(cx));
            }
            for asset in this.asset_views() {
                asset.update(cx, |a, cx| a.refresh(cx));
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&view, |this, view, event, cx| this.on_editor_event(view, event, cx)).detach();
        self.view_diagnostics(&view, cx);
        self.load_diff_base(&view, cx);
        view
    }

    /// Show `item` as a new tab to the right of the active tab in the active pane.
    fn add_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane_mut(self.active);
        let i = if pane.items.is_empty() { 0 } else { pane.active + 1 };
        pane.items.insert(i, item);
        pane.active = i;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn activate(&mut self, pane: usize, item: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.active = pane;
        if let Some(i) = item {
            let p = self.pane_mut(pane);
            p.active = i.min(p.items.len().saturating_sub(1));
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Activate the pane and tab containing `view`.
    fn reveal(&mut self, view: &Entity<EditorView>, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.panes.iter().find_map(|p| Some((p.id, p.items.iter().position(|v| v.editor() == Some(view))?)));
        if let Some((pane, i)) = found {
            self.activate(pane, Some(i), window, cx);
        }
    }

    /// Open a file as a tab, or a folder as a project.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if path.is_dir() {
            return self.open_folder(path, window, cx);
        }
        let path = std::path::absolute(&path).unwrap_or(path);
        match crate::asset_view::kind(&path) {
            Some(kind) => self.open_asset(path, kind, window, cx),
            None => self.open_text(path, window, cx),
        }
    }

    /// Decoded images of hidden tabs are kept for quick switching, up to [`HIDDEN_IMAGE_BYTES`] in total (most
    /// recently shown first); the others are read again when their tab is shown.
    fn unload_hidden_images(&mut self, cx: &mut Context<Self>) {
        let hidden = self.panes.iter().flat_map(|p| p.items.iter().enumerate().filter(|(i, _)| *i != p.active));
        let mut images: Vec<_> = hidden.filter_map(|(_, item)| if let Item::Asset(a) = item { Some(a.clone()) } else { None }).filter(|a| a.read(cx).image_bytes() > 0).collect();
        images.sort_by_key(|a| std::cmp::Reverse(a.read(cx).drawn));
        let mut total = 0;
        for image in images {
            total += image.read(cx).image_bytes();
            if total > HIDDEN_IMAGE_BYTES {
                image.update(cx, |a, cx| a.unload(cx));
            }
        }
    }

    fn open_asset(&mut self, path: PathBuf, kind: crate::asset_view::Kind, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.panes.iter().find_map(|p| Some((p.id, p.items.iter().position(|i| matches!(i, Item::Asset(a) if a.read(cx).path() == path))?)));
        if let Some((pane, i)) = open {
            return self.activate(pane, Some(i), window, cx);
        }
        let view = cx.new(|cx| AssetView::new(path, kind, &self.theme, window, cx));
        cx.subscribe_in(&view, window, |this, view, _: &crate::asset_view::OpenAsText, window, cx| {
            let path = view.read(cx).path().to_path_buf();
            this.open_text(path, window, cx);
        })
        .detach();
        self.add_item(Item::Asset(view), window, cx);
    }

    /// Open a file as a text document, including files usually shown as assets (Lottie JSON).
    fn open_text(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let is_path = |v: &Entity<EditorView>, cx: &App| v.read(cx).editor.path().as_deref() == Some(path.as_path());
        if let Some(i) = self.pane(self.active).items.iter().position(|v| v.editor().is_some_and(|v| is_path(v, cx))) {
            return self.activate(self.active, Some(i), window, cx);
        }
        // Already open in another pane (or in a diff tab): show the same document, not a second copy.
        let shared = self.views().into_iter().chain(self.diff_editors(cx)).find(|v| is_path(v, cx)).map(|v| v.read(cx).editor.new_view());
        let editor = match shared {
            Some(editor) => editor,
            None => {
                // Missing files fall through to the read error below.
                if path.is_file() && !crate::asset_view::opens_as_text(&path) {
                    return self.open_asset(path, crate::asset_view::Kind::Binary, window, cx);
                }
                // ponytail: synchronous read on the UI thread; move to the background executor for very large files.
                let text = match std::fs::read(&path) {
                    Ok(bytes) => match String::from_utf8(bytes) {
                        Ok(text) => text,
                        Err(_) => return self.open_asset(path, crate::asset_view::Kind::Binary, window, cx),
                    },
                    Err(e) => return self.show_message(format!("Failed to open {}: {e}", path.display()), cx),
                };
                let editor = Editor::new(Buffer::from_text(&text), Some(path.clone()));
                if let Some(reason) = syntax::missing_grammar(&path) {
                    self.panel.log(&format!("No syntax highlighting for {}: {reason}", path.display()));
                }
                editor
            }
        };
        // Large file: the first parse on another thread, picked up before the first render gets to parse
        // synchronously. Meanwhile the text is shown without colors.
        let parse = editor.parse_job();
        let view = self.new_view(editor, cx);
        if let Some((version, job)) = parse {
            let weak = view.downgrade();
            cx.spawn(async move |_, cx| {
                let parsed = cx.background_executor().spawn(async move { job() }).await;
                weak.update(cx, |v, cx| {
                    if v.editor.finish_parse(version, parsed) {
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        self.add_item(Item::Editor(view), window, cx);
    }

    /// Open a file in the config folder (`settings.json`, `keybindings.json`). A file that doesn't exist yet
    /// is opened as an empty document with that path, and only created when saved.
    fn open_config_file(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = platform::config_dir() else {
            return self.show_message("Config folder not found".into(), cx);
        };
        let path = dir.join(name);
        if path.exists() {
            return self.open_path(path, window, cx);
        }
        let parent = path.parent().unwrap_or(&dir);
        if let Err(e) = std::fs::create_dir_all(parent) {
            return self.show_message(format!("Failed to create {}: {e}", parent.display()), cx);
        }
        let template = match name {
            "keybindings.json" => "[\n    \n]\n",
            _ if name.starts_with("snippets/") => templates::NEW_SNIPPETS_FILE,
            _ => "{\n    \n}\n",
        };
        let view = self.new_view(Editor::new(Buffer::from_text(template), Some(path)), cx);
        self.add_item(Item::Editor(view), window, cx);
    }

    /// Show `message` as a toast (and log it in Output). The toast disappears by itself after
    /// [`TOAST_TIMEOUT`], except while the mouse is over it. Failures are also reported to the developers with the caller's
    /// location; text that doesn't come from Tubruk goes to [`Self::toast`] instead.
    #[track_caller]
    fn show_message(&mut self, message: String, cx: &mut Context<Self>) {
        crate::crash_reports::record_error(&message, std::panic::Location::caller());
        self.toast(message, false, cx);
    }

    /// Like [`Self::show_message`], for news that something succeeded.
    fn show_success(&mut self, message: String, cx: &mut Context<Self>) {
        self.toast(message, true, cx);
    }

    fn toast(&mut self, message: String, ok: bool, cx: &mut Context<Self>) {
        self.panel.log(&message);
        let id = push_toast(&mut self.toasts, &mut self.next_toast, message.into());
        if let Some(t) = self.toasts.last_mut() {
            t.ok = ok;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TOAST_TIMEOUT).await;
                let hovered = this.update(cx, |this, cx| {
                    if this.toast_hovered == Some(id) {
                        return true;
                    }
                    this.close_toast(id, cx);
                    false
                });
                if !matches!(hovered, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// The Copy button of toast `id` becomes a check for 1.5 seconds.
    fn flash_toast_copied(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toast_copied = Some(id);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            this.update(cx, |this, cx| {
                if this.toast_copied == Some(id) {
                    this.toast_copied = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn close_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        // Fade out first; removed in the render after its animation finishes.
        if let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id && t.closing.is_none()) {
            toast.closing = Some(anim::Closing::new(()));
        }
        if self.toast_hovered == Some(id) {
            self.toast_hovered = None;
        }
        cx.notify();
    }

    /// One view per document with unsaved changes.
    fn dirty_documents(&self, cx: &App) -> Vec<Entity<EditorView>> {
        let mut out: Vec<Entity<EditorView>> = Vec::new();
        // Editable diff tabs also hold documents (possibly the only one).
        for view in self.views().into_iter().chain(self.diff_editors(cx)) {
            let editor = &view.read(cx).editor;
            if editor.is_dirty() && !out.iter().any(|o| o.read(cx).editor.same_document(editor)) {
                out.push(view.clone());
            }
        }
        out
    }

    /// Ask "save?" for unsaved changes before the app exits (macOS Quit);
    /// `None` if there is nothing to ask.
    pub(crate) fn confirm_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Task<bool>> {
        let dirty = self.dirty_documents(cx);
        (!dirty.is_empty()).then(|| self.confirm_save(dirty, window, cx))
    }

    /// Ask "save?" for each view in turn. Resolves `false` if the user
    /// cancels or saving fails.
    fn confirm_save(&mut self, views: Vec<Entity<EditorView>>, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        cx.spawn_in(window, async move |this, cx| {
            for view in views {
                let answer = this.update_in(cx, |this, window, cx| {
                    this.reveal(&view, window, cx);
                    // The dialog is drawn in the window, which may be minimized or behind another one.
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                    let message = format!("Save changes to {}?", view.read(cx).title());
                    window.prompt(
                        PromptLevel::Warning,
                        &message,
                        Some("Your changes will be lost if you don't save them."),
                        &["Save", "Don't Save", "Cancel"],
                        cx,
                    )
                });
                let Ok(answer) = answer else { return false };
                match answer.await {
                    Ok(0) => {
                        let Ok(saved) = this.update(cx, |this, cx| this.save_view(&view, false, cx)) else { return false };
                        if !saved.await {
                            return false;
                        }
                    }
                    Ok(1) => {}
                    _ => return false,
                }
            }
            true
        })
    }

    // ---------- file commands ----------

    fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        // `files.eol`: line ending of new files (`auto` = the OS default).
        let mut buffer = Buffer::from_text("");
        let crlf = match self.settings.eol.as_str() {
            "\r\n" => true,
            "\n" => false,
            _ => platform::SETTINGS_OS == "windows",
        };
        if crlf {
            buffer.line_ending = editor::LineEnding::CrLf;
        }
        // The smallest number not used by another new file that is still open (like VS Code).
        let used: Vec<usize> = self.views().iter().map(|v| &v.read(cx).editor).filter(|e| e.path().is_none()).map(|e| e.untitled_number()).collect();
        let mut editor = Editor::new(buffer, None);
        editor.set_untitled_number((1..).find(|n| !used.contains(n)).expect("unbounded"));
        let view = self.new_view(editor, cx);
        self.add_item(Item::Editor(view), window, cx);
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                this.update_in(cx, |this, window, cx| {
                    for path in paths {
                        this.open_path(path, window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_document(cx) else { return };
        // Like VS Code: `editor.codeActionsOnSave` (e.g. ESLint fix all), then
        // `editor.formatOnSave`, each at most `FORMAT_ON_SAVE_TIMEOUT`, then save.
        let actions = self.code_actions_on_save(&view, window, cx);
        let format_on_save = view.read(cx).settings().format_on_save;
        if actions.is_none() && !format_on_save {
            return self.save_view(&view, false, cx).detach();
        }
        cx.spawn(async move |this, cx| {
            if let Some(actions) = actions {
                futures::future::select(actions, cx.background_executor().timer(FORMAT_ON_SAVE_TIMEOUT)).await;
            }
            let format = this.update(cx, |this, cx| format_on_save.then(|| this.format_view(&view, cx)).flatten());
            if let Ok(Some(format)) = format {
                futures::future::select(format, cx.background_executor().timer(FORMAT_ON_SAVE_TIMEOUT)).await;
            }
            this.update(cx, |this, cx| this.save_view(&view, false, cx).detach()).ok();
        })
        .detach();
    }

    fn save_as(&mut self, _: &SaveAs, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_document(cx) {
            self.save_view(&view, true, cx).detach();
        }
    }

    /// Save the document of `view`; ask for a path via a dialog if `ask_path` or the document
    /// has no path yet. Resolves `true` if saved.
    fn save_view(&mut self, view: &Entity<EditorView>, ask_path: bool, cx: &mut Context<Self>) -> Task<bool> {
        let current = view.read(cx).editor.path();
        if !ask_path && let Some(path) = &current {
            return Task::ready(self.write_to(view, path.clone(), false, cx));
        }
        let dir = current
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let name = current.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
        let rx = cx.prompt_for_new_path(&dir, name.as_deref());
        let view = view.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return false };
            this.update(cx, |this, cx| this.write_to(&view, path, false, cx)).unwrap_or(false)
        })
    }

    /// Write the document of `view` to `path`; `auto` = auto save (the cursor line is not trimmed).
    fn write_to(&mut self, view: &Entity<EditorView>, path: PathBuf, auto: bool, cx: &mut Context<Self>) -> bool {
        // Settings for the target file's language (Save As can change the language), then `.editorconfig`
        // overrides them for this file.
        let s = &self.settings.for_language(&crate::editor_view::language_id(&path));
        let config = if s.editorconfig { settings::editorconfig(&path) } else { Default::default() };
        let opts = editor::SaveOptions {
            trim_trailing_whitespace: config.trim_trailing_whitespace.unwrap_or(s.trim_trailing_whitespace),
            insert_final_newline: config.insert_final_newline.unwrap_or(s.insert_final_newline),
            trim_final_newlines: s.trim_final_newlines,
            keep_cursor_lines: auto,
        };
        view.update(cx, |view, cx| {
            if let Some(crlf) = config.crlf {
                view.editor.set_line_ending(if crlf { editor::LineEnding::CrLf } else { editor::LineEnding::Lf });
            }
            if view.editor.apply_save_edits(&opts) {
                cx.notify();
            }
        });
        let text = view.read(cx).editor.buffer().to_text();
        self.history_before_save(&path);
        match platform::write_atomic(&path, text.as_bytes()) {
            Ok(()) => {
                self.history_after_save(&path, &text, auto);
                self.templates_saved(&path);
                if !auto {
                    self.saved_tab = Some((view.entity_id(), std::time::Instant::now()));
                }
                if !auto && let Some(pets) = &mut self.pets {
                    pets.saved = true;
                }
                view.update(cx, |view, cx| {
                    view.editor.mark_saved(path.clone());
                    cx.notify();
                });
                self.lsp_did_save(&path, cx);
                // settings.json in the config folder isn't watched by the project watcher.
                self.reload_settings_if_changed(&[path], cx);
                cx.notify();
                true
            }
            Err(e) => {
                self.show_message(format!("Failed to save {}: {e}", path.display()), cx);
                false
            }
        }
    }

    // ---------- tab & pane ----------

    fn close_active_editor(&mut self, _: &CloseActiveEditor, window: &mut Window, cx: &mut Context<Self>) {
        match self.pane(self.active).active_item().cloned() {
            Some(item) => self.close_item(self.active, item, window, cx),
            // Cmd+W in an empty window closes it, like other Mac apps.
            None if platform::MACOS && self.panes.len() == 1 => self.close_window(window, cx),
            None => self.remove_pane(self.active, window, cx),
        }
    }

    /// Close this window, asking to save unsaved changes first.
    pub(crate) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(confirm) = self.confirm_quit(window, cx) else { return window.remove_window() };
        cx.spawn_in(window, async move |_, cx| {
            if confirm.await {
                cx.update(|window, _| window.remove_window()).ok();
            }
        })
        .detach();
    }

    /// The folder open in this window.
    pub(crate) fn root(&self) -> Option<&Path> {
        self.project.as_ref().map(|p| p.root.as_path())
    }

    fn is_locked(&self, item: &Item) -> bool {
        self.locked_tabs.contains(&item.entity_id())
    }

    fn toggle_tab_lock(&mut self, item: &Item, cx: &mut Context<Self>) {
        let id = item.entity_id();
        if !self.locked_tabs.remove(&id) {
            self.locked_tabs.insert(id);
        }
        cx.notify();
    }

    fn toggle_active_tab_lock(&mut self, _: &ToggleTabLock, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.pane(self.active).active_item().cloned() {
            self.toggle_tab_lock(&item, cx);
        }
    }

    /// Ask before locked tabs among `items` are closed. Resolves to the tabs to close, `None` = cancelled.
    fn confirm_locked(&mut self, items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) -> Task<Option<Vec<Item>>> {
        let locked: Vec<&Item> = items.iter().filter(|i| self.is_locked(i)).collect();
        let (message, detail) = match locked[..] {
            [] => return Task::ready(Some(items)),
            [item] => (format!("\"{}\" is locked", item.title(cx)), "Close it anyway?"),
            _ => (format!("{} tabs are locked", locked.len()), "Close them anyway?"),
        };
        let buttons: &[&str] = if locked.len() == items.len() { &["Close", "Cancel"] } else { &["Close All", "Keep Locked Tabs", "Cancel"] };
        let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), buttons, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok()?;
            this.read_with(cx, |this, _| closing_after_prompt(items, |i| this.is_locked(i), answer)).ok()?
        })
    }

    fn close_item(&mut self, pane: usize, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_locked(&item) {
            return self.close_unlocked(pane, item, window, cx);
        }
        let confirm = self.confirm_locked(vec![item.clone()], window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if confirm.await.is_some() {
                this.update_in(cx, |this, window, cx| this.close_unlocked(pane, item, window, cx)).ok();
            }
        })
        .detach();
    }

    /// Close a tab that isn't locked, or whose lock was already asked about.
    fn close_unlocked(&mut self, pane: usize, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = item.document(cx).filter(|_| matches!(item, Item::Editor(_) | Item::Diff(_))) else {
            return self.remove_item(pane, &item, window, cx);
        };
        let editor = &view.read(cx).editor;
        // A document still shown in another pane isn't gone, so there's no need to ask.
        if !editor.is_dirty() || editor.view_count() > 1 {
            return self.remove_item(pane, &item, window, cx);
        }
        let confirm = self.confirm_save(vec![view.clone()], window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if confirm.await {
                this.update_in(cx, |this, window, cx| this.remove_item(pane, &item, window, cx)).ok();
            }
        })
        .detach();
    }

    /// Close several tabs of `pane` at once (Close Others/All/to the Right): locked tabs are asked
    /// about first, then changed documents no longer shown in another tab, once per document.
    fn close_items(&mut self, pane: usize, items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) {
        let unlocked = self.confirm_locked(items, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(items) = unlocked.await else { return };
            let confirm = this.update_in(cx, |this, window, cx| {
                let views: Vec<&Entity<EditorView>> = items.iter().filter_map(Item::editor).collect();
                let editors: Vec<&Editor> = views.iter().map(|v| &v.read(cx).editor).collect();
                let ask: Vec<Entity<EditorView>> = unsaved_after_close(&editors).into_iter().map(|i| views[i].clone()).collect();
                this.confirm_save(ask, window, cx)
            });
            let Ok(confirm) = confirm else { return };
            if confirm.await {
                this.update_in(cx, |this, window, cx| {
                    items.iter().for_each(|item| this.remove_item(pane, item, window, cx));
                    // Several gaps closing at once would overlap: only the remaining tabs slide.
                    this.closed_tabs.clear();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Open a file in a new pane to the right of the active pane.
    fn open_to_side(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_pane;
        self.next_pane += 1;
        self.panes.push(Pane::new(id, cx));
        self.layout.split(self.active, id, Axis::Horizontal);
        self.active = id;
        self.open_path(path, window, cx);
        // Failed to open (not UTF-8, unreadable): don't leave an empty pane behind.
        if self.pane(id).items.is_empty() {
            self.remove_pane(id, window, cx);
        }
    }

    fn remove_item(&mut self, pane: usize, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.panes.iter().find(|p| p.id == pane) else { return };
        let Some(i) = p.items.iter().position(|v| v == item) else { return };
        // A tab is closed (e.g. Ctrl+W) while a tab in this pane is still being dragged: the index and pane in
        // `tab_drag` become stale, so the drag is cancelled.
        if self.tab_drag.as_ref().is_some_and(|d| d.pane == pane) {
            self.tab_drag = None;
        }
        if !cx.reduce_motion() {
            self.keep_closed_tab(pane, item);
        }
        let Some(p) = self.panes.iter().find(|p| p.id == pane) else { return };
        // Tabs to its right start from their old positions then slide to close the gap.
        let width = self.slots(pane).get(i).map_or(0., |s| s.1);
        let right: Vec<_> = p.items[i + 1..].iter().map(|v| v.entity_id()).collect();
        for id in right {
            *self.tab_offsets.entry(id).or_insert(0.) += width;
        }
        let p = self.pane_mut(pane);
        let removed = p.items.remove(i);
        self.locked_tabs.remove(&removed.entity_id());
        if let Item::Editor(view) = &removed {
            self.detach_preview_source(view, cx);
        }
        let p = self.pane_mut(pane);
        // Closing the active tab → the tab to its right (or left if it's the last) becomes active.
        if i < p.active || p.active >= p.items.len() {
            p.active = p.active.saturating_sub(1);
        }
        if p.items.is_empty() && self.panes.len() > 1 {
            return self.remove_pane(pane, window, cx);
        }
        if pane == self.active {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// Editor tab `view` is closed: previews sourced from it move to another tab of the same
    /// document, or keep holding `view` without a tab. Unsaved changes (the user chose
    /// Don't Save) are discarded by reloading the contents from disk.
    fn detach_preview_source(&mut self, view: &Entity<EditorView>, cx: &mut Context<Self>) {
        let previews: Vec<Item> = self.panes.iter().flat_map(|p| &p.items).filter(|i| i.preview_source(cx).as_ref() == Some(view)).cloned().collect();
        if previews.is_empty() {
            return;
        }
        let editor = &view.read(cx).editor;
        let other = self.views().into_iter().find(|v| v != view && v.read(cx).editor.same_document(editor));
        match other {
            Some(other) => previews.iter().for_each(|p| match p {
                Item::Preview(p) => p.update(cx, |p, cx| p.set_source(&other, cx)),
                Item::Asset(a) => a.update(cx, |a, cx| a.set_source(&other, cx)),
                _ => {}
            }),
            None if editor.is_dirty() => {
                if let Some(text) = editor.path().and_then(|path| std::fs::read_to_string(path).ok()) {
                    view.update(cx, |v, cx| v.reload_from_disk(&text, cx));
                }
            }
            None => {}
        }
    }

    /// Remove an empty pane; focus moves to the previous pane.
    fn remove_pane(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.layout.panes();
        let pos = order.iter().position(|p| *p == id).unwrap_or(0);
        if !self.layout.remove(id) {
            return;
        }
        self.panes.retain(|p| p.id != id);
        if self.active == id {
            self.active = self.layout.panes()[pos.saturating_sub(1)];
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// A new pane beside the active pane, containing the active tab (the same document).
    fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_pane;
        self.next_pane += 1;
        let mut pane = Pane::new(id, cx);
        if let Some(view) = self.active_view() {
            let editor = view.read(cx).editor.new_view();
            pane.items.push(Item::Editor(self.new_view(editor, cx)));
        }
        self.panes.push(pane);
        self.layout.split(self.active, id, axis);
        self.activate(id, None, window, cx);
    }

    fn cycle_editor(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane(self.active);
        if pane.items.is_empty() {
            return;
        }
        let i = (pane.active as isize + step).rem_euclid(pane.items.len() as isize) as usize;
        self.activate(self.active, Some(i), window, cx);
    }

    // ponytail: switching groups follows pane order, not on-screen direction; add
    // position-based focusLeft/Right/Above/BelowGroup if layouts get more complex.
    fn cycle_group(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.layout.panes();
        let pos = order.iter().position(|p| *p == self.active).unwrap_or(0);
        let id = order[(pos as isize + step).rem_euclid(order.len() as isize) as usize];
        self.activate(id, None, window, cx);
    }

    fn focus_group(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&id) = self.layout.panes().get(n) {
            self.activate(id, None, window, cx);
        }
    }

    // ---------- theme ----------

    /// All editor tabs plus single-line inputs (find bar, project search, commit message, debug
    /// console, picker).
    fn views_and_inputs(&self) -> Vec<Entity<EditorView>> {
        let inputs = [
            &self.find.query,
            &self.find.replace,
            &self.project_search.query,
            &self.project_search.replace,
            &self.git.message,
            &self.debug.console_input,
            &self.claude_sessions.search,
            &self.codex_sessions.search,
            &self.gemini_sessions.search,
        ]
        .into_iter()
        .cloned()
        .chain(self.picker.as_ref().map(|p| p.input.clone()))
        .chain(self.settings_ui.iter().flat_map(|ui| ui.inputs().cloned()));
        self.views().into_iter().chain(inputs).collect()
    }

    /// Apply the theme to the workspace and all editors/inputs.
    pub(super) fn set_theme(&mut self, theme: theme::Theme, cx: &mut Context<Self>) {
        for view in self.views_and_inputs() {
            view.update(cx, |view, cx| view.set_theme(&theme, cx));
        }
        for t in self.panel.terminals().cloned().collect::<Vec<_>>() {
            t.update(cx, |t, cx| t.set_theme(&theme, cx));
        }
        for c in self.claude_views() {
            c.update(cx, |c, cx| c.set_theme(&theme, cx));
        }
        for d in self.diff_views() {
            d.update(cx, |d, cx| d.set_theme(&theme, cx));
        }
        for m in self.markdown_previews() {
            m.update(cx, |m, cx| m.set_theme(&theme, cx));
        }
        for a in self.asset_views() {
            a.update(cx, |a, cx| a.set_theme(&theme, cx));
        }
        self.media.update(cx, |m, cx| m.set_theme(&theme, cx));
        // The theme's `semanticHighlighting` flag can turn semantic tokens on/off.
        let semantic = self.theme.semantic_highlighting != theme.semantic_highlighting;
        self.theme = theme;
        self.configure_icons();
        if semantic {
            self.refresh_semantic(cx);
        }
        cx.notify();
    }

    /// File icon theme from `workbench.iconTheme`, the light variant following the color theme.
    fn configure_icons(&self) {
        crate::icons::configure(self.settings.icon_theme.as_deref(), self.theme.is_light());
    }

    /// Reread settings.json if it is in `paths`, then apply it. Settings that fail to read
    /// are reported and the old settings stay in use.
    fn reload_settings_if_changed(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let Some(path) = platform::config_dir().map(|d| d.join("settings.json")) else { return };
        if !paths.contains(&path) {
            return;
        }
        match settings::load::<Settings>(&path) {
            Ok(new) => {
                if let Some(new) = reloaded_settings(&self.settings, new) {
                    self.apply_settings(new, cx);
                }
            }
            Err(e) => self.show_message(format!("{e:#}"), cx),
        }
    }

    /// Install new settings and push their changes to editors, inputs, terminals, and the theme.
    /// Git blame and the Output panel font read `self.settings` on every render, so they follow automatically.
    // ponytail: `lsp.servers`, `debug.adapters`, and `extensions.disabled` are only stored; running
    // servers are not restarted and the extension list is not reloaded. Call
    // `restart_language_servers` / `reload_extensions` here if they need to take effect immediately.
    fn apply_settings(&mut self, new: Settings, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.settings, new);
        if self.settings.reduce_motion != old.reduce_motion {
            self.apply_reduce_motion(cx);
        }
        let media = self.settings.media_enabled;
        let palette = self.settings.media_palette.clone();
        self.media.update(cx, |m, cx| {
            m.set_enabled(media, cx);
            m.set_palette(&palette, cx);
        });
        if self.settings.zoom_level != old.zoom_level {
            platform::zoom::set_level(self.settings.zoom_level);
        }
        if self.settings.other != old.other {
            self.lsp_settings_changed();
        }
        if self.settings.files_associations != old.files_associations {
            syntax::set_associations(&self.settings.files_associations);
        }
        let decorations = |s: &Settings| (s.inlay_hints.clone(), s.occurrences_highlight.clone(), s.semantic_highlighting.clone(), s.code_lens);
        if decorations(&self.settings) != decorations(&old) {
            self.lsp_decoration_settings_changed(cx);
        }
        if (self.settings.files_exclude != old.files_exclude || self.settings.exclude_git_ignore != old.exclude_git_ignore)
            && let Some(project) = &mut self.project
        {
            project.exclude = self.settings.excluded_globs();
            project.exclude_git_ignore = self.settings.exclude_git_ignore;
            let project = project.clone();
            // Already-read folder contents change too, so reread them (not just re-sort).
            self.explorer.refresh(&project);
            self.files_cache = None;
            self.symbol_index = None;
        }
        for view in self.views_and_inputs() {
            view.update(cx, |view, cx| view.set_settings(&self.settings, cx));
        }
        for t in self.panel.terminals().cloned().collect::<Vec<_>>() {
            t.update(cx, |t, cx| t.set_settings(&self.settings, cx));
        }
        for c in self.claude_views() {
            c.update(cx, |c, cx| c.set_settings(&self.settings, cx));
        }
        for d in self.diff_views() {
            d.update(cx, |d, cx| d.set_settings(&self.settings, cx));
        }
        for m in self.markdown_previews() {
            m.update(cx, |m, cx| m.set_settings(&self.settings, cx));
        }
        if self.settings.icon_theme != old.icon_theme {
            self.configure_icons();
        }
        if self.settings.color_theme != old.color_theme {
            let mut problems = Vec::new();
            let theme = self.extensions.color_theme(self.settings.color_theme.as_deref(), &mut problems);
            self.set_theme(theme, cx);
            if !problems.is_empty() {
                self.show_message(problems.join("
"), cx);
            }
        }
        cx.notify();
    }

    /// Zoom In/Out (`delta`) or Reset (`None`): write `window.zoomLevel` to settings.json, then
    /// the reread settings apply it to all windows (`apply_settings`).
    // ponytail: zoom applies to all windows and is persisted, like old VS Code; per-window zoom
    // (`window.zoomPerWindow`) needs a per-window factor in `platform::zoom`.
    fn zoom_by(&mut self, delta: Option<f32>, cx: &mut Context<Self>) {
        let level = delta.map_or(0., |d| (self.settings.zoom_level + d).clamp(-8., 8.));
        let value = if level.fract() == 0. { serde_json::json!(level as i64) } else { serde_json::json!(level) };
        self.update_setting("window.zoomLevel", value, cx);
    }

    /// Save the theme choice as `workbench.colorTheme` in settings.json.
    pub(super) fn save_color_theme(&mut self, name: &str, cx: &mut Context<Self>) {
        self.settings.color_theme = Some(name.to_string());
        self.save_setting("workbench.colorTheme", name, cx);
    }

    /// Write string-valued `key` to settings.json (comments and other contents stay intact). An open,
    /// unmodified settings.json tab is reloaded too.
    pub(super) fn save_setting(&mut self, key: &str, value: &str, cx: &mut Context<Self>) {
        self.edit_settings(key, |text| settings::set_string(text, key, value), cx);
    }

    /// Write `key` = `value` (any JSON kind) to settings.json; used by the Settings UI.
    pub(super) fn update_setting(&mut self, key: &str, value: serde_json::Value, cx: &mut Context<Self>) {
        self.edit_settings(key, |text| settings::set_value(text, key, &value), cx);
    }

    /// Change settings.json contents via `edit` (old text → new text), for `key` (used in the error
    /// message).
    pub(super) fn edit_settings(&mut self, key: &str, edit: impl FnOnce(&str) -> String, cx: &mut Context<Self>) {
        let Some(dir) = platform::config_dir() else {
            return self.show_message(format!("Config folder not found; {key} was not saved"), cx);
        };
        let path = dir.join("settings.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return self.show_message(format!("Failed to read {}: {e}", path.display()), cx),
        };
        let text = edit(&text);
        match std::fs::create_dir_all(&dir).and_then(|_| platform::write_atomic(&path, text.as_bytes())) {
            Ok(()) => self.files_changed(vec![path], &[], cx),
            Err(e) => self.show_message(format!("Failed to save {key} to {}: {e}", path.display()), cx),
        }
    }

    // ---------- render ----------

    fn color(&self, key: &str) -> gpui::Rgba {
        rgba(self.theme.color(key))
    }

    /// Thin lines of cards and separators inside them: the theme's text color, nearly transparent.
    /// Not `panel.border`, because VS Code themes (e.g. Dracula) use that key as a bright accent.
    fn hairline(&self) -> gpui::Rgba {
        gpui::Rgba { a: 0.08, ..self.color("foreground") }
    }

    /// Single-line input box with a softly glowing focus border (plus a thin ring
    /// outside it). Option buttons can be added as further children (to the right of the text).
    fn input_box(&self, view: &Entity<EditorView>, window: &Window, cx: &App) -> impl IntoElement + ParentElement {
        self.input_box_lines(view, 1, window, cx)
    }

    /// `input_box` that is `lines` lines tall (multi-line input).
    fn input_box_lines(&self, view: &Entity<EditorView>, lines: usize, window: &Window, cx: &App) -> impl IntoElement + ParentElement {
        let focused = view.focus_handle(cx).is_focused(window);
        let line_height = (self.settings.font_size * 1.5).round();
        let (idle, accent) = (self.color("input.border"), self.color("focusBorder"));
        let glow: Hsla = accent.into();
        div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .h(px(line_height * lines as f32 + 8.))
            .pl(px(6.))
            .pr(px(3.))
            .rounded_md()
            .border_1()
            .bg(self.color("input.background"))
            .child(div().flex_1().min_w_0().h(px(line_height * lines as f32)).overflow_hidden().child(view.clone()))
            .with_spring(
                ("input-focus", view.entity_id()),
                SpringAnimation::new(anim::SPRING).to(focused),
                move |d, phase| {
                    let t = phase.0.clamp(0., 1.);
                    d.border_color(anim::mix(idle, accent, t)).shadow(vec![BoxShadow {
                        color: glow.opacity(0.25 * t),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(2. * t),
                        inset: false,
                    }])
                },
            )
    }

    /// Small text button (e.g. the `Aa` search option), lit when `active`.
    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let hover = self.color("toolbar.hoverBackground");
        let pressed = self.color("toolbar.activeBackground");
        div()
            .id(id)
            .cursor_pointer()
            .active(move |s| s.bg(pressed))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(20.))
            .min_w(px(22.))
            .px_1()
            .rounded(px(4.))
            .text_size(px(12.))
            .border_1()
            .border_color(gpui::transparent_black())
            .map(|d| match active {
                true => d
                    .bg(self.color("inputOption.activeBackground"))
                    .text_color(self.color("inputOption.activeForeground"))
                    .border_color(self.color("focusBorder")),
                false => d.text_color(self.color("descriptionForeground")).hover(|s| s.bg(hover)),
            })
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.resizing_sidebar || self.resizing_dock || self.split_drag.is_some() || self.panel.resizing {
            self.resizing_sidebar = false;
            self.resizing_dock = false;
            self.split_drag = None;
            self.panel.resizing = false;
            cx.notify();
        }
    }

    /// Drag the gap beside the sidebar, above the panel, or between panes to resize.
    fn drag_resize(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_drag.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                return self.end_tab_drag(window, cx);
            }
            self.tab_drag_move(event.position, cx);
            return;
        }
        if self.activity.pressed() {
            match event.pressed_button {
                Some(MouseButton::Left) => self.drag_activity(event.position, cx),
                _ => _ = self.drop_activity(cx),
            }
            return;
        }
        if !self.resizing_sidebar && !self.resizing_dock && self.split_drag.is_none() && !self.panel.resizing {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            return self.end_drag(cx);
        }
        let gap = chrome::GAP;
        // Side bar width = distance from the mouse to the window edge the side bar is attached to, minus
        // the activity bar (or the edge gap if the activity bar is hidden).
        let (x, width) = (f32::from(event.position.x), f32::from(window.viewport_size().width));
        let edge = if self.settings.activity_bar_location == "hidden" { gap } else { chrome::ACTIVITY_BAR_WIDTH };
        let right = self.settings.sidebar_right();
        if self.resizing_sidebar {
            let w = if right { width - edge - x } else { x - edge };
            self.sidebar_width = (w - gap / 2.).clamp(170., 640.);
        }
        if self.resizing_dock {
            let w = if right { x - gap } else { width - gap - x };
            self.dock_width = (w - gap / 2.).clamp(280., 960.);
        }
        if self.panel.resizing {
            let bottom = f32::from(window.viewport_size().height) - chrome::STATUS_BAR_HEIGHT - gap;
            let max = (bottom - 160.).max(80.);
            self.panel.height = (bottom - f32::from(event.position.y) - gap / 2.).clamp(80., max);
        }
        if let Some(drag) = &self.split_drag
            && let Some(bounds) = self.split_bounds.borrow().get(&drag.path).copied()
            && let Some(Layout::Split(axis, _, sizes)) = self.layout.node_mut(&drag.path)
        {
            let (at, len) = match axis {
                Axis::Horizontal => (event.position.x - bounds.left(), bounds.size.width),
                Axis::Vertical => (event.position.y - bounds.top(), bounds.size.height),
            };
            // The gaps between panes are not divided by weight; the mouse is in the middle of the gap.
            let gaps = gap * (sizes.len() - 1) as f32;
            let at = f32::from(at) - gap * (drag.index as f32 - 0.5);
            resize_pair(sizes, drag.index, at, f32::from(len) - gaps, MIN_PANE_SIZE);
        }
        cx.notify();
    }
}

impl Workspace {
    /// Ask for the next frame of an animation drawn by `Workspace` itself, without marking it `changed`.
    fn animate(&self, window: &Window) {
        anim::next_frame(window, &self.frame);
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        let pane = self.pane(self.active);
        pane.active_item().map_or_else(|| pane.focus.clone(), |v| v.focus_handle(cx))
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fresh = std::mem::take(&mut self.changed);
        // The picker's ember edge moves while it is open.
        match self.picker.is_some() && !cx.reduce_motion() {
            true => self.picker_tick.schedule_to(anim::AMBIENT_FRAME, self.frame.downgrade(), window, cx),
            false => self.picker_tick.stop(),
        }
        match self.sidebar_open > 0. && matches!(self.sidebar_view, SidebarView::Sessions(_)) && !cx.reduce_motion() {
            true => self.shine_tick.schedule_to(anim::shine().1, self.frame.downgrade(), window, cx),
            false => self.shine_tick.stop(),
        }
        // GPUI hides the mouse cursor on every key that types a character, again and again while Space is held to
        // pan an image. Nothing is typed in an asset tab or the explorer tree. (One mode for all windows.)
        if window.is_window_active() {
            let asset = matches!(self.pane(self.active).active_item(), Some(Item::Asset(a)) if a.focus_handle(cx).is_focused(window));
            let keep = asset || self.explorer_focus.is_focused(window);
            cx.set_cursor_hide_mode(if keep { gpui::CursorHideMode::Never } else { gpui::CursorHideMode::default() });
        }
        self.step_folder_drop(window, cx);
        // Refilled by each `card` drawn in this frame.
        self.card_bounds.borrow_mut().clear();
        crate::pets::clear_solids(window);
        // Rendering happens whenever a view changes, so this is where document changes
        // are forwarded to language servers.
        if sync_due(self.fresh, self.synced_at.elapsed()) {
            self.synced_at = Instant::now();
            self.sync_lsp(cx);
            self.sync_lsp_decorations(cx);
            // The peek of an editor that is no longer active (switched tab/pane) is closed.
            if self.peek.as_ref().is_some_and(|p| Some(&p.source) != self.active_view().as_ref()) {
                self.peek = None;
            }
            self.sync_blame(cx);
            self.sync_timeline(cx);
            self.sync_explorer_reveal(cx);
            self.sync_diffs(cx);
            self.unload_hidden_images(cx);
            self.sync_debug_views(cx);
            self.sync_claude_context(cx);
            self.autosave_on_focus_change(cx);
        }
        self.step_explorer(window, cx);
        self.step_tab_animation(window);
        self.step_activity_bar(window, cx);
        let reduce = cx.reduce_motion();
        self.sidebar_open = self.sidebar_anim.drive(if self.sidebar_visible { 1. } else { 0. }, reduce, window, &self.frame);
        self.panel_open = self.panel_anim.drive(if self.panel.visible { 1. } else { 0. }, reduce, window, &self.frame);
        self.dock_open = self.dock_anim.drive(if self.dock_visible { 1. } else { 0. }, reduce, window, &self.frame);
        // While dragging, the cursor stays the same even if the mouse leaves its handle.
        let drag_cursor = if self.tab_drag.as_ref().is_some_and(|d| d.moved) || self.activity.dragging() {
            Some(CursorStyle::ClosedHand)
        } else if self.resizing_sidebar || self.resizing_dock {
            Some(CursorStyle::ResizeLeftRight)
        } else if self.panel.resizing {
            Some(CursorStyle::ResizeUpDown)
        } else if let Some(drag) = &self.split_drag {
            let path = drag.path.clone();
            match self.layout.node_mut(&path) {
                Some(Layout::Split(Axis::Vertical, ..)) => Some(CursorStyle::ResizeUpDown),
                _ => Some(CursorStyle::ResizeLeftRight),
            }
        } else {
            None
        };
        // Menus are closed from many places; the just-closed one is drawn briefly while leaving.
        self.menu_fade.observe(self.menu.as_ref());
        self.context_menu_fade.observe(self.context_menu.as_ref());
        self.menu_open.set(self.context_menu.is_some());
        self.panel_menu_fade.observe(self.panel.menu.as_ref());
        self.lsp.progress_fade.observe(self.lsp.progress.as_ref().filter(|_| !self.lsp.progress_minimized));
        // Copies of overlays that finished fading out are dropped.
        self.toast_heights.borrow_mut().retain(|id, _| self.toasts.iter().any(|t| t.id == *id));
        self.toasts.retain(|t| t.closing.as_ref().is_none_or(|c| c.progress(reduce, window).is_some()));
        if self.closing_picker.as_ref().is_some_and(|c| c.progress(reduce, window).is_none()) {
            self.closing_picker = None;
        }
        if self.closing_settings_ui.as_ref().is_some_and(|c| c.progress(reduce, window).is_none()) {
            self.closing_settings_ui = None;
        }
        let active = self.active_view();
        let view = active.as_ref().map(|v| v.read(cx));
        let file = view.map(|v| format!("{}{}", v.title(), if v.editor.is_dirty() { " ●" } else { "" }));
        let title = window_title(file, self.project.as_ref().map(|p| p.name()));
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        if platform::MACOS {
            let document = (!self.dirty_documents(cx).is_empty(), view.and_then(|v| v.editor.path()));
            if document != self.os_document {
                window.set_window_edited(document.0);
                window.set_document_path(document.1.as_deref());
                self.os_document = document;
            }
        }
        let status_bar = self.render_status_bar(view, window, cx);
        // Open overlays (`None`), or just-closed ones with their exit progress.
        let picker = match (&self.picker, &self.closing_picker) {
            (Some(p), _) => Some((p, None)),
            (None, Some(c)) => c.progress(reduce, window).map(|t| (&c.value, Some(t))),
            (None, None) => None,
        };
        let settings_ui_exit = match (&self.settings_ui, &self.closing_settings_ui) {
            (Some(_), _) => Some(None),
            (None, Some(c)) => c.progress(reduce, window).map(Some),
            (None, None) => None,
        };

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font_family(self.ui_font.clone())
            .text_color(self.color("foreground"))
            .bg(self.color("titleBar.activeBackground"))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| this.drag_resize(event, window, cx)))
            // Esc closes the context menu before reaching the focused element: via its action
            // (`removeSecondaryCursors`, which also closes the picker and the Settings dialog) if Esc
            // is bound there, via its key if not.
            .capture_action(cx.listener(|this, _: &crate::editor_view::CollapseCursors, _, cx| {
                if this.context_menu.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.context_menu.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.end_drag(cx);
                    this.end_tab_drag(window, cx);
                    this.drop_activity(cx);
                }),
            )
            // Composers, panes and the explorer catch their drops first, the rest comes here.
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.drop_paths(paths.paths(), window, cx)))
            // Explorer rows would keep their pointing hand while carried around.
            .on_drag_move(|_: &gpui::DragMoveEvent<ExplorerDrag>, window, cx| {
                if cx.active_drag_cursor_style() != Some(CursorStyle::ClosedHand) {
                    cx.set_active_drag_cursor_style(CursorStyle::ClosedHand, window);
                }
            })
            // GPUI hovers nothing while the last input was a key, and a drag from outside doesn't count as mouse
            // input: after typing, the drop would be ignored everywhere. A real mouse move ends that.
            .on_drag_move(|e: &gpui::DragMoveEvent<ExternalPaths>, window, cx| {
                if window.last_input_was_keyboard() {
                    let event = e.event.clone();
                    window.defer(cx, move |window, cx| _ = window.dispatch_event(gpui::PlatformInput::MouseMove(event), cx));
                }
            })
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::close_active_editor))
            .on_action(cx.listener(Self::toggle_active_tab_lock))
            .on_action(cx.listener(|this, _: &NextEditor, window, cx| this.cycle_editor(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousEditor, window, cx| this.cycle_editor(-1, window, cx)))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| this.split(Axis::Horizontal, window, cx)))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| this.split(Axis::Vertical, window, cx)))
            .on_action(cx.listener(|this, _: &FocusNextGroup, window, cx| this.cycle_group(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusPreviousGroup, window, cx| this.cycle_group(-1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusGroup1, window, cx| this.focus_group(0, window, cx)))
            .on_action(cx.listener(|this, _: &FocusGroup2, window, cx| this.focus_group(1, window, cx)))
            .on_action(cx.listener(|this, _: &FocusGroup3, window, cx| this.focus_group(2, window, cx)))
            .on_action(cx.listener(Self::open_folder_action))
            .on_action(cx.listener(Self::close_folder))
            .on_action(cx.listener(Self::manage_trust))
            .on_action(cx.listener(Self::open_recent))
            .on_action(cx.listener(|this, _: &NewWindow, window, cx| {
                if let Err(e) = open_window_like(Vec::new(), window, cx) {
                    this.show_message(format!("Failed to open window: {e:#}"), cx);
                }
            }))
            .on_action(cx.listener(Self::quick_open))
            .on_action(cx.listener(Self::command_palette))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_by(Some(1.), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_by(Some(-1.), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom_by(None, cx)))
            .on_action(cx.listener(Self::select_theme))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_config_file("settings.json", window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettingsUi, window, cx| this.open_settings_ui(window, cx)))
            .on_action(cx.listener(|this, _: &ManagePets, window, cx| this.open_settings_search("@id:tubruk.pets.enabled,tubruk.pets.list", window, cx)))
            .on_action(cx.listener(|this, _: &MediaPlayPause, _, cx| this.media.update(cx, |m, cx| m.send(platform::media::Command::PlayPause, cx))))
            .on_action(cx.listener(|this, _: &MediaNext, _, cx| this.media.update(cx, |m, cx| m.send(platform::media::Command::Next, cx))))
            .on_action(cx.listener(|this, _: &MediaPrevious, _, cx| this.media.update(cx, |m, cx| m.send(platform::media::Command::Previous, cx))))
            .on_action(cx.listener(|this, _: &OpenKeybindings, window, cx| {
                this.open_config_file("keybindings.json", window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowExplorer, _, cx| this.show_sidebar(SidebarView::Explorer, cx)))
            .on_action(cx.listener(|this, _: &TogglePanel, window, cx| this.toggle_panel(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| this.toggle_terminal(window, cx)))
            .on_action(cx.listener(|this, _: &NewTerminal, window, cx| this.new_terminal(window, cx)))
            .on_action(cx.listener(|this, _: &KillTerminal, window, cx| this.kill_terminal(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleMaximizedPanel, window, cx| this.toggle_maximized_panel(window, cx)))
            .on_action(cx.listener(|this, _: &SplitTerminal, window, cx| this.split_terminal(None, window, cx)))
            .on_action(cx.listener(|this, _: &NewTerminalWithProfile, window, cx| {
                this.pick_profile(ProfileAction::New, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectDefaultProfile, window, cx| {
                this.pick_profile(ProfileAction::SetDefault, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowOutput, window, cx| {
                if this.panel.visible && this.panel.tab == PanelTab::Output {
                    this.toggle_panel(window, cx)
                } else {
                    this.show_panel(PanelTab::Output, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ShowProblems, window, cx| this.toggle_problems(window, cx)))
            .on_action(cx.listener(|this, _: &ShowLocalHistory, window, cx| this.show_local_history(window, cx)))
            .on_action(cx.listener(|this, _: &ShowMarkdownPreview, window, cx| this.open_markdown_preview(false, window, cx)))
            .on_action(cx.listener(|this, _: &ShowMarkdownPreviewToSide, window, cx| this.open_markdown_preview(true, window, cx)))
            .on_action(cx.listener(|this, _: &ShowMarkdownSource, window, cx| this.show_markdown_source(window, cx)))
            .on_action(cx.listener(|this, _: &CheckForUpdates, _, cx| this.check_for_updates(true, cx)))
            .on_action(cx.listener(|this, _: &ShowAbout, window, cx| this.show_about(window, cx)))
            .on_action(cx.listener(|this, _: &RestartToUpdate, window, cx| this.restart_to_update(window, cx)))
            .on_action(cx.listener(|this, _: &ConfigureSnippets, window, cx| {
                // Snippets of the active file's language; without an active file, snippets of all languages.
                let lang = this.active_view().and_then(|v| v.read(cx).editor.path()).map(|p| lsp::language_id(&p));
                let name = match lang {
                    Some(lang) => format!("snippets/{lang}.json"),
                    None => "snippets/global.code-snippets".into(),
                };
                this.open_config_file(&name, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowCallHierarchy, window, cx| this.show_hierarchy(hierarchy::HierarchyKind::Call, window, cx)))
            .on_action(cx.listener(|this, _: &ShowTypeHierarchy, window, cx| this.show_hierarchy(hierarchy::HierarchyKind::Type, window, cx)))
            .on_action(cx.listener(|this, _: &NextProblem, window, cx| this.go_to_problem(true, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousProblem, window, cx| this.go_to_problem(false, window, cx)))
            .on_action(cx.listener(|this, _: &FindInFiles, window, cx| this.find_in_files(false, window, cx)))
            .on_action(cx.listener(|this, _: &ReplaceInFiles, window, cx| this.find_in_files(true, window, cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(false, window, cx)))
            .on_action(cx.listener(|this, _: &FindReplace, window, cx| this.open_find(true, window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, window, cx| this.find_step(true, window, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, window, cx| this.find_step(false, window, cx)))
            .on_action(cx.listener(|this, _: &ToggleCaseSensitive, window, cx| {
                this.toggle_option_action(SearchOption::Case, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleWholeWord, window, cx| {
                this.toggle_option_action(SearchOption::Word, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleRegex, window, cx| {
                this.toggle_option_action(SearchOption::Regex, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReplaceOne, _, cx| this.replace_one(cx)))
            .on_action(cx.listener(|this, _: &ReplaceAll, _, cx| this.replace_all(cx)))
            .on_action(cx.listener(|this, _: &GoToDefinition, window, cx| this.go_to(GoTo::Definition, window, cx)))
            .on_action(cx.listener(|this, _: &StartLinkedEditing, _, cx| this.start_linked_editing(cx)))
            .on_action(cx.listener(|this, _: &GoToDeclaration, window, cx| this.go_to(GoTo::Declaration, window, cx)))
            .on_action(cx.listener(|this, _: &GoToTypeDefinition, window, cx| this.go_to(GoTo::TypeDefinition, window, cx)))
            .on_action(cx.listener(|this, _: &GoToImplementation, window, cx| this.go_to(GoTo::Implementation, window, cx)))
            .on_action(cx.listener(Self::go_to_symbol))
            .on_action(cx.listener(Self::show_all_symbols))
            .on_action(cx.listener(Self::go_to_line))
            .on_action(cx.listener(|this, _: &ShowHover, _, cx| this.show_hover_action(cx)))
            .on_action(cx.listener(|this, _: &TriggerSuggest, _, cx| {
                if let Some(view) = this.active_view() {
                    this.request_completion(&view, None, cx);
                }
            }))
            .on_action(cx.listener(Self::rename_prompt))
            .on_action(cx.listener(|this, _: &FormatDocument, _, cx| this.format_document(cx)))
            .on_action(cx.listener(|this, _: &FormatSelection, _, cx| this.format_selection(cx)))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| this.find_references(window, cx)))
            .on_action(cx.listener(|this, _: &TriggerParameterHints, _, cx| this.trigger_parameter_hints(cx)))
            .on_action(cx.listener(|this, _: &QuickFix, window, cx| this.quick_fix(window, cx)))
            .on_action(cx.listener(|this, _: &RunCodeLens, window, cx| this.run_code_lens(window, cx)))
            .on_action(cx.listener(|this, _: &RestartLanguageServers, _, cx| this.restart_language_servers(cx)))
            .on_action(cx.listener(|this, _: &ShowScm, window, cx| this.show_scm(window, cx)))
            .on_action(cx.listener(|this, _: &GitCommit, window, cx| this.git_commit(window, cx)))
            .on_action(cx.listener(|this, _: &GitRefresh, _, cx| this.force_refresh_git(cx)))
            .on_action(cx.listener(|this, _: &GitStageAll, _, cx| this.stage_paths(vec![".".into()], true, cx)))
            .on_action(cx.listener(|this, _: &GitUnstageAll, _, cx| this.stage_paths(vec![".".into()], false, cx)))
            .on_action(cx.listener(|this, _: &GitStage, _, cx| this.stage_active(true, cx)))
            .on_action(cx.listener(|this, _: &GitUnstage, _, cx| this.stage_active(false, cx)))
            .on_action(cx.listener(|this, _: &GitFetch, window, cx| this.git_remote(scm::Remote::Fetch, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitPull, window, cx| this.git_remote(scm::Remote::Pull, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitPush, window, cx| this.git_remote(scm::Remote::Push, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitSync, window, cx| this.git_remote(scm::Remote::Sync, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitPublish, window, cx| this.git_remote(scm::Remote::Publish, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitCheckout, window, cx| this.pick_branch(scm::BranchPick::Checkout, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitBranch, window, cx| this.new_branch(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitDeleteBranch, window, cx| this.pick_branch(scm::BranchPick::Delete, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitRenameBranch, window, cx| this.rename_branch(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStageSelectedRanges, _, cx| this.stage_selected_ranges(cx)))
            .on_action(cx.listener(|this, _: &GitRevertSelectedRanges, _, cx| this.revert_selected_ranges(cx)))
            .on_action(cx.listener(|this, _: &GitMergeAbort, window, cx| this.abort_operation(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStageAllMerge, window, cx| this.stage_all_merge(window, cx)))
            .on_action(cx.listener(|this, _: &GitStash, window, cx| this.stash_save(false, false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashIncludeUntracked, window, cx| this.stash_save(true, false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashStaged, window, cx| this.stash_save(false, true, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashApply, window, cx| this.pick_stash(scm::StashAction::Apply, false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashApplyLatest, window, cx| this.pick_stash(scm::StashAction::Apply, true, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashPop, window, cx| this.pick_stash(scm::StashAction::Pop, false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashPopLatest, window, cx| this.pick_stash(scm::StashAction::Pop, true, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashDrop, window, cx| this.pick_stash(scm::StashAction::Drop, false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitStashView, window, cx| this.pick_stash(scm::StashAction::View, false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitUndoCommit, _, cx| this.undo_last_commit(None, cx)))
            .on_action(cx.listener(|this, _: &GitShowOutput, window, cx| this.show_git_output(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleDiffInline, _, cx| {
                if let Some(Item::Diff(diff)) = this.pane(this.active).active_item().cloned() {
                    diff.update(cx, |d, cx| d.toggle_inline(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &GitViewFileHistory, window, cx| this.file_history(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitInit, _, cx| this.git_init(cx)))
            .on_action(cx.listener(|this, _: &GitClone, window, cx| this.git_clone(window, cx)))
            .on_action(cx.listener(|this, _: &GitHubSignIn, window, cx| this.host_sign_in(git::hosting::Provider::GitHub, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitLabSignIn, window, cx| this.host_sign_in(git::hosting::Provider::GitLab, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitHubSignOut, _, cx| this.host_sign_out(git::hosting::Provider::GitHub, cx)))
            .on_action(cx.listener(|this, _: &GitLabSignOut, _, cx| this.host_sign_out(git::hosting::Provider::GitLab, cx)))
            .on_action(cx.listener(|this, _: &PublishToGitHub, window, cx| this.publish_to_host(git::hosting::Provider::GitHub, window, cx)))
            .on_action(cx.listener(|this, _: &PublishToGitLab, window, cx| this.publish_to_host(git::hosting::Provider::GitLab, window, cx)))
            .on_action(cx.listener(|this, _: &GitOpenRepository, window, cx| this.git_open_repository(window, cx)))
            .on_action(cx.listener(|this, _: &GitCloseRepository, _, cx| this.git_close_repository(None, cx)))
            .on_action(cx.listener(|this, _: &GitCreateTag, window, cx| this.create_tag(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitDeleteTag, window, cx| this.delete_tag(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitPushTags, _, cx| this.push_tags(None, cx)))
            .on_action(cx.listener(|this, _: &GitAddRemote, window, cx| this.add_remote(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitRemoveRemote, window, cx| this.remove_remote(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitCreateWorktree, window, cx| this.create_worktree(None, window, cx)))
            .on_action(cx.listener(|this, _: &GitOpenWorktree, window, cx| this.pick_worktree(false, None, window, cx)))
            .on_action(cx.listener(|this, _: &GitDeleteWorktree, window, cx| this.pick_worktree(true, None, window, cx)))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| this.go_to_change(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| this.go_to_change(false, cx)))
            .on_action(cx.listener(|this, _: &ShowDebug, _, cx| this.show_debug(cx)))
            .on_action(cx.listener(|this, _: &DebugStart, window, cx| this.debug_start(window, cx)))
            .on_action(cx.listener(|this, _: &DebugContinue, _, cx| this.debug_step(debug::Step::Continue, cx)))
            .on_action(cx.listener(|this, _: &DebugStepOver, _, cx| this.debug_step(debug::Step::Over, cx)))
            .on_action(cx.listener(|this, _: &DebugStepInto, _, cx| this.debug_step(debug::Step::Into, cx)))
            .on_action(cx.listener(|this, _: &DebugStepOut, _, cx| this.debug_step(debug::Step::Out, cx)))
            .on_action(cx.listener(|this, _: &DebugPause, _, cx| this.debug_step(debug::Step::Pause, cx)))
            .on_action(cx.listener(|this, _: &DebugStop, _, cx| this.debug_stop(cx)))
            .on_action(cx.listener(|this, _: &DebugRestart, window, cx| this.debug_restart(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleBreakpoint, _, cx| this.toggle_breakpoint_action(cx)))
            .on_action(cx.listener(|this, _: &OpenLaunchJson, window, cx| this.open_launch_json(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleDebugConsole, window, cx| this.show_debug_console(window, cx)))
            .on_action(cx.listener(|this, _: &ShowExtensions, _, cx| this.show_extensions(cx)))
            .on_action(cx.listener(|this, _: &InstallExtensionFromFolder, window, cx| {
                this.install_extension_from_folder(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReloadExtensions, _, cx| this.reload_extensions(cx)))
            .on_action(cx.listener(|this, _: &OpenClaude, window, cx| {
                this.open_claude(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCodex, window, cx| {
                this.open_agent(Agent::Codex, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenGemini, window, cx| {
                this.open_agent(Agent::Gemini, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenGeminiSidebar, window, cx| {
                this.open_agent_sidebar(Agent::Gemini, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowGeminiSessions, _, cx| this.show_sessions(Agent::Gemini, cx)))
            .on_action(cx.listener(|this, _: &OpenClaudeSidebar, window, cx| {
                this.open_claude_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCodexSidebar, window, cx| {
                this.open_agent_sidebar(Agent::Codex, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowClaudeSessions, _, cx| this.show_sessions(Agent::Claude, cx)))
            .on_action(cx.listener(|this, _: &ShowCodexSessions, _, cx| this.show_sessions(Agent::Codex, cx)))
            .on_action(cx.listener(|this, _: &FocusClaude, window, cx| this.focus_claude(window, cx)))
            .on_action(cx.listener(|this, _: &InsertAtMention, window, cx| this.insert_at_mention(window, cx)))
            .on_action(cx.listener(|this, _: &SendTerminalOutput, window, cx| this.send_terminal_output(window, cx)))
            .on_action(cx.listener(|this, _: &crate::editor_view::InputContextMenu, window, cx| {
                this.open_context_menu(context_menu::Target::Input, window.mouse_position(), cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleAuxiliaryBar, window, cx| this.toggle_claude_sidebar(window, cx)))
            .when(self.title_bar.custom, |d| d.child(self.render_title_bar(window, cx)))
            // Animation tick target (`frame`); takes no space.
            .child(div().absolute().child(self.frame.clone()))
            .child(self.render_body(window, cx))
            .when(self.settings.status_bar_visible, |d| d.child(status_bar))
            .when_some(settings_ui_exit, |d, exit| d.child(gpui::deferred(self.render_settings_ui(exit, window, cx)).with_priority(1)))
            .when_some(picker, |d, (p, exit)| d.child(gpui::deferred(self.render_picker(p, exit, cx)).with_priority(1)))
            .children(self.render_peek(cx))
            // Always drawn (an empty container doesn't capture the mouse): exiting toasts still need room.
            .child(gpui::deferred(self.render_toasts(window, cx)).with_priority(2))
            .when_some(self.render_tab_ghost(cx), |d, ghost| d.child(gpui::deferred(ghost).with_priority(3)))
            .children(self.render_context_menu(window, cx))
            .when_some(drag_cursor, |d, style| d.child(crate::hold_cursor(style)))
    }
}

/// Settings from rereading settings.json, with fields not coming from the file (servers
/// contributed by extensions) carried over from `old`. `None` if nothing changed.
fn reloaded_settings(old: &Settings, mut new: Settings) -> Option<Settings> {
    new.extension_lsp_servers = old.extension_lsp_servers.clone();
    (new != *old).then_some(new)
}

/// The tabs to close once the locked-tabs prompt is answered with button `answer`: the first button closes
/// everything, "Keep Locked Tabs" (only offered when some tabs aren't locked) the rest, `None` = cancelled.
fn closing_after_prompt<T>(items: Vec<T>, locked: impl Fn(&T) -> bool, answer: usize) -> Option<Vec<T>> {
    let mixed = items.iter().any(|i| !locked(i));
    match answer {
        0 => Some(items),
        1 if mixed => Some(items.into_iter().filter(|i| !locked(i)).collect()),
        _ => None,
    }
}

/// Indices of editors in `closing` that must be asked about before all are closed: their document changed
/// and is no longer shown in another tab afterwards. One index per document.
fn unsaved_after_close(closing: &[&Editor]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for (i, e) in closing.iter().enumerate() {
        if !e.is_dirty() || out.iter().any(|&j| closing[j].same_document(e)) {
            continue;
        }
        if e.view_count() <= closing.iter().filter(|c| c.same_document(e)).count() {
            out.push(i);
        }
    }
    out
}

/// Window title "file ● — project — Tubruk"; missing parts are skipped.
fn window_title(file: Option<String>, project: Option<String>) -> String {
    [file, project, Some(crate::APP_NAME.to_string())].into_iter().flatten().collect::<Vec<_>>().join(" — ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_tabs_close_only_when_confirmed() {
        let locked = |i: &i32| *i < 0;
        assert_eq!(closing_after_prompt(vec![1, -2, 3], locked, 0), Some(vec![1, -2, 3]), "Close All");
        assert_eq!(closing_after_prompt(vec![1, -2, 3], locked, 1), Some(vec![1, 3]), "Keep Locked Tabs");
        assert_eq!(closing_after_prompt(vec![1, -2, 3], locked, 2), None, "Cancel");
        assert_eq!(closing_after_prompt(vec![-2], locked, 0), Some(vec![-2]), "Close");
        assert_eq!(closing_after_prompt(vec![-2], locked, 1), None, "only locked tabs: the second button is Cancel");
    }

    #[test]
    fn animation_frames_skip_syncing_but_not_for_long() {
        assert!(sync_due(true, Duration::ZERO));
        assert!(!sync_due(false, Duration::from_millis(16)));
        assert!(sync_due(false, SYNC_GAP + Duration::from_millis(1)));
    }

    #[test]
    fn toasts_dedupe_and_cap() {
        let (mut toasts, mut next) = (Vec::new(), 0);
        let texts = |t: &[Toast]| t.iter().map(|t| t.text.to_string()).collect::<Vec<_>>();
        for text in ["a", "b", "a"] {
            push_toast(&mut toasts, &mut next, text.into());
        }
        assert_eq!(texts(&toasts), ["b", "a"], "same text doesn't stack, moves to the bottom");
        assert_eq!(toasts[1].id, 2, "new id so the old timer doesn't close it");
        for text in ["c", "d"] {
            push_toast(&mut toasts, &mut next, text.into());
        }
        assert_eq!(texts(&toasts), ["a", "c", "d"], "at most MAX_TOASTS, the oldest dropped");
    }

    #[test]
    fn closing_asks_only_for_documents_that_disappear() {
        let mut dirty = Editor::new(Buffer::from_text("a"), None);
        dirty.insert("x");
        let split = dirty.new_view();
        let clean = Editor::new(Buffer::from_text("b"), None);
        assert_eq!(unsaved_after_close(&[&dirty, &clean]), Vec::<usize>::new(), "still shown in another tab");
        assert_eq!(unsaved_after_close(&[&clean, &dirty, &split]), [1], "two tabs of the same document: asked once");
    }

    #[test]
    fn window_title_skips_missing_parts() {
        assert_eq!(window_title(None, None), "Tubruk");
        assert_eq!(window_title(None, Some("app".into())), "app — Tubruk");
        assert_eq!(window_title(Some("main.rs ●".into()), None), "main.rs ● — Tubruk");
        assert_eq!(window_title(Some("Tubruk.md".into()), Some("app".into())), "Tubruk.md — app — Tubruk", "the file name isn't replaced");
    }

    #[test]
    fn reloaded_settings_keep_extension_servers() {
        let mut old = Settings::default();
        old.extension_lsp_servers.insert("x".into(), Default::default());
        assert_eq!(reloaded_settings(&old, Settings::default()), None, "same file: nothing applied");
        let new = Settings { font_size: 18., ..Settings::default() };
        let applied = reloaded_settings(&old, new).unwrap();
        assert_eq!(applied.font_size, 18.);
        assert!(applied.extension_lsp_servers.contains_key("x"));
    }

    #[test]
    fn split_nests_and_remove_collapses() {
        use Layout::{Pane, Split};
        let h = Axis::Horizontal;
        let mut l = Pane(0);
        assert!(l.split(0, 1, h));
        assert!(l.split(1, 2, h));
        assert_eq!(l, Split(h, vec![Pane(0), Pane(1), Pane(2)], vec![1., 0.5, 0.5]), "the new pane shares the size");

        // Splitting in another direction creates a new branch in that pane's place.
        assert!(l.split(1, 3, Axis::Vertical));
        assert_eq!(l.panes(), vec![0, 1, 3, 2]);

        assert!(l.remove(3));
        assert_eq!(l, Split(h, vec![Pane(0), Pane(1), Pane(2)], vec![1., 0.5, 0.5]));
        assert!(l.remove(0));
        assert_eq!(l, Split(h, vec![Pane(1), Pane(2)], vec![1.5, 0.5]), "size moves to the neighbor");
        assert!(l.remove(1));
        assert_eq!(l, Pane(2));
        assert!(!l.remove(2), "the last pane can't be removed");
        assert!(!l.split(9, 10, Axis::Vertical), "a pane that doesn't exist");
    }

    #[test]
    fn node_mut_follows_path() {
        let mut l = Layout::Pane(0);
        l.split(0, 1, Axis::Horizontal);
        l.split(1, 2, Axis::Vertical);
        assert!(matches!(l.node_mut(&[1]), Some(Layout::Split(Axis::Vertical, ..))));
        assert_eq!(l.node_mut(&[1, 1]), Some(&mut Layout::Pane(2)));
        assert_eq!(l.node_mut(&[5]), None);
    }

    #[test]
    fn resize_pair_moves_only_the_dragged_border() {
        // Three equal children in a 300 px container; drag the first border to 150 px.
        let mut sizes = vec![1., 1., 1.];
        resize_pair(&mut sizes, 1, 150., 300., 20.);
        assert_eq!(sizes, vec![1.5, 0.5, 1.]);
        // Clamped so the right child stays at least 20 px.
        resize_pair(&mut sizes, 1, 290., 300., 20.);
        assert!((sizes[1] * 100. - 20.).abs() < 1e-3 && sizes[2] == 1.);
        resize_pair(&mut sizes, 0, 10., 300., 20.);
        assert!((sizes.iter().sum::<f32>() - 3.).abs() < 1e-3, "index 0 ignored");
    }
}
