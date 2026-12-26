//! Settings and keybindings in VS Code-style JSON format (`settings.json`,
//! `keybindings.json`, may contain comments and trailing commas).

mod editorconfig;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;

pub use editorconfig::{EditorConfig, editorconfig};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    // ---- Text Editor ----
    #[serde(rename = "editor.fontFamily")]
    pub font_family: String,
    #[serde(rename = "editor.fontSize")]
    pub font_size: f32,
    /// `"normal"`, `"bold"`, or a number 1..1000 as a string.
    #[serde(rename = "editor.fontWeight")]
    pub font_weight: String,
    /// `true`/`false`, or a list of features like CSS `font-feature-settings` (`"'ss01', 'calt' off"`).
    #[serde(rename = "editor.fontLigatures")]
    pub font_ligatures: serde_json::Value,
    /// 0 = automatic from the font size, < 8 = font size multiplier, otherwise pixels.
    #[serde(rename = "editor.lineHeight")]
    pub line_height: f32,
    /// Empty = follows `editor.fontFamily`.
    #[serde(rename = "editor.codeLensFontFamily")]
    pub code_lens_font_family: String,
    /// 0 = 90% of `editor.fontSize`.
    #[serde(rename = "editor.codeLensFontSize")]
    pub code_lens_font_size: f32,
    /// Empty = follows `editor.fontFamily`.
    #[serde(rename = "editor.inlayHints.fontFamily")]
    pub inlay_hints_font_family: String,
    /// < 5 or > `editor.fontSize` = the editor font size.
    #[serde(rename = "editor.inlayHints.fontSize")]
    pub inlay_hints_font_size: f32,
    #[serde(rename = "editor.tabSize")]
    pub tab_size: usize,
    #[serde(rename = "editor.insertSpaces")]
    pub insert_spaces: bool,
    #[serde(rename = "editor.detectIndentation")]
    pub detect_indentation: bool,
    #[serde(rename = "editor.lineNumbers")]
    pub line_numbers: String,
    #[serde(rename = "editor.renderLineHighlight")]
    pub render_line_highlight: String,
    #[serde(rename = "editor.renderWhitespace")]
    pub render_whitespace: String,
    /// `"off"`, `"on"` (viewport width), `"wordWrapColumn"`, or `"bounded"` (the smaller of
    /// the viewport and `editor.wordWrapColumn`). Alt+Z overrides it per document.
    #[serde(rename = "editor.wordWrap")]
    pub word_wrap: String,
    #[serde(rename = "editor.wordWrapColumn")]
    pub word_wrap_column: usize,
    /// Indentation of continuation rows: `"none"`, `"same"`, `"indent"` (+1 level), `"deepIndent"` (+2).
    #[serde(rename = "editor.wrappingIndent")]
    pub wrapping_indent: String,
    /// Highlight usages of the symbol under the cursor (language server): `"off"` turns it off.
    #[serde(rename = "editor.occurrencesHighlight")]
    pub occurrences_highlight: String,
    /// Inlay hints from the language server: `"on"`/`"off"`; VS Code's `...UnlessPressed` variants
    /// are treated as their base value.
    #[serde(rename = "editor.inlayHints.enabled")]
    pub inlay_hints: String,
    /// Semantic coloring from the language server: `false` turns it off; `true` and VS Code's
    /// `"configuredByTheme"` both turn it on.
    #[serde(rename = "editor.semanticHighlighting.enabled")]
    pub semantic_highlighting: serde_json::Value,
    /// Code lens from the language server (`▶ Run | Debug`, `N references`) above definitions.
    #[serde(rename = "editor.codeLens")]
    pub code_lens: bool,
    /// A column number or `{ "column": n, "color": "#rrggbb" }` like VS Code.
    #[serde(rename = "editor.rulers")]
    pub rulers: Vec<serde_json::Value>,
    #[serde(rename = "editor.cursorStyle")]
    pub cursor_style: String,
    #[serde(rename = "editor.cursorWidth")]
    pub cursor_width: f32,
    #[serde(rename = "editor.cursorBlinking")]
    pub cursor_blinking: String,
    /// The VS Code default is `"off"`; here `"explicit"` (the cursor glides when moved by keyboard).
    #[serde(rename = "editor.cursorSmoothCaretAnimation")]
    pub cursor_smooth_caret: String,
    #[serde(rename = "editor.cursorSurroundingLines")]
    pub cursor_surrounding_lines: usize,
    #[serde(rename = "editor.scrollBeyondLastLine")]
    pub scroll_beyond_last_line: bool,
    /// Off by default in VS Code; on here (the mouse wheel scrolls smoothly).
    #[serde(rename = "editor.smoothScrolling")]
    pub smooth_scrolling: bool,
    #[serde(rename = "editor.mouseWheelScrollSensitivity")]
    pub mouse_wheel_scroll_sensitivity: f32,
    #[serde(rename = "editor.fastScrollSensitivity")]
    pub fast_scroll_sensitivity: f32,
    #[serde(rename = "editor.minimap.enabled")]
    pub minimap: bool,
    #[serde(rename = "editor.minimap.maxColumn")]
    pub minimap_max_column: usize,
    #[serde(rename = "editor.minimap.showSlider")]
    pub minimap_show_slider: String,
    #[serde(rename = "editor.guides.indentation")]
    pub indent_guides: bool,
    #[serde(rename = "editor.matchBrackets")]
    pub match_brackets: String,
    #[serde(rename = "editor.bracketPairColorization.enabled")]
    pub bracket_pair_colorization: bool,
    #[serde(rename = "editor.folding")]
    pub folding: bool,
    /// `auto`: folding ranges from the language server if available, otherwise indentation.
    #[serde(rename = "editor.foldingStrategy")]
    pub folding_strategy: String,
    /// Editing an opening tag name also changes the closing tag (`textDocument/linkedEditingRange`).
    #[serde(rename = "editor.linkedEditing")]
    pub linked_editing: bool,
    /// The header of the region (function, class, block) being read sticks to the top of the editor.
    #[serde(rename = "editor.stickyScroll.enabled")]
    pub sticky_scroll: bool,
    #[serde(rename = "editor.stickyScroll.maxLineCount")]
    pub sticky_scroll_max: usize,
    /// Emmet suggestions in the completion list: `always`, `inMarkupAndStylesheetFilesOnly`, `never`.
    #[serde(rename = "emmet.showExpandedAbbreviation")]
    pub emmet_show: String,
    /// Tab expands the Emmet abbreviation at the cursor.
    #[serde(rename = "emmet.triggerExpansionOnTab")]
    pub emmet_tab: bool,
    #[serde(rename = "editor.glyphMargin")]
    pub glyph_margin: bool,
    #[serde(rename = "editor.hover.enabled")]
    pub hover_enabled: bool,
    #[serde(rename = "editor.hover.delay")]
    pub hover_delay: u64,
    #[serde(rename = "editor.parameterHints.enabled")]
    pub parameter_hints: bool,
    #[serde(rename = "editor.suggestOnTriggerCharacters")]
    pub suggest_on_trigger_characters: bool,
    /// `true`/`false`, or an object `{ "other": "on", "comments": "off", "strings": "off" }`.
    #[serde(rename = "editor.quickSuggestions")]
    pub quick_suggestions: serde_json::Value,
    #[serde(rename = "editor.acceptSuggestionOnEnter")]
    pub accept_suggestion_on_enter: String,
    /// `insert` or `replace` (text after the cursor is overwritten too).
    #[serde(rename = "editor.suggest.insertMode")]
    pub suggest_insert_mode: String,
    /// `first`, `recentlyUsed`, or `recentlyUsedByPrefix`.
    #[serde(rename = "editor.suggestSelection")]
    pub suggest_selection: String,
    #[serde(rename = "editor.acceptSuggestionOnCommitCharacter")]
    pub accept_suggestion_on_commit_character: bool,
    /// `off`, `currentDocument`, `matchingDocuments`, or `allDocuments`.
    #[serde(rename = "editor.wordBasedSuggestions")]
    pub word_based_suggestions: String,
    #[serde(rename = "editor.formatOnSave")]
    pub format_on_save: bool,
    #[serde(rename = "editor.formatOnType")]
    pub format_on_type: bool,
    #[serde(rename = "editor.autoClosingBrackets")]
    pub auto_closing_brackets: String,
    #[serde(rename = "editor.autoClosingQuotes")]
    pub auto_closing_quotes: String,
    #[serde(rename = "editor.autoClosingOvertype")]
    pub auto_closing_overtype: String,
    #[serde(rename = "editor.autoClosingDelete")]
    pub auto_closing_delete: String,
    #[serde(rename = "editor.autoSurround")]
    pub auto_surround: String,
    #[serde(rename = "editor.emptySelectionClipboard")]
    pub empty_selection_clipboard: bool,
    // ---- Files ----
    #[serde(rename = "files.autoSave")]
    pub auto_save: String,
    #[serde(rename = "files.autoSaveDelay")]
    pub auto_save_delay: u64,
    #[serde(rename = "files.trimTrailingWhitespace")]
    pub trim_trailing_whitespace: bool,
    #[serde(rename = "files.insertFinalNewline")]
    pub insert_final_newline: bool,
    #[serde(rename = "files.trimFinalNewlines")]
    pub trim_final_newlines: bool,
    #[serde(rename = "files.eol")]
    pub eol: String,
    /// Glob pattern → `true` (hidden from the explorer, quick open, and search).
    #[serde(rename = "files.exclude")]
    pub files_exclude: BTreeMap<String, serde_json::Value>,
    /// Also hide .gitignored files from the explorer (default: shown dimmed).
    #[serde(rename = "explorer.excludeGitIgnore")]
    pub exclude_git_ignore: bool,
    /// Confirm before moving files/folders with drag & drop in the explorer.
    #[serde(rename = "explorer.confirmDragAndDrop")]
    pub confirm_drag_and_drop: bool,
    /// The explorer expands folders and scrolls to the active tab's file when the tab changes (default: only its button does).
    #[serde(rename = "explorer.autoReveal")]
    pub explorer_auto_reveal: bool,
    /// Glob pattern → language id (`"**/templates/**/*.html": "jinja"`), see `syntax::set_associations`.
    /// Apply the project's `.editorconfig` (indentation, line endings, whitespace on save).
    /// Not a built-in VS Code setting (there it comes from the EditorConfig extension).
    #[serde(rename = "editorconfig.enable")]
    pub editorconfig: bool,
    #[serde(rename = "files.associations")]
    pub files_associations: BTreeMap<String, String>,
    // ---- Workbench & Window ----
    /// Built-in theme name; `None` = `theme.json` in the config folder, or the built-in dark theme.
    #[serde(rename = "workbench.colorTheme")]
    pub color_theme: Option<String>,
    /// File icon theme: `material-icon-theme` (built-in); `null`/other values = monochrome icons.
    #[serde(rename = "workbench.iconTheme")]
    pub icon_theme: Option<String>,
    #[serde(rename = "workbench.statusBar.visible")]
    pub status_bar_visible: bool,
    #[serde(rename = "workbench.activityBar.location")]
    pub activity_bar_location: String,
    /// Activity bar icons (`explorer`, `search`, `scm`, `debug`, `extensions`, `sessions:claude`, ...) from top to
    /// bottom; ones not listed come last. Written when an icon is dragged.
    #[serde(rename = "tubruk.activityBar.order")]
    pub activity_bar_order: Vec<String>,
    /// Activity bar icons hidden from its right-click menu.
    #[serde(rename = "tubruk.activityBar.hidden")]
    pub activity_bar_hidden: Vec<String>,
    /// `"left"` or `"right"`; the right side bar (Claude Code) moves to the opposite side.
    #[serde(rename = "workbench.sideBar.location")]
    pub sidebar_location: String,
    /// Not a VS Code setting (there only via zoom): text size of side bar contents.
    #[serde(rename = "workbench.sideBar.fontSize")]
    pub sidebar_font_size: f32,
    /// Not a VS Code setting: size of file/folder icons in the side bar.
    #[serde(rename = "workbench.sideBar.iconSize")]
    pub sidebar_icon_size: f32,
    /// The VS Code default is 8; here 14, the explorer indent width from the start.
    #[serde(rename = "workbench.tree.indent")]
    pub tree_indent: f32,
    #[serde(rename = "workbench.tree.renderIndentGuides")]
    pub tree_indent_guides: String,
    #[serde(rename = "workbench.reduceMotion")]
    pub reduce_motion: String,
    #[serde(rename = "workbench.localHistory.enabled")]
    pub local_history: bool,
    #[serde(rename = "workbench.localHistory.maxFileEntries")]
    pub local_history_max_entries: usize,
    /// Not a VS Code setting; mimics JetBrains' history age limit. 0 = unlimited.
    #[serde(rename = "workbench.localHistory.maxDays")]
    pub local_history_max_days: u64,
    #[serde(rename = "breadcrumbs.enabled")]
    pub breadcrumbs: bool,
    #[serde(rename = "window.commandCenter")]
    pub command_center: bool,
    /// Zoom of the whole window: each level is 20% larger (+) or smaller (-), fractions allowed.
    #[serde(rename = "window.zoomLevel")]
    pub zoom_level: f32,
    /// Not a VS Code setting: pets that roam around the window.
    #[serde(rename = "tubruk.pets.enabled")]
    pub pets_enabled: bool,
    /// List of pets (species, name, color, size); managed via the Settings UI.
    #[serde(rename = "tubruk.pets.list")]
    pub pets: Vec<Pet>,
    /// Not a VS Code setting: the song another app is playing (Spotify, browser) + its controls in the status bar.
    #[serde(rename = "tubruk.media.enabled")]
    pub media_enabled: bool,
    /// Color palette of the Now Playing card: `theme` (the theme's `tubruk.media.*` keys), `random` (random palette, changes every 5 minutes),
    /// or one of the names in `MEDIA_PALETTES`.
    #[serde(rename = "tubruk.media.palette")]
    pub media_palette: String,
    // ---- Terminal ----
    /// Empty = follows `editor.fontFamily`.
    #[serde(rename = "terminal.integrated.fontFamily")]
    pub terminal_font_family: String,
    #[serde(rename = "terminal.integrated.fontSize")]
    pub terminal_font_size: f32,
    #[serde(rename = "terminal.integrated.lineHeight")]
    pub terminal_line_height: f32,
    #[serde(rename = "terminal.integrated.cursorStyle")]
    pub terminal_cursor_style: String,
    #[serde(rename = "terminal.integrated.scrollback")]
    pub terminal_scrollback: usize,
    #[serde(rename = "terminal.integrated.fontLigatures.enabled")]
    pub terminal_ligatures: bool,
    // ---- SCM & Git ----
    #[serde(rename = "scm.diffDecorations")]
    pub diff_decorations: String,
    /// Git blame of the active line at the end of the line. Off by default in VS Code; on here.
    #[serde(rename = "git.blame.editorDecoration.enabled")]
    pub git_blame: bool,
    #[serde(rename = "git.blame.editorDecoration.template")]
    pub git_blame_template: String,
    /// Blame of the active line in the status bar.
    #[serde(rename = "git.blame.statusBarItem.enabled")]
    pub git_blame_status: bool,
    #[serde(rename = "git.blame.statusBarItem.template")]
    pub git_blame_status_template: String,
    /// Maximum number of changes shown per repo.
    #[serde(rename = "git.statusLimit")]
    pub git_status_limit: usize,
    /// Stage/unstage shows immediately before git finishes.
    #[serde(rename = "git.optimisticUpdate")]
    pub git_optimistic: bool,
    /// Side-by-side diff (`false` = inline).
    #[serde(rename = "diffEditor.renderSideBySide")]
    pub diff_side_by_side: bool,
    /// Depth of subfolders scanned for other repos in the project folder.
    #[serde(rename = "git.repositoryScanMaxDepth")]
    pub git_scan_depth: usize,
    /// Ask for confirmation before Sync (pull then push).
    #[serde(rename = "git.confirmSync")]
    pub git_confirm_sync: bool,
    /// Commit message line length warning (subject / other lines).
    #[serde(rename = "git.inputValidation")]
    pub git_input_validation: bool,
    #[serde(rename = "git.inputValidationSubjectLength")]
    pub git_subject_length: usize,
    #[serde(rename = "git.inputValidationLength")]
    pub git_line_length: usize,
    /// Committing with nothing staged stages everything right away, without asking.
    #[serde(rename = "git.enableSmartCommit")]
    pub git_smart_commit: bool,
    /// The "Commit (No Verify)" option in the Commit menu.
    #[serde(rename = "git.allowNoVerifyCommit")]
    pub git_allow_no_verify: bool,
    /// Untracked files: `mixed` (in Changes), `separate` (own group), `hidden`.
    #[serde(rename = "git.untrackedChanges")]
    pub git_untracked: String,
    /// Source Control change list: `list` or `tree`.
    #[serde(rename = "scm.defaultViewMode")]
    pub scm_view_mode: String,
    /// Extra/replacement language servers per name, on top of `DEFAULT_SERVERS`.
    #[serde(rename = "lsp.servers")]
    pub lsp_servers: BTreeMap<String, LanguageServer>,
    /// Language servers contributed by enabled extensions; filled by the editor, not from settings.json.
    /// Checked after all user `lsp_servers` entries and before the built-in servers.
    #[serde(skip)]
    pub extension_lsp_servers: BTreeMap<String, LanguageServer>,
    /// Shell profile name for new terminals, per OS like VS Code.
    #[serde(rename = "terminal.integrated.defaultProfile.windows")]
    pub default_profile_windows: Option<String>,
    #[serde(rename = "terminal.integrated.defaultProfile.osx")]
    pub default_profile_osx: Option<String>,
    #[serde(rename = "terminal.integrated.defaultProfile.linux")]
    pub default_profile_linux: Option<String>,
    /// Extra/replacement debug adapters per launch.json `type` (see crate `dap`).
    #[serde(rename = "debug.adapters")]
    pub debug_adapters: BTreeMap<String, DebugAdapter>,
    /// `"default"` (or empty) = follows `editor.fontFamily`.
    #[serde(rename = "debug.console.fontFamily")]
    pub debug_console_font_family: String,
    #[serde(rename = "debug.console.fontSize")]
    pub debug_console_font_size: f32,
    /// Message font in the Claude Code/Codex tab. `"default"` (or empty) = the UI font.
    #[serde(rename = "chat.fontFamily")]
    pub chat_font_family: String,
    /// Message text size; labels and badges in the agent tab scale proportionally.
    #[serde(rename = "chat.fontSize")]
    pub chat_font_size: f32,
    /// Font of code blocks, diffs, and shell output in the agent tab. `"default"` = follows `editor.fontFamily`.
    #[serde(rename = "chat.editor.fontFamily")]
    pub chat_editor_font_family: String,
    #[serde(rename = "chat.editor.fontSize")]
    pub chat_editor_font_size: f32,
    /// Ids of disabled extensions (still installed, but their contributions are not loaded).
    #[serde(rename = "extensions.disabled")]
    pub disabled_extensions: Vec<String>,
    /// Where Claude Code opens: `"panel"` = editor tab, `"sidebar"` = right side bar.
    #[serde(rename = "claudeCode.preferredLocation")]
    pub claude_location: String,
    /// Offer the "Bypass permissions" mode of Claude Code.
    #[serde(rename = "claudeCode.allowDangerouslySkipPermissions")]
    pub claude_allow_bypass: bool,
    /// Not a VS Code setting: a mascot walking along the top edge of the Claude Code input.
    #[serde(rename = "tubruk.claudeCode.mascot")]
    pub claude_mascot: bool,
    /// Same as `claude_mascot`, for the Codex input.
    #[serde(rename = "tubruk.codex.mascot")]
    pub codex_mascot: bool,
    /// Same as `claude_mascot`, for the Gemini input.
    #[serde(rename = "tubruk.gemini.mascot")]
    pub gemini_mascot: bool,
    /// Where Codex opens, same values as `claude_location`.
    #[serde(rename = "codex.preferredLocation")]
    pub codex_location: String,
    /// Where Gemini opens, same values as `claude_location`.
    #[serde(rename = "gemini.preferredLocation")]
    pub gemini_location: String,
    /// Keys the editor doesn't know (e.g. `rust-analyzer.check.command`), kept for
    /// language servers; see `language_server_settings`.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// One pet in `tubruk.pets.list`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Pet {
    /// `cat`, `dog`, `rabbit`, `fox`, or `blob`.
    pub kind: String,
    pub name: String,
    /// Fur color `#rrggbb`; empty = the species' default color.
    pub color: String,
    /// `small`, `medium`, or `large`.
    pub size: String,
}

impl Default for Pet {
    fn default() -> Pet {
        Pet { kind: "cat".into(), name: "Mochi".into(), color: String::new(), size: "medium".into() }
    }
}

/// One `debug.adapters` entry. Fields left empty are taken from the built-in adapter for
/// the same `type`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DebugAdapter {
    pub command: Option<String>,
    /// For the `tcp` transport, `${port}` is replaced by the port chosen by the editor.
    pub args: Option<Vec<String>>,
    pub transport: Option<DebugTransport>,
}

/// How the editor talks to the debug adapter.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DebugTransport {
    /// DAP messages over the adapter process's stdin/stdout.
    #[default]
    Stdio,
    /// The adapter is started with a port, then the editor connects to `127.0.0.1:port`.
    Tcp,
}

/// One `lsp.servers` entry. Fields left empty are taken from the built-in server with the same name.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct LanguageServer {
    /// Server program; an empty string disables this server.
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    /// File extensions (without the dot) handled by this server.
    pub extensions: Option<Vec<String>>,
    /// Sent as is as `initializationOptions` in the `initialize` request.
    #[serde(rename = "initializationOptions")]
    pub initialization_options: Option<serde_json::Value>,
    /// Runs alongside the document's main server (like ESLint next to TypeScript), rather than
    /// replacing it.
    pub additional: Option<bool>,
}

/// A complete server: ready to run.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerCommand {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// `Null` if not set.
    pub initialization_options: serde_json::Value,
    /// Additional server: runs alongside the document's main server.
    pub additional: bool,
    /// Project requirements for the server to run (and be downloaded).
    pub activation: Activation,
    /// Servers not run for this document if this server is active (Deno replaces
    /// `typescript` in Deno projects).
    pub replaces: Option<&'static str>,
    /// Programs that must exist for the server to be useful (rust-analyzer needs `cargo`).
    pub toolchain: Option<Toolchain>,
}

/// Toolchain needed by a server: without these programs the server is not downloaded or
/// run, and the user is given `hint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Toolchain {
    /// Programs looked up on PATH.
    pub requires: &'static [&'static str],
    /// Sentence for the user along with an install link. Also shown if a server that is only
    /// used from PATH is not installed.
    pub hint: &'static str,
}

/// Toolchain per built-in server.
const TOOLCHAINS: &[(&str, Toolchain)] = &[
    ("rust-analyzer", Toolchain { requires: &["cargo"], hint: "Install Rust (https://rustup.rs) to enable IntelliSense for Rust." }),
    ("gopls", Toolchain { requires: &["go"], hint: "Install Go (https://go.dev/dl) to enable IntelliSense for Go." }),
    (
        "jdtls",
        Toolchain {
            requires: &["java"],
            hint: "Install JDK 25 or newer (https://adoptium.net) to enable IntelliSense for Java.",
        },
    ),
    (
        "csharp-ls",
        Toolchain {
            requires: &["dotnet"],
            hint: "Install the .NET SDK (https://dot.net) and csharp-ls (dotnet tool install -g csharp-ls) to enable IntelliSense for C#.",
        },
    ),
    (
        "kotlin-language-server",
        Toolchain {
            requires: &["java"],
            hint: "Install a JDK (https://adoptium.net) and kotlin-language-server (https://github.com/fwcd/kotlin-language-server) to enable IntelliSense for Kotlin.",
        },
    ),
];

/// Project requirement for running a server: one of the files exists, or `package.json` lists one of
/// the packages, in the opened file's folder or its parent folders up to the project root (monorepos and
/// projects in subfolders: `apps/web/package.json`). Empty = always.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activation {
    /// File names; `*` at the end = prefix (`eslint.config.*`).
    pub files: &'static [&'static str],
    /// Packages in `dependencies`, `devDependencies`, or `peerDependencies`.
    pub npm: &'static [&'static str],
}

impl Activation {
    /// Requirement met for `file` in project `root` (files outside `root`: only `root` is checked).
    pub fn matches(&self, root: &Path, file: &Path) -> bool {
        if self.files.is_empty() && self.npm.is_empty() {
            return true;
        }
        project_dirs(root, file).any(|dir| self.matches_dir(dir))
    }

    fn matches_dir(&self, dir: &Path) -> bool {
        let names: Vec<String> = std::fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let file = self.files.iter().any(|f| match f.strip_suffix('*') {
            Some(prefix) => names.iter().any(|n| n.starts_with(prefix)),
            None => names.iter().any(|n| n == f),
        });
        file || (!self.npm.is_empty() && package_uses(dir, self.npm))
    }
}

/// The folder of `file` and its parents inside `root`, deepest first, ending with `root`.
fn project_dirs<'a>(root: &'a Path, file: &'a Path) -> impl Iterator<Item = &'a Path> {
    file.ancestors().skip(1).take_while(move |d| *d != root && d.starts_with(root)).chain(std::iter::once(root))
}

/// `package.json` in `root` lists one of `packages` as a dependency.
pub fn package_uses(root: &Path, packages: &[&str]) -> bool {
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else { return false };
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .filter_map(|key| manifest[key].as_object())
        .any(|deps| packages.iter().any(|p| deps.contains_key(*p)))
}

/// Project requirements for built-in main servers.
const ACTIVATION: &[(&str, Activation)] =
    &[("graphql", Activation { files: &["graphql.config.*", ".graphqlrc*"], npm: &[] })];

/// Built-in additional servers: (server name, extra extensions, project requirement). Empty extensions =
/// all extensions of its `DEFAULT_SERVERS` row, and that server is only ever an additional server;
/// extensions set = main server for its own extensions, and additional for these extensions.
const ADDITIONAL: &[(&str, &[&str], Activation)] = &[
    ("eslint", &[], Activation { files: &["eslint.config.*", ".eslintrc*"], npm: &["eslint"] }),
    ("biome", &[], Activation { files: &["biome.json", "biome.jsonc"], npm: &[] }),
    // Ruff lint is only active if the project configures it (see `ui::workspace::server_config`);
    // formatting always, because pyright doesn't format.
    ("ruff", &[], Activation { files: &[], npm: &[] }),
    (
        "tailwindcss",
        &[],
        Activation {
            files: &["tailwind.config.*"],
            npm: &["tailwindcss", "@tailwindcss/vite", "@tailwindcss/postcss", "@tailwindcss/cli"],
        },
    ),
    // Vue 3 hybrid mode: TypeScript features in `.vue` are handled by the Vue plugin in the TypeScript server.
    ("typescript", &["vue"], Activation { files: &[], npm: &["vue", "nuxt"] }),
    // Angular templates and components; their TypeScript still comes from the `typescript` server.
    ("angular", &[], Activation { files: &[], npm: &["@angular/core"] }),
    // Replaces the `typescript` server (see `REPLACES`), rather than running alongside it.
    ("deno", &[], Activation { files: &["deno.json", "deno.jsonc"], npm: &[] }),
    ("stylelint", &[], Activation { files: &[".stylelintrc*", "stylelint.config.*"], npm: &[] }),
];

/// Additional servers that replace another server when active: (name, replaced server).
const REPLACES: &[(&str, &str)] = &[("deno", "typescript")];

/// Built-in servers: (name, program, arguments, extensions or file names). Used if the program
/// is on PATH; those not installed are just noted once in Output (or the `TOOLCHAINS` hint).
const DEFAULT_SERVERS: &[(&str, &str, &[&str], &[&str])] = &[
    ("rust-analyzer", "rust-analyzer", &[], &["rs"]),
    ("typescript", "typescript-language-server", &["--stdio"], &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]),
    ("pyright", "pyright-langserver", &["--stdio"], &["py", "pyw", "pyi"]),
    ("gopls", "gopls", &[], &["go"]),
    (
        "clangd",
        "clangd",
        &[],
        &["c", "h", "cc", "cpp", "cxx", "c++", "hpp", "hh", "hxx", "h++", "ipp", "inl", "tpp", "ixx", "cppm", "cu", "cuh", "m"],
    ),
    ("intelephense", "intelephense", &["--stdio"], &["php", "phtml"]),
    ("jdtls", "jdtls", &[], &["java"]),
    ("csharp-ls", "csharp-ls", &[], &["cs", "csx"]),
    ("kotlin-language-server", "kotlin-language-server", &[], &["kt", "kts"]),
    ("metals", "metals", &[], &["scala", "sc", "sbt"]),
    ("sourcekit-lsp", "sourcekit-lsp", &[], &["swift"]),
    ("dart", "dart", &["language-server", "--protocol=lsp"], &["dart"]),
    ("ruby-lsp", "ruby-lsp", &[], &["rb", "rake", "gemspec", "ru", "gemfile", "rakefile"]),
    ("lua-language-server", "lua-language-server", &[], &["lua"]),
    ("elixir-ls", "elixir-ls", &[], &["ex", "exs"]),
    ("erlang_ls", "erlang_ls", &[], &["erl", "hrl"]),
    ("haskell-language-server", "haskell-language-server-wrapper", &["--lsp"], &["hs"]),
    ("ocamllsp", "ocamllsp", &[], &["ml", "mli"]),
    ("fsautocomplete", "fsautocomplete", &[], &["fs", "fsx", "fsi"]),
    ("elm-language-server", "elm-language-server", &[], &["elm"]),
    ("zls", "zls", &[], &["zig"]),
    ("nil", "nil", &[], &["nix"]),
    ("html", "vscode-html-language-server", &["--stdio"], &["html", "htm", "xhtml"]),
    ("css", "vscode-css-language-server", &["--stdio"], &["css", "scss", "less"]),
    ("json", "vscode-json-language-server", &["--stdio"], &["json", "jsonc", "json5"]),
    ("vue", "vue-language-server", &["--stdio"], &["vue"]),
    ("svelte", "svelteserver", &["--stdio"], &["svelte"]),
    ("yaml", "yaml-language-server", &["--stdio"], &["yaml", "yml"]),
    ("taplo", "taplo", &["lsp", "stdio"], &["toml"]),
    ("lemminx", "lemminx", &[], &["xml", "xsd", "xsl", "xslt", "svg", "xaml", "csproj", "props", "targets"]),
    ("marksman", "marksman", &["server"], &["md", "markdown"]),
    ("bash-language-server", "bash-language-server", &["start"], &["sh", "bash", "zsh"]),
    ("terraform-ls", "terraform-ls", &["serve"], &["tf", "tfvars"]),
    ("dockerfile", "docker-langserver", &["--stdio"], &["dockerfile", "containerfile"]),
    ("cmake", "cmake-language-server", &[], &["cmake", "cmakelists.txt"]),
    ("eslint", "vscode-eslint-language-server", &["--stdio"], &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"]),
    // Program from the project's `node_modules` (`@biomejs/biome`), not downloaded by the editor.
    ("biome", "biome", &["lsp-proxy"], &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "json", "jsonc", "css", "graphql", "gql"]),
    ("ruff", "ruff", &["server"], &["py", "pyi"]),
    (
        "tailwindcss",
        "tailwindcss-language-server",
        &["--stdio"],
        &["html", "htm", "css", "scss", "less", "js", "jsx", "ts", "tsx", "vue", "svelte", "php", "erb", "ejs", "astro", "mdx"],
    ),
    ("prisma", "prisma-language-server", &["--stdio"], &["prisma"]),
    // Only run if the project has a GraphQL config (see `ui::workspace::language`).
    ("graphql", "graphql-lsp", &["server", "-m", "stream"], &["graphql", "gql", "graphqls"]),
    // TypeScript and `@angular/language-service` location arguments are added by the editor (`ui::workspace::server_config`).
    ("angular", "ngserver", &["--stdio"], &["html", "ts"]),
    // From PATH only: Deno projects always have `deno` installed.
    ("deno", "deno", &["lsp"], &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]),
    ("astro", "astro-ls", &["--stdio"], &["astro"]),
    ("mdx", "mdx-language-server", &["--stdio"], &["mdx"]),
    ("stylelint", "stylelint-language-server", &["--stdio"], &["css", "scss", "less"]),
];

impl Default for Settings {
    fn default() -> Self {
        let s = |v: &str| v.to_string();
        Self {
            font_family: platform::default_monospace_font().to_string(),
            font_size: 14.0,
            font_weight: s("normal"),
            font_ligatures: serde_json::Value::Bool(false),
            line_height: 0.,
            code_lens_font_family: String::new(),
            code_lens_font_size: 0.,
            inlay_hints_font_family: String::new(),
            inlay_hints_font_size: 0.,
            tab_size: 4,
            insert_spaces: true,
            detect_indentation: true,
            line_numbers: s("on"),
            occurrences_highlight: "singleFile".into(),
            inlay_hints: "on".into(),
            semantic_highlighting: "configuredByTheme".into(),
            code_lens: true,
            render_line_highlight: s("line"),
            render_whitespace: s("selection"),
            word_wrap: s("off"),
            word_wrap_column: 80,
            wrapping_indent: s("same"),
            rulers: Vec::new(),
            cursor_style: s("line"),
            cursor_width: 0.,
            cursor_blinking: s("blink"),
            cursor_smooth_caret: s("explicit"),
            cursor_surrounding_lines: 0,
            scroll_beyond_last_line: true,
            smooth_scrolling: true,
            mouse_wheel_scroll_sensitivity: 1.,
            fast_scroll_sensitivity: 5.,
            minimap: true,
            minimap_max_column: 120,
            minimap_show_slider: s("mouseover"),
            indent_guides: true,
            match_brackets: s("always"),
            bracket_pair_colorization: true,
            folding: true,
            folding_strategy: "auto".into(),
            linked_editing: false,
            sticky_scroll: true,
            sticky_scroll_max: 5,
            emmet_show: "always".into(),
            emmet_tab: false,
            glyph_margin: true,
            hover_enabled: true,
            hover_delay: 300,
            parameter_hints: true,
            suggest_on_trigger_characters: true,
            quick_suggestions: serde_json::json!({"other": "on", "comments": "off", "strings": "off"}),
            accept_suggestion_on_enter: s("on"),
            suggest_insert_mode: s("insert"),
            suggest_selection: s("first"),
            accept_suggestion_on_commit_character: true,
            word_based_suggestions: s("matchingDocuments"),
            format_on_save: false,
            format_on_type: false,
            auto_closing_brackets: s("languageDefined"),
            auto_closing_quotes: s("languageDefined"),
            auto_closing_overtype: s("auto"),
            auto_closing_delete: s("auto"),
            auto_surround: s("languageDefined"),
            empty_selection_clipboard: true,
            auto_save: s("off"),
            auto_save_delay: 1000,
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            trim_final_newlines: false,
            eol: s("auto"),
            files_exclude: ["**/.git", "**/.svn", "**/.hg", "**/.jj", "**/.DS_Store", "**/Thumbs.db"]
                .into_iter()
                .map(|p| (p.to_string(), serde_json::Value::Bool(true)))
                .collect(),
            exclude_git_ignore: false,
            confirm_drag_and_drop: false,
            explorer_auto_reveal: false,
            files_associations: BTreeMap::new(),
            editorconfig: true,
            color_theme: None,
            icon_theme: Some(s("material-icon-theme")),
            status_bar_visible: true,
            activity_bar_location: s("default"),
            activity_bar_order: Vec::new(),
            activity_bar_hidden: Vec::new(),
            sidebar_location: s("left"),
            sidebar_font_size: 13.,
            sidebar_icon_size: 15.,
            tree_indent: 14.,
            tree_indent_guides: s("onHover"),
            reduce_motion: s("auto"),
            local_history: true,
            local_history_max_entries: 50,
            local_history_max_days: 7,
            breadcrumbs: true,
            command_center: true,
            zoom_level: 0.,
            pets_enabled: false,
            media_enabled: true,
            media_palette: s("theme"),
            claude_mascot: false,
            codex_mascot: false,
            gemini_mascot: false,
            pets: vec![Pet::default()],
            terminal_font_family: String::new(),
            terminal_font_size: 14.,
            terminal_line_height: 1.,
            terminal_cursor_style: s("block"),
            terminal_scrollback: 1000,
            terminal_ligatures: false,
            diff_decorations: s("all"),
            git_blame: true,
            git_blame_template: s("${subject}, ${authorName} (${authorDateAgo})"),
            git_blame_status: true,
            git_blame_status_template: s("${authorName} (${authorDateAgo})"),
            git_status_limit: 10000,
            git_optimistic: true,
            diff_side_by_side: true,
            git_scan_depth: 1,
            git_confirm_sync: true,
            git_input_validation: false,
            git_subject_length: 50,
            git_line_length: 72,
            git_smart_commit: false,
            git_allow_no_verify: false,
            git_untracked: s("mixed"),
            scm_view_mode: s("list"),
            lsp_servers: BTreeMap::new(),
            extension_lsp_servers: BTreeMap::new(),
            default_profile_windows: None,
            default_profile_osx: None,
            default_profile_linux: None,
            debug_adapters: BTreeMap::new(),
            debug_console_font_family: s("default"),
            debug_console_font_size: 14.,
            chat_font_family: s("default"),
            chat_font_size: 13.5,
            chat_editor_font_family: s("default"),
            chat_editor_font_size: 12.5,
            disabled_extensions: Vec::new(),
            claude_location: "panel".into(),
            claude_allow_bypass: false,
            codex_location: "panel".into(),
            gemini_location: "panel".into(),
            other: serde_json::Map::new(),
        }
    }
}

/// Settings key of the default terminal profile for this OS.
pub fn default_profile_key() -> &'static str {
    match platform::SETTINGS_OS {
        "windows" => "terminal.integrated.defaultProfile.windows",
        "osx" => "terminal.integrated.defaultProfile.osx",
        _ => "terminal.integrated.defaultProfile.linux",
    }
}

/// Control type for one setting in the Settings UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SettingKind {
    Bool,
    /// A number in the range `min..=max`; `integer` = no fractions.
    Number { min: f64, max: f64, integer: bool },
    Text,
    /// Font family list: free text, plus a menu of the bundled and installed fonts filled by the UI.
    Font,
    /// Theme name; its options (built-in + extension themes) are filled by the UI.
    Theme,
    /// Shell profile name; options from `platform::shell_profiles()`, filled by the UI.
    TerminalProfile,
    /// One of a fixed set of string values, with a description of each value (may be empty).
    Enum(&'static [(&'static str, &'static str)]),
    /// Array or object: in the UI only an "Edit in settings.json" link, like VS Code.
    Json,
    /// `tubruk.pets.list`: pet manager UI (add, remove, name, species, color, size).
    Pets,
}

/// One setting shown in the Settings UI.
#[derive(Clone, Copy, Debug)]
pub struct SettingSpec {
    pub key: &'static str,
    /// Position in the UI's left list: category, then sub-category if any (`"Text Editor/Cursor"`).
    pub category: &'static str,
    pub description: &'static str,
    pub kind: SettingKind,
}

impl SettingSpec {
    /// VS Code-style title from the key: (`"Editor › Minimap: "`, `"Enabled"`).
    pub fn label(&self) -> (String, String) {
        label(self.key)
    }
}

/// `editor.minimap.enabled` → (`"Editor › Minimap: "`, `"Enabled"`): each camelCase segment
/// is split into capitalized words, the last segment becomes the setting name.
pub fn label(key: &str) -> (String, String) {
    let words = |segment: &str| {
        let mut out = String::new();
        for (i, c) in segment.chars().enumerate() {
            if i == 0 {
                out.extend(c.to_uppercase());
            } else {
                if c.is_uppercase() {
                    out.push(' ');
                }
                out.push(c);
            }
        }
        out
    };
    let segments: Vec<String> = key.split('.').map(words).collect();
    match segments.split_last() {
        Some((name, [])) => (String::new(), name.clone()),
        Some((name, prefix)) => (format!("{}: ", prefix.join(" › ")), name.clone()),
        None => (String::new(), String::new()),
    }
}

/// Settings in the "Commonly Used" category, in VS Code's order.
pub const COMMONLY_USED: &[&str] = &[
    "files.autoSave",
    "editor.fontSize",
    "editor.fontFamily",
    "editor.fontLigatures",
    "editor.tabSize",
    "editor.renderWhitespace",
    "editor.cursorStyle",
    "editor.insertSpaces",
    "editor.wordWrap",
    "files.exclude",
    "workbench.colorTheme",
];

/// Options of `tubruk.media.palette`; their colors are in `ui::media::palette`.
pub const MEDIA_PALETTES: &[(&str, &str)] = &[
    ("theme", "Use the colors of the current color theme."),
    ("random", "Switch to a random palette every 5 minutes."),
    ("cyberLime", "Black with lime and cyan."),
    ("electricBlue", "Deep navy with electric blue and yellow."),
    ("magentaPop", "Black with hot pink and yellow."),
    ("blazingOrange", "Charcoal with fire orange and yellow."),
    ("neonPurple", "Night purple with pink and ice blue."),
    ("tropicalTeal", "Deep sea green with teal and coral."),
    ("rubyRed", "Wine black with red and gold."),
    ("goldenYellow", "Coffee black with yellow and pink."),
    ("auroraGreen", "Night forest with neon green and violet."),
    ("skyBlue", "Blue night with sky blue and orange."),
];

const AUTO_CLOSE: &[(&str, &str)] = &[
    ("always", ""),
    ("languageDefined", "Use language configurations to determine when to autoclose."),
    ("beforeWhitespace", "Autoclose only when the cursor is to the left of whitespace."),
    ("never", ""),
];
const AUTO_EDIT: &[(&str, &str)] =
    &[("always", ""), ("auto", "Only if they were automatically inserted."), ("never", "")];

/// Settings changeable via the UI, ordered by category. `extensions.disabled` is managed by the
/// Extensions view and not shown here.
pub fn schema() -> Vec<SettingSpec> {
    use SettingKind::*;
    let spec = |category, key, description, kind| SettingSpec { key, category, description, kind };
    let int = |min: f64, max: f64| Number { min, max, integer: true };
    let num = |min: f64, max: f64| Number { min, max, integer: false };
    vec![
        // ---- Text Editor ----
        spec("Text Editor", "editor.tabSize", "The number of spaces a tab is equal to. This setting is overridden based on the file contents when `editor.detectIndentation` is on.", int(1., 100.)),
        spec("Text Editor", "editor.insertSpaces", "Insert spaces when pressing `Tab`. This setting is overridden based on the file contents when `editor.detectIndentation` is on.", Bool),
        spec("Text Editor", "editor.detectIndentation", "Controls whether `editor.tabSize` and `editor.insertSpaces` will be automatically detected when a file is opened based on the file contents.", Bool),
        spec("Text Editor", "editor.lineNumbers", "Controls the display of line numbers.", Enum(&[
            ("on", "Line numbers are rendered as absolute number."),
            ("off", "Line numbers are not rendered."),
            ("relative", "Line numbers are rendered as distance in lines to cursor position."),
            ("interval", "Line numbers are rendered every 10 lines."),
        ])),
        spec("Text Editor", "editor.renderWhitespace", "Controls how the editor should render whitespace characters.", Enum(&[
            ("none", ""),
            ("boundary", "Render whitespace characters except for single spaces between words."),
            ("selection", "Render whitespace characters only on selected text."),
            ("trailing", "Render only trailing whitespace characters."),
            ("all", ""),
        ])),
        spec("Text Editor", "editor.wordWrap", "Controls how lines should wrap.", Enum(&[
            ("off", "Lines will never wrap."),
            ("on", "Lines will wrap at the viewport width."),
            ("wordWrapColumn", "Lines will wrap at `editor.wordWrapColumn`."),
            ("bounded", "Lines will wrap at the minimum of viewport and `editor.wordWrapColumn`."),
        ])),
        spec("Text Editor", "editor.wordWrapColumn", "Controls the wrapping column of the editor when `editor.wordWrap` is `wordWrapColumn` or `bounded`.", int(1., 10000.)),
        spec("Text Editor", "editor.wrappingIndent", "Controls the indentation of wrapped lines.", Enum(&[
            ("none", "No indentation. Wrapped lines begin at column 1."),
            ("same", "Wrapped lines get the same indentation as the parent."),
            ("indent", "Wrapped lines get +1 indentation toward the parent."),
            ("deepIndent", "Wrapped lines get +2 indentation toward the parent."),
        ])),
        spec("Text Editor", "editor.renderLineHighlight", "Controls how the editor should render the current line highlight.", Enum(&[
            ("none", ""),
            ("gutter", ""),
            ("line", ""),
            ("all", "Highlights both the gutter and the current line."),
        ])),
        spec("Text Editor", "editor.rulers", "Render vertical rulers after a certain number of monospace characters. Use multiple values for multiple rulers. No rulers are drawn if array is empty.", Json),
        spec("Text Editor", "editor.guides.indentation", "Controls whether the editor should render indent guides.", Bool),
        spec("Text Editor", "editor.occurrencesHighlight", "Controls whether the editor should highlight semantic symbol occurrences.", Enum(&[
            ("off", "Does not highlight occurrences."),
            ("singleFile", "Highlights occurrences only in the current file."),
            ("multiFile", "Experimental: Highlights occurrences across all valid open files."),
        ])),
        spec("Text Editor", "editor.semanticHighlighting.enabled", "Controls whether semantic highlighting from the language server is shown.", Enum(&[
            ("true", "Semantic highlighting is enabled for all color themes."),
            ("false", "Semantic highlighting is disabled for all color themes."),
            ("configuredByTheme", "Semantic highlighting is configured by the current color theme's `semanticHighlighting` setting."),
        ])),
        spec("Text Editor", "editor.codeLens", "Controls whether the editor shows CodeLens.", Bool),
        spec("Text Editor/Inlay Hints", "editor.inlayHints.enabled", "Enables the inlay hints in the editor.", Enum(&[
            ("on", "Inlay hints are enabled."),
            ("onUnlessPressed", "Inlay hints are showing by default and hide when holding Ctrl+Alt."),
            ("offUnlessPressed", "Inlay hints are hidden by default and show when holding Ctrl+Alt."),
            ("off", "Inlay hints are disabled."),
        ])),
        spec("Text Editor", "editor.matchBrackets", "Highlight matching brackets.", Enum(&[("always", ""), ("near", ""), ("never", "")])),
        spec("Text Editor", "editor.bracketPairColorization.enabled", "Controls whether bracket pair colorization is enabled or not. Colors come from the `editorBracketHighlight.*` keys of the color theme.", Bool),
        spec("Text Editor", "editor.folding", "Controls whether the editor has code folding enabled.", Bool),
        spec("Text Editor", "editor.foldingStrategy", "Controls the strategy for computing folding ranges.", Enum(&[
            ("auto", "Use a language-specific folding strategy if available, else the indentation-based one."),
            ("indentation", "Use the indentation-based folding strategy."),
        ])),
        spec("Text Editor", "editor.stickyScroll.enabled", "Shows the nested current scopes during the scroll at the top of the editor.", Bool),
        spec("Text Editor", "editor.stickyScroll.maxLineCount", "Defines the maximum number of sticky lines to show.", Number { min: 1., max: 20., integer: true }),
        spec("Extensions/Emmet", "emmet.showExpandedAbbreviation", "Shows expanded Emmet abbreviations as suggestions.", Enum(&[
            ("never", "Never show Emmet abbreviations in the suggestion list for any language."),
            ("inMarkupAndStylesheetFilesOnly", "Show Emmet suggestions only for languages that are purely markup and stylesheet based."),
            ("always", "Always show Emmet suggestions in all Emmet supported modes as well as the languages that have a mapping in `emmet.includeLanguages`."),
        ])),
        spec("Extensions/Emmet", "emmet.triggerExpansionOnTab", "When enabled, Emmet abbreviations are expanded when pressing TAB.", Bool),
        spec("Text Editor", "editor.linkedEditing", "Controls whether the editor has linked editing enabled. Depending on the language, related symbols such as HTML tags, are updated while editing.", Bool),
        spec("Text Editor", "editor.glyphMargin", "Controls whether the editor should render the vertical glyph margin. Glyph margin is mostly used for debugging.", Bool),
        spec("Text Editor", "editor.scrollBeyondLastLine", "Controls whether the editor will scroll beyond the last line.", Bool),
        spec("Text Editor", "editor.smoothScrolling", "Controls whether the editor will scroll using an animation.", Bool),
        spec("Text Editor", "editor.mouseWheelScrollSensitivity", "A multiplier to be used on the `deltaX` and `deltaY` of mouse wheel scroll events.", num(0.1, 100.)),
        spec("Text Editor", "editor.fastScrollSensitivity", "Scrolling speed multiplier when pressing `Alt`.", num(0.1, 100.)),
        spec("Text Editor", "editor.hover.enabled", "Controls whether the hover is shown.", Bool),
        spec("Text Editor", "editor.hover.delay", "Controls the delay in milliseconds after which the hover is shown.", int(0., 10000.)),
        spec("Workbench/Local History", "workbench.localHistory.maxDays", "Controls how many days local file history entries are kept. Older entries are discarded the next time the file is saved. Set to 0 to keep entries regardless of age.", int(0., 3650.)),
        spec("Text Editor", "editor.parameterHints.enabled", "Enables a pop-up that shows parameter documentation and type information as you type.", Bool),
        spec("Text Editor", "editor.autoClosingBrackets", "Controls whether the editor should automatically close brackets after the user adds an opening bracket.", Enum(AUTO_CLOSE)),
        spec("Text Editor", "editor.autoClosingQuotes", "Controls whether the editor should automatically close quotes after the user adds an opening quote.", Enum(AUTO_CLOSE)),
        spec("Text Editor", "editor.autoClosingOvertype", "Controls whether the editor should type over closing quotes or brackets.", Enum(AUTO_EDIT)),
        spec("Text Editor", "editor.autoClosingDelete", "Controls whether the editor should remove adjacent closing quotes or brackets when deleting.", Enum(AUTO_EDIT)),
        spec("Text Editor", "editor.autoSurround", "Controls whether the editor should automatically surround selections when typing quotes or brackets.", Enum(&[
            ("languageDefined", "Use language configurations to determine when to automatically surround selections."),
            ("quotes", "Surround with quotes but not brackets."),
            ("brackets", "Surround with brackets but not quotes."),
            ("never", ""),
        ])),
        spec("Text Editor", "editor.emptySelectionClipboard", "Controls whether copying without a selection copies the current line.", Bool),
        spec("Text Editor/Cursor", "editor.cursorStyle", "Controls the cursor style in insert input mode.", Enum(&[
            ("line", ""), ("block", ""), ("underline", ""), ("line-thin", ""), ("block-outline", ""), ("underline-thin", ""),
        ])),
        spec("Text Editor/Cursor", "editor.cursorWidth", "Controls the width of the cursor when `editor.cursorStyle` is set to `line`.", int(0., 20.)),
        spec("Text Editor/Cursor", "editor.cursorBlinking", "Control the cursor animation style.", Enum(&[
            ("blink", ""), ("smooth", ""), ("phase", ""), ("expand", ""), ("solid", ""),
        ])),
        spec("Text Editor/Cursor", "editor.cursorSmoothCaretAnimation", "Controls whether the smooth caret animation should be enabled.", Enum(&[
            ("off", "Smooth caret animation is disabled."),
            ("explicit", "Smooth caret animation is enabled only when the user moves the cursor with an explicit gesture."),
            ("on", "Smooth caret animation is always enabled."),
        ])),
        spec("Text Editor/Cursor", "editor.cursorSurroundingLines", "Controls the minimal number of visible leading lines (minimum 0) and trailing lines (minimum 1) surrounding the cursor. Known as 'scrollOff' or 'scrollOffset' in some other editors.", int(0., 100.)),
        spec("Text Editor/Font", "editor.fontFamily", "Controls the font family.", Font),
        spec("Text Editor/Font", "editor.fontSize", "Controls the font size in pixels.", num(6., 100.)),
        spec("Text Editor/Font", "editor.fontLigatures", "Configures font ligatures, such as `=>` and `!=` drawn as one symbol. The font must support them, like the bundled Cascadia Code, Fira Code, and JetBrains Mono. In settings.json this can also be a string for the value of the CSS 'font-feature-settings' property.", Enum(&[
            ("true", "Enables font ligatures."),
            ("false", "Disables font ligatures."),
        ])),
        spec("Text Editor/Font", "editor.fontWeight", "Controls the font weight. Accepts \"normal\" and \"bold\" keywords or numbers between 1 and 1000.", Text),
        spec("Text Editor/Code Lens", "editor.codeLensFontFamily", "Controls the font family for CodeLens.", Font),
        spec("Text Editor/Code Lens", "editor.codeLensFontSize", "Controls the font size in pixels for CodeLens. When set to 0, 90% of `editor.fontSize` is used.", num(0., 100.)),
        spec("Text Editor/Inlay Hints", "editor.inlayHints.fontFamily", "Controls font family of inlay hints in the editor. When set to empty, the `editor.fontFamily` is used.", Font),
        spec("Text Editor/Inlay Hints", "editor.inlayHints.fontSize", "Controls font size of inlay hints in the editor. As default the `editor.fontSize` is used when the configured value is less than `5` or greater than the editor font size.", num(0., 100.)),
        spec("Text Editor/Font", "editor.lineHeight", "Controls the line height. Use 0 to automatically compute the line height from the font size. Values between 0 and 8 will be used as a multiplier with the font size. Values greater than or equal to 8 will be used as effective values.", num(0., 150.)),
        spec("Text Editor/Formatting", "editor.formatOnType", "Controls whether the editor should automatically format the line after typing. A formatter must be available.", Bool),
        spec("Text Editor/Formatting", "editor.formatOnSave", "Format a file on save. A formatter must be available and the editor must not be shutting down. When `files.autoSave` is set to `afterDelay`, the file will only be formatted when saved explicitly.", Bool),
        spec("Text Editor/Minimap", "editor.minimap.enabled", "Controls whether the minimap is shown.", Bool),
        spec("Text Editor/Minimap", "editor.minimap.maxColumn", "Limit the width of the minimap to render at most a certain number of columns.", int(1., 10000.)),
        spec("Text Editor/Minimap", "editor.minimap.showSlider", "Controls when the minimap slider is shown.", Enum(&[("always", ""), ("mouseover", "")])),
        spec("Text Editor/Suggestions", "editor.quickSuggestions", "Controls whether suggestions should automatically show up while typing. This can be controlled for typing in comments, strings, and other code.", Json),
        spec("Text Editor/Suggestions", "editor.suggestOnTriggerCharacters", "Controls whether suggestions should automatically show up when typing trigger characters.", Bool),
        spec("Text Editor/Suggestions", "editor.acceptSuggestionOnEnter", "Controls whether suggestions should be accepted on `Enter`, in addition to `Tab`. Helps to avoid ambiguity between inserting new lines or accepting suggestions.", Enum(&[
            ("on", ""),
            ("smart", "Only accept a suggestion with `Enter` when it makes a textual change."),
            ("off", ""),
        ])),
        spec("Text Editor/Suggestions", "editor.suggest.insertMode", "Controls whether words are overwritten when accepting completions. Note that this depends on extensions opting into this feature.", Enum(&[
            ("insert", "Insert suggestion without overwriting text right of the cursor."),
            ("replace", "Insert suggestion and overwrite text right of the cursor."),
        ])),
        spec("Text Editor/Suggestions", "editor.suggestSelection", "Controls how suggestions are pre-selected when showing the suggest list.", Enum(&[
            ("first", "Always select the first suggestion."),
            ("recentlyUsed", "Select recent suggestions unless further typing selects one, e.g. `console.| -> console.log` because `log` has been completed recently."),
            ("recentlyUsedByPrefix", "Select suggestions based on previous prefixes that have completed those suggestions, e.g. `co -> console` and `con -> const`."),
        ])),
        spec("Text Editor/Suggestions", "editor.acceptSuggestionOnCommitCharacter", "Controls whether suggestions should be accepted on commit characters. For example, in JavaScript, the semi-colon (`;`) can be a commit character that accepts a suggestion and types that character.", Bool),
        spec("Text Editor/Suggestions", "editor.wordBasedSuggestions", "Controls whether completions should be computed based on words in the document and from which documents they are computed.", Enum(&[
            ("off", "Turn off Word Based Suggestions."),
            ("currentDocument", "Only suggest words from the active document."),
            ("matchingDocuments", "Suggest words from all open documents of the same language."),
            ("allDocuments", "Suggest words from all open documents."),
        ])),
        spec("Text Editor/Files", "files.autoSave", "Controls auto save of editors that have unsaved changes.", Enum(&[
            ("off", "An editor with changes is never automatically saved."),
            ("afterDelay", "An editor with changes is automatically saved after the configured `files.autoSaveDelay`."),
            ("onFocusChange", "An editor with changes is automatically saved when the editor loses focus."),
            ("onWindowChange", "An editor with changes is automatically saved when the window loses focus."),
        ])),
        spec("Features/Explorer", "explorer.autoReveal", "Controls whether the Explorer should automatically reveal and select files when opening them.", Bool),
        spec("Features/Explorer", "explorer.confirmDragAndDrop", "Controls whether the Explorer should ask for confirmation to move files and folders via drag and drop.", Bool),
        spec("Features/Explorer", "explorer.excludeGitIgnore", "Controls whether entries in .gitignore should be parsed and excluded from the Explorer.", Bool),
        spec("Text Editor/Files", "editorconfig.enable", "Apply the project's `.editorconfig` (indentation, end of line, final newline, trailing whitespace). Values from `.editorconfig` take precedence over these settings.", Bool),
        spec("Text Editor/Files", "files.associations", "Configure glob patterns of file associations to languages (for example `\"*.extension\": \"html\"`). Patterns will match on the absolute path of a file if they contain a path separator and will match on the name of the file otherwise. These have precedence over the default associations of the languages installed.", Json),
        spec("Text Editor/Files", "files.autoSaveDelay", "Controls the delay in milliseconds after which an editor with unsaved changes is saved automatically. Only applies when `files.autoSave` is set to `afterDelay`.", int(0., 600000.)),
        spec("Text Editor/Files", "files.exclude", "Configure glob patterns for excluding files and folders. For example, the File Explorer decides which files and folders to show or hide based on this setting.", Json),
        spec("Text Editor/Files", "files.eol", "The default end of line character.", Enum(&[
            ("\n", "LF"),
            ("\r\n", "CRLF"),
            ("auto", "Uses operating system specific end of line character."),
        ])),
        spec("Text Editor/Files", "files.trimTrailingWhitespace", "When enabled, will trim trailing whitespace when saving a file.", Bool),
        spec("Text Editor/Files", "files.insertFinalNewline", "When enabled, insert a final new line at the end of the file when saving it.", Bool),
        spec("Text Editor/Files", "files.trimFinalNewlines", "When enabled, will trim all new lines after the final new line at the end of the file when saving it.", Bool),
        // ---- Workbench ----
        spec("Workbench/Appearance", "workbench.colorTheme", "Specifies the color theme used in the workbench.", Theme),
        spec("Workbench/Appearance", "workbench.iconTheme", "Specifies the file icon theme used in the workbench.", Enum(&[
            ("material-icon-theme", "Material Icon Theme (built-in)."),
            ("minimal", "Simple monochrome file icons."),
        ])),
        spec("Workbench/Appearance", "workbench.activityBar.location", "Controls the location of the Activity Bar relative to the Primary and Secondary Side Bars.", Enum(&[
            ("default", "Show the Activity Bar on the side of the Primary Side Bar."),
            ("hidden", "Hide the Activity Bar."),
        ])),
        spec("Workbench/Appearance", "tubruk.activityBar.order", "Order of the Activity Bar icons: `explorer`, `search`, `scm`, `debug`, `extensions`, `sessions:claude`, `sessions:codex`, `sessions:gemini`. Drag the icons to change it.", Json),
        spec("Workbench/Appearance", "tubruk.activityBar.hidden", "Activity Bar icons that are hidden. Right-click the Activity Bar to hide or show icons.", Json),
        spec("Workbench/Appearance", "workbench.sideBar.location", "Controls the location of the Primary Side Bar and Activity Bar. They can either show on the left or right of the workbench. The Secondary Side Bar will show on the opposite side.", Enum(&[
            ("left", ""),
            ("right", ""),
        ])),
        spec("Workbench/Appearance", "workbench.sideBar.fontSize", "Controls the font size in pixels of the Side Bar (Explorer, Search, Source Control, ...).", num(8., 32.)),
        spec("Workbench/Appearance", "workbench.sideBar.iconSize", "Controls the size in pixels of file and folder icons in the Side Bar.", num(8., 40.)),
        spec("Workbench/Appearance", "workbench.statusBar.visible", "Controls the visibility of the status bar at the bottom of the workbench.", Bool),
        spec("Workbench/Appearance", "workbench.tree.indent", "Controls tree indentation in pixels.", int(4., 40.)),
        spec("Workbench/Appearance", "workbench.tree.renderIndentGuides", "Controls whether the tree should render indent guides.", Enum(&[("none", ""), ("onHover", ""), ("always", "")])),
        spec("Workbench/Appearance", "workbench.reduceMotion", "Controls whether the workbench should render with fewer animations.", Enum(&[
            ("on", "Always render with reduced motion."),
            ("off", "Do not render with reduced motion"),
            ("auto", "Render with reduced motion based on OS configuration."),
        ])),
        spec("Workbench/Local History", "workbench.localHistory.enabled", "Controls whether local file history is enabled. When enabled, the file contents of an editor that is saved will be stored to a backup location to be able to restore or review the contents later.", Bool),
        spec("Workbench/Local History", "workbench.localHistory.maxFileEntries", "Controls the maximum number of local file history entries per file. When the number of local file history entries exceeds this number for a file, the oldest entries will be discarded.", int(0., 10000.)),
        spec("Workbench/Breadcrumbs", "breadcrumbs.enabled", "Enable/disable navigation breadcrumbs.", Bool),
        // ---- Window ----
        spec("Window", "window.zoomLevel", "Adjust the default zoom level for all windows. Each increment above `0` (e.g. `1`) or below (e.g. `-1`) represents zooming `20%` larger or smaller. You can also enter decimals to adjust the zoom level with a finer granularity.", num(-8., 8.)),
        spec("Window", "window.commandCenter", "Show command launcher together with the window title.", Bool),
        spec("Window", "tubruk.pets.enabled", "Show pets that roam around the window: drag and throw them, and they react to typing, new errors, and saves.", Bool),
        spec("Window", "tubruk.pets.list", "The pets that roam around the window. Hover a pet to see its name.", Pets),
        spec("Window", "tubruk.media.enabled", "Show the song playing in another app (Spotify, a browser, ...) in the status bar, with play/pause, next, previous, and seek controls.", Bool),
        spec("Window", "tubruk.media.palette", "The color palette of the Now Playing card.", Enum(MEDIA_PALETTES)),
        // ---- Features ----
        spec("Features/Terminal", default_profile_key(), "The default terminal profile.", TerminalProfile),
        spec("Features/Terminal", "terminal.integrated.fontFamily", "Controls the font family of the terminal. Defaults to `editor.fontFamily`'s value.", Font),
        spec("Features/Terminal", "terminal.integrated.fontSize", "Controls the font size in pixels of the terminal.", num(6., 100.)),
        spec("Features/Terminal", "terminal.integrated.lineHeight", "Controls the line height of the terminal. This number is multiplied by the terminal font size to get the actual line-height in pixels.", num(1., 3.)),
        spec("Features/Terminal", "terminal.integrated.cursorStyle", "Controls the style of terminal cursor when the terminal is focused.", Enum(&[("block", ""), ("line", ""), ("underline", "")])),
        spec("Features/Terminal", "terminal.integrated.fontLigatures.enabled", "Controls whether font ligatures are enabled in the terminal.", Bool),
        spec("Features/Terminal", "terminal.integrated.scrollback", "Controls the maximum number of lines the terminal keeps in its buffer.", int(0., 1_000_000.)),
        spec("Text Editor/Diff Editor", "diffEditor.renderSideBySide", "Controls whether the diff editor shows the diff side by side or inline.", Bool),
        spec("Features/SCM", "scm.defaultViewMode", "Controls the default Source Control repository view mode.", Enum(&[
            ("tree", "Show the repository changes as a tree."),
            ("list", "Show the repository changes as a list."),
        ])),
        spec("Features/SCM", "scm.diffDecorations", "Controls diff decorations in the editor.", Enum(&[
            ("all", "Show the diff decorations in all available locations."),
            ("gutter", "Show the diff decorations only in the editor gutter."),
            ("overview", "Show the diff decorations only in the overview ruler."),
            ("minimap", "Show the diff decorations only in the minimap."),
            ("none", "Do not show the diff decorations."),
        ])),
        spec("Features/Debug", "debug.console.fontFamily", "Controls the font family in the debug console.", Font),
        spec("Features/Debug", "debug.console.fontSize", "Controls the font size in pixels in the debug console.", num(6., 100.)),
        spec("Features/Debug", "debug.adapters", "Debug adapters per launch configuration `type`: command, args, and transport (`stdio` or `tcp`). Entries for a built-in type override its fields.", Json),
        // ---- Extensions ----
        spec("Extensions/Git", "git.blame.editorDecoration.enabled", "Controls whether to show blame information in the editor using editor decorations.", Bool),
        spec("Extensions/Git", "git.blame.editorDecoration.template", "Template for the blame information editor decoration. Supported variables: hash, hashShort, subject, authorName, authorEmail, authorDate, authorDateAgo.", Text),
        spec("Extensions/Git", "git.blame.statusBarItem.enabled", "Controls whether to show blame information in the status bar.", Bool),
        spec("Extensions/Git", "git.blame.statusBarItem.template", "Template for the blame information status bar item. Supported variables: hash, hashShort, subject, authorName, authorEmail, authorDate, authorDateAgo.", Text),
        spec("Extensions/Git", "git.optimisticUpdate", "Controls whether to optimistically update the state of the Source Control view after running git commands.", Bool),
        spec("Extensions/Git", "git.statusLimit", "Controls how to limit the number of changes that can be parsed from Git status command.", int(0., 1_000_000.)),
        spec("Extensions/Git", "git.confirmSync", "Confirm before synchronizing Git repositories.", Bool),
        spec("Extensions/Git", "git.allowNoVerifyCommit", "Controls whether commits without running pre-commit and commit-msg hooks are allowed.", Bool),
        spec("Extensions/Git", "git.enableSmartCommit", "Commit all changes when there are no staged changes.", Bool),
        spec("Extensions/Git", "git.inputValidation", "Controls whether to show commit message input validation diagnostics.", Bool),
        spec("Extensions/Git", "git.inputValidationLength", "Controls the commit message length threshold for showing a warning.", int(0., 500.)),
        spec("Extensions/Git", "git.inputValidationSubjectLength", "Controls the commit message subject length threshold for showing a warning.", int(0., 500.)),
        spec("Extensions/Git", "git.untrackedChanges", "Controls how untracked changes behave.", Enum(&[
            ("mixed", "All changes, tracked and untracked, appear together and behave equally."),
            ("separate", "Untracked changes appear separately in the Source Control view."),
            ("hidden", "Untracked changes are hidden and excluded from several actions."),
        ])),
        spec("Extensions/Git", "git.repositoryScanMaxDepth", "Controls the depth used when scanning workspace folders for Git repositories.", int(0., 10.)),
        spec("Extensions/Language Servers", "lsp.servers", "Language servers by name: command, args, and file extensions. Entries named after a built-in server override its fields; an empty command disables it. `\"additional\": true` runs the server next to the file's main server.", Json),
        spec("Extensions/Claude Code", "claudeCode.preferredLocation", "Where Claude Code opens.", Enum(&[
            ("panel", "Open Claude Code as an editor tab."),
            ("sidebar", "Open Claude Code in the secondary side bar."),
        ])),
        spec("Extensions/Claude Code", "claudeCode.allowDangerouslySkipPermissions", "Allow the Bypass permissions mode, in which Claude can run dangerous commands without asking. Use it only in a sandbox with no internet access. Applies to conversations started or opened from now on.", Bool),
        spec("Features/Chat", "chat.fontFamily", "Controls the font family of messages in the Claude Code, Codex, and Gemini tabs. `default` uses the UI font.", Font),
        spec("Features/Chat", "chat.fontSize", "Controls the font size in pixels of messages in the Claude Code, Codex, and Gemini tabs. Labels and badges scale along.", num(8., 32.)),
        spec("Features/Chat", "chat.editor.fontFamily", "Controls the font family of code blocks, diffs, and shell output in the Claude Code, Codex, and Gemini tabs. `default` uses `editor.fontFamily`.", Font),
        spec("Features/Chat", "chat.editor.fontSize", "Controls the font size in pixels of code blocks, diffs, and shell output in the Claude Code, Codex, and Gemini tabs.", num(6., 32.)),
        spec("Extensions/Claude Code", "tubruk.claudeCode.mascot", "Show a small mascot that walks along the top of the Claude Code input: it wanders while the input is focused, runs while Claude is working, and sleeps when you leave.", Bool),
        spec("Extensions/Codex", "tubruk.codex.mascot", "Show a small mascot that walks along the top of the Codex input: it wanders while the input is focused, runs while Codex is working, and sleeps when you leave.", Bool),
        spec("Extensions/Codex", "codex.preferredLocation", "Where Codex opens.", Enum(&[
            ("panel", "Open Codex as an editor tab."),
            ("sidebar", "Open Codex in the secondary side bar."),
        ])),
        spec("Extensions/Gemini", "tubruk.gemini.mascot", "Show a small mascot that walks along the top of the Gemini input: it wanders while the input is focused, runs while Gemini is working, and sleeps when you leave.", Bool),
        spec("Extensions/Gemini", "gemini.preferredLocation", "Where Gemini opens.", Enum(&[
            ("panel", "Open Gemini as an editor tab."),
            ("sidebar", "Open Gemini in the secondary side bar."),
        ])),
    ]
}

impl Settings {
    /// Keys unknown to the editor as a nested tree (`"a.b": 1` → `{"a": {"b": 1}}`,
    /// already-nested objects are merged), the shape read by language servers via
    /// `workspace/configuration` and `workspace/didChangeConfiguration`.
    pub fn language_server_settings(&self) -> serde_json::Value {
        let mut tree = serde_json::Value::Object(serde_json::Map::new());
        for (key, value) in &self.other {
            let mut node = &mut tree;
            for part in key.split('.') {
                if !node.is_object() {
                    *node = serde_json::Value::Object(serde_json::Map::new());
                }
                node = node.as_object_mut().expect("just made an object").entry(part).or_insert(serde_json::Value::Null);
            }
            merge_json(node, value.clone());
        }
        tree
    }

    /// Effective settings for a document in language `language` (VS Code id: `markdown`, `rust`, ...):
    /// these settings overridden by that language's defaults (`LANGUAGE_DEFAULTS`), then the user's
    /// `"[language]"` block (also combined `"[a][b]"`). Like VS Code, both win over the user's global
    /// keys, and object values are merged per key. Values of the wrong type are ignored.
    pub fn for_language(&self, language: &str) -> Settings {
        let defaults = LANGUAGE_DEFAULTS.iter().filter(|(id, _)| *id == language).map(|(_, json)| {
            serde_json::from_str::<serde_json::Value>(json).expect("LANGUAGE_DEFAULTS contains valid JSON")
        });
        let user = self.other.iter().filter(|(key, _)| language_ids(key).is_some_and(|mut ids| ids.any(|id| id == language))).map(|(_, v)| v.clone());
        let mut overrides = serde_json::Map::new();
        for block in defaults.chain(user) {
            for (key, value) in block.as_object().into_iter().flatten().filter(|(key, _)| language_overridable(key)) {
                merge_json(overrides.entry(key.clone()).or_insert(serde_json::Value::Null), value.clone());
            }
        }
        if overrides.is_empty() {
            return self.clone();
        }
        let mut all = serde_json::to_value(self).expect("settings can always be encoded");
        for (key, value) in overrides {
            let mut next = all.clone();
            let slot = next.as_object_mut().expect("settings are encoded as an object").entry(key).or_insert(serde_json::Value::Null);
            merge_json(slot, value);
            if serde_json::from_value::<Settings>(next.clone()).is_ok() {
                all = next;
            }
        }
        serde_json::from_value(all).expect("every override was checked to be readable")
    }

    /// The value of `key` as JSON (`Null` for unset options or unknown keys).
    pub fn value(&self, key: &str) -> serde_json::Value {
        let mut all = serde_json::to_value(self).expect("settings can always be encoded");
        all.get_mut(key).map(serde_json::Value::take).unwrap_or_default()
    }

    /// Whether inlay hints are shown (`editor.inlayHints.enabled`).
    pub fn inlay_hints_enabled(&self) -> bool {
        matches!(self.inlay_hints.as_str(), "on" | "onUnlessPressed")
    }

    /// Semantic coloring is on: `true`/`false` as is, anything else (`"configuredByTheme"`,
    /// the VS Code default) follows `theme` (the theme's `semanticHighlighting` flag).
    pub fn semantic_highlighting_enabled(&self, theme: bool) -> bool {
        match &self.semantic_highlighting {
            serde_json::Value::Bool(b) => *b,
            v if v == "true" => true,
            v if v == "false" => false,
            _ => theme,
        }
    }

    /// Default terminal profile for this OS (`terminal.integrated.defaultProfile.<os>`).
    pub fn default_terminal_profile(&self) -> Option<&str> {
        match platform::SETTINGS_OS {
            "windows" => &self.default_profile_windows,
            "osx" => &self.default_profile_osx,
            _ => &self.default_profile_linux,
        }
        .as_deref()
    }

    pub fn set_default_terminal_profile(&mut self, name: &str) {
        let slot = match platform::SETTINGS_OS {
            "windows" => &mut self.default_profile_windows,
            "osx" => &mut self.default_profile_osx,
            _ => &mut self.default_profile_linux,
        };
        *slot = Some(name.to_string());
    }

    /// The first font name from a CSS-style list (`"Cascadia Code, 'Courier New', monospace"`).
    pub fn primary_font(&self) -> &str {
        first_font(&self.font_family)
    }

    /// The first font from `list`, or the editor font if empty (or `"default"`).
    fn font_or_editor<'a>(&'a self, list: &'a str) -> &'a str {
        match first_font(list) {
            "" | "default" => self.primary_font(),
            font => font,
        }
    }

    /// Terminal font: `terminal.integrated.fontFamily`, or the editor font if empty.
    pub fn terminal_font(&self) -> &str {
        self.font_or_editor(&self.terminal_font_family)
    }

    /// Code lens font (`editor.codeLensFontFamily`).
    pub fn code_lens_font(&self) -> &str {
        self.font_or_editor(&self.code_lens_font_family)
    }

    /// Code lens size (`editor.codeLensFontSize`); 0 = 90% of the editor font size.
    pub fn code_lens_font_size(&self) -> f32 {
        if self.code_lens_font_size > 0. { self.code_lens_font_size } else { self.font_size * 0.9 }
    }

    /// (text size, icon size, row height) of the side bar, clamped to the limits in the Settings dialog.
    /// Defaults 13/15 → row 24; rows grow if the text or icons are larger.
    pub fn sidebar_metrics(&self) -> (f32, f32, f32) {
        let font = self.sidebar_font_size.clamp(8., 32.);
        let icon = self.sidebar_icon_size.clamp(8., 40.);
        (font, icon, (font + 11.).max(icon + 9.).round())
    }

    /// Primary side bar on the right (`workbench.sideBar.location`).
    pub fn sidebar_right(&self) -> bool {
        self.sidebar_location == "right"
    }

    /// Inlay hint font (`editor.inlayHints.fontFamily`).
    pub fn inlay_hints_font(&self) -> &str {
        self.font_or_editor(&self.inlay_hints_font_family)
    }

    /// Inlay hint size (`editor.inlayHints.fontSize`), VS Code's rule: below 5 or
    /// above the editor font size counts as the editor font size.
    pub fn inlay_hints_font_size(&self) -> f32 {
        match self.inlay_hints_font_size {
            s if s < 5. || s > self.font_size => self.font_size,
            s => s,
        }
    }

    /// Agent tab message font (`chat.fontFamily`); `None` = the UI font.
    pub fn chat_font(&self) -> Option<&str> {
        Some(first_font(&self.chat_font_family)).filter(|f| !matches!(*f, "" | "default"))
    }

    /// Code font in the agent tab (`chat.editor.fontFamily`).
    pub fn chat_code_font(&self) -> &str {
        self.font_or_editor(&self.chat_editor_font_family)
    }

    /// Debug Console font (`debug.console.fontFamily`).
    pub fn debug_console_font(&self) -> &str {
        self.font_or_editor(&self.debug_console_font_family)
    }

    /// Editor line height in pixels (`editor.lineHeight`, VS Code's rule).
    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            h if h <= 0. => (self.font_size * 1.5).round(),
            h if h < 8. => (self.font_size * h).round(),
            h => h.round(),
        }
    }

    /// Editor font weight as a CSS number (400 = normal, 700 = bold).
    /// OpenType features of the editor font from `editor.fontLigatures`: (tag, value).
    pub fn font_features(&self) -> Vec<(String, u32)> {
        match &self.font_ligatures {
            serde_json::Value::String(css) => parse_font_features(css),
            serde_json::Value::Bool(true) => Vec::new(),
            // `false` (VS Code default): ligatures turned off.
            _ => ligatures_off(),
        }
    }

    /// OpenType features of the terminal font (`terminal.integrated.fontLigatures.enabled`).
    pub fn terminal_font_features(&self) -> Vec<(String, u32)> {
        if self.terminal_ligatures { Vec::new() } else { ligatures_off() }
    }

    pub fn font_weight(&self) -> f32 {
        match self.font_weight.trim() {
            "bold" => 700.,
            w => w.parse::<f32>().ok().filter(|w| (1. ..=1000.).contains(w)).unwrap_or(400.),
        }
    }

    /// Column of each ruler in `editor.rulers` (a number or `{ "column": n }`).
    // ponytail: per-ruler `color` is ignored, all rulers use `editorRuler.foreground`.
    pub fn ruler_columns(&self) -> Vec<usize> {
        self.rulers.iter().filter_map(|r| r.as_u64().or_else(|| r["column"].as_u64())).map(|c| c as usize).collect()
    }

    /// Active `files.exclude` patterns (set to `true`).
    pub fn excluded_globs(&self) -> Vec<String> {
        self.files_exclude.iter().filter(|(_, on)| on.as_bool() == Some(true)).map(|(glob, _)| glob.clone()).collect()
    }

    /// Automatic completion while typing a word in plain code (`editor.quickSuggestions`, the
    /// `other` part; comments and strings are not distinguished yet).
    pub fn quick_suggestions(&self) -> bool {
        match &self.quick_suggestions {
            serde_json::Value::Bool(on) => *on,
            v => !matches!(&v["other"], serde_json::Value::Bool(false)) && v["other"] != "off",
        }
    }

    /// Language server for files with extension `ext` (or named `ext`, e.g. `dockerfile`).
    /// Order: all user entries, then extension contributions (whose names the user doesn't use),
    /// then built-in servers. An entry with the same name as a built-in server fills its empty fields
    /// from that built-in server.
    pub fn language_server_for(&self, ext: &str) -> Option<ServerCommand> {
        self.language_servers_for(ext).into_iter().find(|s| !s.additional)
    }

    /// All servers for files with extension (or named) `ext`: the main server first, then matching
    /// additional servers (`additional`), ordered like `language_server_for`. Project requirements
    /// (`activation`) are not checked yet.
    pub fn language_servers_for(&self, ext: &str) -> Vec<ServerCommand> {
        let user = self.lsp_servers.iter().map(|(name, s)| (name.as_str(), s.clone()));
        let from_extensions = self
            .extension_lsp_servers
            .iter()
            .filter(|(name, _)| !self.lsp_servers.contains_key(*name))
            .map(|(name, s)| (name.as_str(), s.clone()));
        let defaults = DEFAULT_SERVERS
            .iter()
            .filter(|(name, ..)| !self.lsp_servers.contains_key(*name) && !self.extension_lsp_servers.contains_key(*name))
            .map(|(name, ..)| (*name, LanguageServer::default()));
        let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let matching = user.chain(from_extensions).chain(defaults).filter_map(|(name, s)| {
            let builtin = DEFAULT_SERVERS.iter().find(|(n, ..)| *n == name);
            let extra = ADDITIONAL.iter().find(|(n, ..)| *n == name);
            let extensions = s.extensions.or_else(|| builtin.map(|b| strings(b.3)))?;
            let command = s.command.or_else(|| builtin.map(|b| b.1.to_string()))?;
            let own = extensions.iter().any(|e| e.eq_ignore_ascii_case(ext));
            // Extra extensions of the main server (the Vue plugin in the TypeScript server).
            let extra_ext = extra.filter(|(_, exts, _)| exts.iter().any(|e| e.eq_ignore_ascii_case(ext)));
            if command.is_empty() || (!own && extra_ext.is_none()) {
                return None;
            }
            let (additional, activation) = match (own, extra) {
                (true, Some((_, [], activation))) => (true, *activation),
                (true, _) => (false, ACTIVATION.iter().find(|(n, _)| *n == name).map(|(_, a)| *a).unwrap_or_default()),
                (false, _) => (true, extra_ext.map(|(.., a)| *a).unwrap_or_default()),
            };
            let additional = s.additional.unwrap_or(additional);
            let args = s.args.or_else(|| builtin.map(|b| strings(b.2))).unwrap_or_default();
            let initialization_options = s.initialization_options.unwrap_or_default();
            let replaces = REPLACES.iter().find(|(n, _)| *n == name).map(|(_, r)| *r);
            let toolchain = TOOLCHAINS.iter().find(|(n, _)| *n == name).map(|(_, t)| *t);
            Some(ServerCommand { name: name.to_string(), command, args, initialization_options, additional, activation, replaces, toolchain })
        });
        let (additional, primary): (Vec<_>, Vec<_>) = matching.partition(|s| s.additional);
        primary.into_iter().take(1).chain(additional).collect()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Keybinding {
    /// VS Code format: `ctrl+shift+s`, chords separated by spaces: `ctrl+k ctrl+s`.
    pub key: String,
    pub command: String,
    #[serde(default)]
    pub when: Option<String>,
}

impl Keybinding {
    /// Convert to GPUI keystroke format (`ctrl-shift-s`).
    pub fn gpui_keystrokes(&self) -> String {
        self.key.to_lowercase().replace('+', "-")
    }
}

/// The first font name from a CSS-style list (`"Cascadia Code, 'Courier New', monospace"`).
pub fn first_font(list: &str) -> &str {
    list.split(',').next().unwrap_or("").trim().trim_matches(['\'', '"'])
}

/// Turn off ligatures like VS Code (`"liga" off, "calt" off`).
fn ligatures_off() -> Vec<(String, u32)> {
    vec![("liga".into(), 0), ("calt".into(), 0)]
}

/// CSS `font-feature-settings` value (`"'ss01', 'calt' off, 'cv01' 2"`) → (tag, value). No
/// value = 1, `on` = 1, `off` = 0; tags that aren't 4 characters are ignored.
fn parse_font_features(css: &str) -> Vec<(String, u32)> {
    css.split(',')
        .filter_map(|item| {
            let item = item.trim();
            let quote = item.chars().next().filter(|c| *c == '\'' || *c == '"')?;
            let rest = &item[1..];
            let end = rest.find(quote)?;
            let tag = &rest[..end];
            let value = match rest[end + 1..].trim() {
                "" | "on" => 1,
                "off" => 0,
                n => n.parse().ok()?,
            };
            (tag.len() == 4 && tag.is_ascii()).then(|| (tag.to_string(), value))
        })
        .collect()
}

/// VS Code per-language defaults (`configurationDefaults` of its built-in extensions: markdown-basics,
/// yaml, make) for options Tubruk knows. See `Settings::for_language`.
const LANGUAGE_DEFAULTS: &[(&str, &str)] = &[
    ("markdown", r#"{"editor.wordWrap": "on", "editor.quickSuggestions": {"comments": "off", "strings": "off", "other": "off"}}"#),
    ("yaml", r#"{"editor.insertSpaces": true, "editor.tabSize": 2}"#),
    ("dockercompose", r#"{"editor.insertSpaces": true, "editor.tabSize": 2}"#),
    ("makefile", r#"{"editor.insertSpaces": false}"#),
];

/// Keys that may be overridden per language, like VS Code's `language-overridable` scope: the
/// `editor.*`/`diffEditor.*` options and content-dependent file options (`files.eol`, trim, ...). Keys
/// unknown to Tubruk (belonging to a language server/extension) are always allowed. Other options (theme, layout,
/// terminal) are ignored in a `"[language]"` block, like VS Code.
pub fn language_overridable(key: &str) -> bool {
    const FILES: &[&str] = &["files.eol", "files.trimTrailingWhitespace", "files.insertFinalNewline", "files.trimFinalNewlines", "files.encoding", "files.autoGuessEncoding"];
    key.starts_with("editor.") || key.starts_with("diffEditor.") || FILES.contains(&key) || !known_key(key)
}

/// `key` is a `Settings` field (not going into `other`).
fn known_key(key: &str) -> bool {
    static KEYS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        let all = serde_json::to_value(Settings { other: serde_json::Map::new(), ..Settings::default() }).expect("settings can always be encoded");
        all.as_object().expect("object").keys().cloned().collect()
    });
    keys.iter().any(|k| k == key)
}

/// Language ids from an override key `"[a]"` or `"[a][b]"`; `None` if `key` is not a language override.
pub fn language_ids(key: &str) -> Option<impl Iterator<Item = &str>> {
    let inner = key.strip_prefix('[')?.strip_suffix(']')?;
    let ids = inner.split("][");
    ids.clone().all(|id| !id.is_empty() && !id.contains(['[', ']'])).then(|| ids.map(str::trim))
}

/// Layer `value` on top of `into`: objects merged per key (nested), other values replaced.
fn merge_json(into: &mut serde_json::Value, value: serde_json::Value) {
    match (into, value) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (k, v) in b {
                merge_json(a.entry(k).or_insert(serde_json::Value::Null), v);
            }
        }
        (into, value) => *into = value,
    }
}

/// Read a JSONC file; a missing file yields the default value.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_jsonc(&text).with_context(|| format!("failed to read {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("failed to open {}", path.display())),
    }
}

/// Parse JSONC text. A leading UTF-8 BOM (saved by some Windows editors) is ignored.
pub fn parse_jsonc<T: DeserializeOwned>(text: &str) -> Result<T> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    Ok(serde_json::from_str(&strip_jsonc(text))?)
}

/// JSONC text with `key` set to `value`: the old value (of any kind) is replaced in place
/// (comments and other formatting stay intact), or a new key is inserted at the start of the outermost object. Only
/// keys of the outermost object are matched (not the same key inside a `"[language]"` block).
// ponytail: a byte scanner, not a full JSONC parser; enough for a valid settings.json.
pub fn set_value(text: &str, key: &str, value: &serde_json::Value) -> String {
    set_raw(text, key, &serde_json::to_string(value).expect("a JSON value can always be encoded"))
}

/// [`set_value`] with a value that is already JSON text.
fn set_raw(text: &str, key: &str, encoded: &str) -> String {
    let root = root_object(text);
    if let Some((_, range)) = root.and_then(|open| find_entry_in(text, open, key)) {
        return format!("{}{encoded}{}", &text[..range.start], &text[range.end..]);
    }
    let entry = format!("\n    {}: {encoded},", serde_json::to_string(key).expect("key"));
    match root {
        Some(i) => format!("{}{entry}{}", &text[..=i], &text[i + 1..]),
        None => format!("{{{entry}\n}}\n"),
    }
}

/// Like [`set_value`], but in the `"[language]"` block (created if missing): overrides
/// `key` for that language, like VS Code's Settings with the `@lang:` filter.
pub fn set_language_value(text: &str, language: &str, key: &str, value: &serde_json::Value) -> String {
    let encoded = serde_json::to_string(value).expect("a JSON value can always be encoded");
    let block_key = format!("[{language}]");
    let block = root_object(text).and_then(|open| find_entry_in(text, open, &block_key)).filter(|(_, r)| text.as_bytes()[r.start] == b'{');
    let Some((_, block)) = block else {
        // New block: replace a non-object `"[language]"` value, or insert at the start.
        let block = format!("{{\n        {}: {encoded}\n    }}", serde_json::to_string(key).expect("key"));
        return set_raw(text, &block_key, &block);
    };
    if let Some((_, range)) = find_entry_in(text, block.start, key) {
        return format!("{}{encoded}{}", &text[..range.start], &text[range.end..]);
    }
    let entry = format!("\n        {}: {encoded},", serde_json::to_string(key).expect("key"));
    format!("{}{entry}{}", &text[..=block.start], &text[block.start + 1..])
}

/// Remove the `key` override from the `"[language]"` block; a block that becomes empty is removed too.
pub fn remove_language_value(text: &str, language: &str, key: &str) -> String {
    let block_key = format!("[{language}]");
    let block = |text: &str| root_object(text).and_then(|open| find_entry_in(text, open, &block_key)).filter(|(_, r)| text.as_bytes()[r.start] == b'{');
    let Some((_, range)) = block(text) else { return text.to_string() };
    let Some(entry) = find_entry_in(text, range.start, key) else { return text.to_string() };
    let text = remove_entry(text, entry);
    match block(&text) {
        Some(entry) if text[entry.1.start + 1..entry.1.end - 1].trim().is_empty() => remove_entry(&text, entry),
        _ => text,
    }
}

/// Byte of the `{` opening the outermost object.
fn root_object(text: &str) -> Option<usize> {
    code_positions(text).find(|&i| text.as_bytes()[i] == b'{')
}

/// Byte positions outside strings and comments, plus the start of each string literal.
fn code_positions(text: &str) -> impl Iterator<Item = usize> + '_ {
    let b = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            let at = i;
            match (b[i], b.get(i + 1)) {
                (b'/', Some(b'/')) => i = text[i..].find('\n').map_or(b.len(), |n| i + n),
                (b'/', Some(b'*')) => i = text[i + 2..].find("*/").map_or(b.len(), |n| i + n + 4),
                (b'"', _) => {
                    i = string_end(b, i);
                    return Some(at);
                }
                _ => {
                    i += 1;
                    return Some(at);
                }
            }
        }
        None
    })
}

/// Index right after the closing quote of the string literal starting at `start`.
fn string_end(b: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// Like [`set_value`], for string values.
pub fn set_string(text: &str, key: &str, value: &str) -> String {
    set_value(text, key, &value.into())
}

/// Like [`set_value`], for string arrays (e.g. `extensions.disabled`). The old array is replaced
/// whole, including comments inside it.
pub fn set_string_list(text: &str, key: &str, values: &[String]) -> String {
    set_value(text, key, &values.into())
}

/// Remove the outermost object's `"key": ...` entry along with its separating comma, like VS Code's
/// "Reset Setting". Lines that become empty are dropped; comments and other contents stay intact. Without that key,
/// the text is returned as is.
pub fn remove_value(text: &str, key: &str) -> String {
    match root_object(text).and_then(|open| find_entry_in(text, open, key)) {
        Some(entry) => remove_entry(text, entry),
        None => text.to_string(),
    }
}

/// Drop an entry (start of the key literal, value range) along with its separating comma (see [`remove_value`]).
fn remove_entry(text: &str, (key_start, value): (usize, std::ops::Range<usize>)) -> String {
    let b = text.as_bytes();
    let skip_blank = |mut i: usize| {
        while b.get(i).is_some_and(|c| *c == b' ' || *c == b'\t') {
            i += 1;
        }
        i
    };
    let (mut start, mut end) = (key_start, value.end);
    let after = skip_blank(end);
    if b.get(after) == Some(&b',') {
        end = after + 1;
    } else {
        // Last entry: the preceding comma is dropped.
        let mut j = key_start;
        while j > 0 && b[j - 1].is_ascii_whitespace() {
            j -= 1;
        }
        if j > 0 && b[j - 1] == b',' {
            start = j - 1;
        }
    }
    let line_start = text[..start].rfind('\n').map_or(0, |n| n + 1);
    let rest = skip_blank(end);
    let newline = match (b.get(rest), b.get(rest + 1)) {
        (Some(b'\n'), _) => Some(rest + 1),
        (Some(b'\r'), Some(b'\n')) => Some(rest + 2),
        _ => None,
    };
    if let Some(line_end) = newline.filter(|_| text[line_start..start].trim().is_empty()) {
        (start, end) = (line_start, line_end);
    }
    format!("{}{}", &text[..start], &text[end..])
}

/// Start of the key literal `"key"` and its value range, for an entry directly inside the object
/// opened by `{` at byte `open` (not in a nested object; not inside a comment). Value range:
/// a whole string, an array/object up to its matching close (skipping strings and comments), or
/// a number/`true`/`null` literal.
fn find_entry_in(text: &str, open: usize, key: &str) -> Option<(usize, std::ops::Range<usize>)> {
    let b = text.as_bytes();
    let skip_ws = |mut i: usize| {
        while b.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let mut depth = 0usize;
    let (key_start, start) = code_positions(&text[open..]).map(|i| open + i).find_map(|i| {
        match b[i] {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.saturating_sub(1),
            b'"' if depth == 1 => {
                let end = string_end(b, i);
                if text.get(i + 1..end - 1) == Some(key) {
                    let colon = skip_ws(end);
                    let value = skip_ws(colon + 1);
                    if b.get(colon) == Some(&b':') && b.get(value).is_some_and(|c| !b",}]/".contains(c)) {
                        return Some(Some((i, value)));
                    }
                }
            }
            _ => {}
        }
        // Object `open` is already closed: the key is absent.
        (depth == 0).then_some(None)
    })??;
    let close = match b[start] {
        b'"' => string_end(b, start),
        b'[' | b'{' => {
            let mut depth = 0usize;
            let close = code_positions(&text[start..]).map(|i| start + i).find(|&i| {
                match b[i] {
                    b'[' | b'{' => depth += 1,
                    b']' | b'}' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })?;
            close + 1
        }
        _ => start + b[start..].iter().position(|c| c.is_ascii_whitespace() || b",}]/".contains(c)).unwrap_or(b.len() - start),
    };
    Some((key_start, start..close))
}

/// Strip `//` and `/* */` comments and trailing commas, without touching string contents.
fn strip_jsonc(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.next_if(|c| *c != '\n').is_some() {}
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            ']' | '}' => {
                let trimmed = out.trim_end().len();
                if out[..trimmed].ends_with(',') {
                    out.truncate(trimmed - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn toolchains_belong_to_builtin_servers_and_have_hints() {
        for (name, toolchain) in TOOLCHAINS {
            assert!(DEFAULT_SERVERS.iter().any(|(n, ..)| n == name), "{name} is not a built-in server");
            assert!(!toolchain.requires.is_empty() && toolchain.hint.contains("https://"), "{name}: requires/hint empty");
        }
        let rust = Settings::default().language_server_for("rs").unwrap();
        assert_eq!(rust.toolchain.unwrap().requires, ["cargo"]);
        assert_eq!(Settings::default().language_server_for("py").unwrap().toolchain, None, "pyright has no toolchain");
    }

    #[test]
    fn semantic_highlighting_follows_theme_by_default() {
        let with = |v: serde_json::Value| Settings { semantic_highlighting: v, ..Settings::default() };
        assert!(!Settings::default().semantic_highlighting_enabled(false), "configuredByTheme default");
        assert!(Settings::default().semantic_highlighting_enabled(true));
        assert!(with(json!(true)).semantic_highlighting_enabled(false));
        assert!(!with(json!(false)).semantic_highlighting_enabled(true));
        assert!(!with(json!("false")).semantic_highlighting_enabled(true));
    }

    #[test]
    fn parses_vscode_style_settings() {
        let s: Settings = parse_jsonc(
            r#"{
                // comment
                "editor.fontSize": 16, /* block */
                "editor.fontFamily": "'Cascadia Code', monospace",
                "url": "http://x//y",
                "editor.minimap.enabled": false,
                "git.blame.editorDecoration.enabled": false,
            }"#,
        )
        .unwrap();
        assert_eq!(s.font_size, 16.0);
        assert_eq!(s.tab_size, 4);
        assert!(!s.minimap && Settings::default().minimap);
        assert!(!s.git_blame && Settings::default().git_blame);
        assert_eq!(s.primary_font(), "Cascadia Code");
    }

    #[test]
    fn language_servers_merge_with_builtins() {
        let s: Settings = parse_jsonc(
            r#"{"lsp.servers": {
                "rust-analyzer": {"command": "C:/tools/ra.exe"},
                "pyright": {"command": ""},
                "denols": {"command": "deno", "args": ["lsp"], "extensions": ["ts"]},
            }}"#,
        )
        .unwrap();
        let ra = s.language_server_for("RS").unwrap();
        assert_eq!((ra.command.as_str(), ra.args.len()), ("C:/tools/ra.exe", 0), "extensions inherited from the built-in");
        assert_eq!(s.language_server_for("py"), None, "an empty command disables the server");
        assert_eq!(s.language_server_for("ts").unwrap().args, ["lsp"], "user entries take precedence");
        assert_eq!(s.language_server_for("js").unwrap().name, "typescript");
        assert_eq!(Settings::default().language_server_for("go").unwrap().command, "gopls");
        assert_eq!(Settings::default().language_server_for("txt"), None);
        assert_eq!(Settings::default().language_server_for("php").unwrap().args, ["--stdio"]);
        assert_eq!(Settings::default().language_server_for("dockerfile").unwrap().command, "docker-langserver");
    }

    #[test]
    fn unknown_keys_become_language_server_settings() {
        let s: Settings = parse_jsonc(
            r#"{
                "editor.tabSize": 2,
                "rust-analyzer": {"check": {"extraArgs": ["-q"]}},
                "rust-analyzer.check.command": "clippy",
                "python.analysis.typeCheckingMode": "strict",
                "lsp.servers": {"x": {"command": "x", "initializationOptions": {"a": 1}}},
            }"#,
        )
        .unwrap();
        assert_eq!(s.tab_size, 2, "known keys still go to their fields");
        let tree = s.language_server_settings();
        assert_eq!(tree["rust-analyzer"]["check"], json!({"extraArgs": ["-q"], "command": "clippy"}));
        assert_eq!(tree["python"]["analysis"]["typeCheckingMode"], "strict");
        assert!(tree.get("editor").is_none());
        assert_eq!(s.lsp_servers["x"].initialization_options, Some(json!({"a": 1})));
    }

    #[test]
    fn additional_servers_follow_the_main_server() {
        let names = |s: &Settings, ext: &str| s.language_servers_for(ext).into_iter().map(|c| (c.name, c.additional)).collect::<Vec<_>>();
        let s = Settings::default();
        let html = names(&s, "html");
        assert_eq!(html[0], ("html".to_string(), false), "main server first");
        assert!(html.contains(&("tailwindcss".to_string(), true)));
        let tail = |list: &[&str]| list.iter().map(|n| (n.to_string(), true)).collect::<Vec<_>>();
        let ts = [vec![("typescript".to_string(), false)], tail(&["eslint", "biome", "tailwindcss", "angular", "deno"])].concat();
        assert_eq!(names(&s, "ts"), ts);
        assert_eq!(names(&s, "scss"), [vec![("css".to_string(), false)], tail(&["tailwindcss", "stylelint"])].concat());
        assert_eq!(names(&s, "astro")[0], ("astro".into(), false));
        assert_eq!(names(&s, "mdx")[0], ("mdx".into(), false));
        let deno = s.language_servers_for("ts").into_iter().find(|c| c.name == "deno").unwrap();
        assert_eq!(deno.replaces, Some("typescript"), "Deno replaces the TypeScript server");
        assert_eq!(names(&s, "vue"), [("vue".into(), false), ("typescript".into(), true), ("tailwindcss".into(), true)], "Vue plugin in the TS server");
        assert_eq!(names(&s, "py"), [("pyright".into(), false), ("ruff".into(), true)]);
        assert_eq!(s.language_server_for("ts").unwrap().name, "typescript", "an additional server is not the main server");

        let user: Settings = parse_jsonc(r#"{"lsp.servers": {"eslint": {"command": ""}, "spell": {"command": "spell-ls", "extensions": ["ts"], "additional": true}}}"#).unwrap();
        let ts = [vec![("typescript".to_string(), false)], tail(&["spell", "biome", "tailwindcss", "angular", "deno"])].concat();
        assert_eq!(names(&user, "ts"), ts);
    }

    #[test]
    fn activation_checks_project_files_and_packages() {
        let root = std::env::temp_dir().join(format!("activation-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let s = Settings::default();
        let activation = |ext: &str, name: &str| s.language_servers_for(ext).into_iter().find(|c| c.name == name).unwrap().activation;
        let file = root.join("a.ts");
        let (eslint, tailwind, ruff) = (activation("ts", "eslint"), activation("html", "tailwindcss"), activation("py", "ruff"));
        assert!(!eslint.matches(&root, &file) && !tailwind.matches(&root, &file));
        assert!(ruff.matches(&root, &file), "no requirement");
        std::fs::write(root.join("eslint.config.mjs"), "").unwrap();
        std::fs::write(root.join("package.json"), r#"{"devDependencies": {"@tailwindcss/vite": "^4"}}"#).unwrap();
        assert!(eslint.matches(&root, &file) && tailwind.matches(&root, &file));
        assert!(!activation("graphql", "graphql").matches(&root, &file), "main servers can be conditional too");
        let (deno, stylelint, angular) = (activation("ts", "deno"), activation("css", "stylelint"), activation("ts", "angular"));
        assert!(!deno.matches(&root, &file) && !stylelint.matches(&root, &file) && !angular.matches(&root, &file));
        std::fs::write(root.join("deno.jsonc"), "{}").unwrap();
        std::fs::write(root.join(".stylelintrc.json"), "{}").unwrap();
        assert!(deno.matches(&root, &file) && stylelint.matches(&root, &file));

        // Project in a subfolder: package.json is looked up from the file's folder upward, not outside the root.
        let web = root.join("apps").join("web");
        std::fs::create_dir_all(web.join("src")).unwrap();
        std::fs::write(web.join("package.json"), r#"{"dependencies": {"@angular/core": "^20"}}"#).unwrap();
        assert!(angular.matches(&root, &web.join("src").join("app.ts")));
        assert!(!angular.matches(&root, &root.join("apps").join("api").join("main.ts")), "a sibling project doesn't count");
        assert!(!angular.matches(&web.join("src"), &web.join("src").join("app.ts")), "doesn't go up past the root");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn extension_servers_rank_between_user_and_builtins() {
        let server = |command: &str, ext: &str| LanguageServer {
            command: Some(command.into()),
            args: None,
            extensions: Some(vec![ext.into()]),
            ..Default::default()
        };
        let mut s = Settings::default();
        s.lsp_servers.insert("pyright".into(), server("pyright-langserver", "py"));
        // The extension's name comes first alphabetically, but the user entry still wins.
        s.extension_lsp_servers.insert("basedpyright".into(), server("basedpyright-langserver", "py"));
        s.extension_lsp_servers.insert("gopls-x".into(), server("gopls-x", "go"));
        assert_eq!(s.language_server_for("py").unwrap().name, "pyright");
        assert_eq!(s.language_server_for("go").unwrap().command, "gopls-x", "extensions beat built-in servers");
        s.lsp_servers.clear();
        assert_eq!(s.language_server_for("py").unwrap().command, "basedpyright-langserver");
    }

    #[test]
    fn parses_debug_adapters() {
        let s: Settings = parse_jsonc(
            r#"{"debug.adapters": {
                "node": {"command": "node", "args": ["dap.js", "${port}"], "transport": "tcp"},
                "python": {"command": "C:/py/python.exe"},
            }}"#,
        )
        .unwrap();
        let node = &s.debug_adapters["node"];
        assert_eq!((node.command.as_deref(), node.transport), (Some("node"), Some(DebugTransport::Tcp)));
        assert_eq!(s.debug_adapters["python"].transport, None, "empty transport = follows the built-in");
        assert!(Settings::default().debug_adapters.is_empty());
        assert!(parse_jsonc::<Settings>(r#"{"debug.adapters": {"x": {"transport": "pipe"}}}"#).is_err());
    }

    #[test]
    fn parses_keybindings() {
        let k: Vec<Keybinding> =
            parse_jsonc(r#"[{"key": "Ctrl+K Ctrl+S", "command": "workbench.action.files.save",},]"#).unwrap();
        assert_eq!(k[0].gpui_keystrokes(), "ctrl-k ctrl-s");
        assert_eq!(k[0].when, None);
    }

    #[test]
    fn default_profile_follows_os_key() {
        let text = set_string("{}", &default_profile_key(), "Git Bash");
        let s: Settings = parse_jsonc(&text).unwrap();
        assert_eq!(s.default_terminal_profile(), Some("Git Bash"));
        let mut d = Settings::default();
        assert_eq!(d.default_terminal_profile(), None);
        d.set_default_terminal_profile("zsh");
        assert_eq!(d.default_terminal_profile(), Some("zsh"));
    }

    #[test]
    fn set_string_replaces_or_inserts() {
        let text = r#"{
    // "workbench.colorTheme": "Old",
    "editor.fontSize": 15,
    "workbench.colorTheme" : "Ember" // choice
}
"#;
        let out = set_string(text, "workbench.colorTheme", r#"Paper "2""#);
        assert!(out.contains(r#"// "workbench.colorTheme": "Old""#), "the comment is not touched");
        assert!(out.contains(r#""workbench.colorTheme" : "Paper \"2\"" // choice"#));
        let s: Settings = parse_jsonc(&out).unwrap();
        assert_eq!(s.color_theme.as_deref(), Some(r#"Paper "2""#));
        assert_eq!(s.font_size, 15.);

        // Not present yet: inserted; the result is still valid JSONC.
        for text in ["{\n}\n", r#"{ "editor.tabSize": 2 }"#, "", "// empty\n"] {
            let s: Settings = parse_jsonc(&set_string(text, "workbench.colorTheme", "Sakura")).unwrap();
            assert_eq!(s.color_theme.as_deref(), Some("Sakura"), "{text:?}");
        }
    }

    #[test]
    fn set_string_list_replaces_or_inserts() {
        let text = r#"{
    // "extensions.disabled": ["old"],
    "extensions.disabled": [
        "a", // comment inside
        "b]"
    ],
    "editor.tabSize": 2
}
"#;
        let out = set_string_list(text, "extensions.disabled", &["c".into()]);
        assert!(out.contains(r#"// "extensions.disabled": ["old"],"#), "the comment outside is not touched");
        let s: Settings = parse_jsonc(&out).unwrap();
        assert_eq!(s.disabled_extensions, ["c"]);
        assert_eq!(s.tab_size, 2);

        for text in ["{}", ""] {
            let out = set_string_list(text, "extensions.disabled", &[]);
            let value: serde_json::Value = parse_jsonc(&out).unwrap();
            assert!(value.as_object().unwrap().values().any(|v| v == &serde_json::json!([])), "{text:?}");
        }
        assert!(Settings::default().disabled_extensions.is_empty());
    }

    #[test]
    fn set_value_replaces_any_kind() {
        let text = r#"{
    "editor.fontSize": 15, // size
    "editor.minimap.enabled": true,
    "workbench.colorTheme": null,
    "lsp.servers": {"a": {"args": ["}"]}},
    "editor.tabSize": 2
}
"#;
        let out = set_value(text, "editor.fontSize", &json!(18.5));
        assert!(out.contains(r#""editor.fontSize": 18.5, // size"#), "{out}");
        let out = set_value(&out, "editor.minimap.enabled", &json!(false));
        let out = set_value(&out, "workbench.colorTheme", &json!("Ember"));
        let out = set_value(&out, "lsp.servers", &json!({}));
        let out = set_value(&out, "editor.tabSize", &json!(8));
        let s: Settings = parse_jsonc(&out).unwrap();
        assert_eq!((s.font_size, s.minimap, s.tab_size), (18.5, false, 8));
        assert_eq!(s.color_theme.as_deref(), Some("Ember"));
        assert!(s.lsp_servers.is_empty());
        assert_eq!(out.matches("editor.tabSize").count(), 1, "no duplicate keys");
        // A value attached to `}` without a space.
        let s: Settings = parse_jsonc(&set_value(r#"{"editor.tabSize":2}"#, "editor.tabSize", &json!(3))).unwrap();
        assert_eq!(s.tab_size, 3);
    }

    #[test]
    fn edits_skip_language_blocks() {
        let text = "{\n    \"[markdown]\": {\n        \"editor.wordWrap\": \"off\"\n    },\n    \"editor.tabSize\": 4\n}\n";
        // A global key doesn't wrongly overwrite/remove contents of a language block.
        let set = set_value(text, "editor.wordWrap", &json!("on"));
        let v: serde_json::Value = parse_jsonc(&set).unwrap();
        assert_eq!((&v["editor.wordWrap"], &v["[markdown]"]["editor.wordWrap"]), (&json!("on"), &json!("off")));
        assert_eq!(remove_value(text, "editor.wordWrap"), text);

        // Replace, add, and create a new block.
        let v: serde_json::Value = parse_jsonc(&set_language_value(text, "markdown", "editor.wordWrap", &json!("bounded"))).unwrap();
        assert_eq!((&v["[markdown]"]["editor.wordWrap"], &v["editor.tabSize"]), (&json!("bounded"), &json!(4)));
        let added = set_language_value(text, "markdown", "editor.tabSize", &json!(2));
        let v: serde_json::Value = parse_jsonc(&added).unwrap();
        assert_eq!(v["[markdown]"], json!({"editor.wordWrap": "off", "editor.tabSize": 2}));
        assert_eq!(v["editor.tabSize"], 4, "global key kept");
        let created = set_language_value(text, "rust", "editor.tabSize", &json!(8));
        assert!(created.contains("\"[rust]\": {\n        \"editor.tabSize\": 8\n    },"), "{created}");
        assert_eq!(parse_jsonc::<serde_json::Value>(&created).unwrap()["[rust]"]["editor.tabSize"], 8);
        assert_eq!(parse_jsonc::<serde_json::Value>(&set_language_value("", "go", "editor.tabSize", &json!(4))).unwrap(), json!({"[go]": {"editor.tabSize": 4}}));

        // Remove: an entry in a block; a block that becomes empty is gone too.
        let removed = remove_language_value(&added, "markdown", "editor.tabSize");
        assert_eq!(parse_jsonc::<serde_json::Value>(&removed).unwrap(), parse_jsonc::<serde_json::Value>(text).unwrap());
        assert_eq!(remove_language_value(text, "markdown", "editor.wordWrap"), "{\n    \"editor.tabSize\": 4\n}\n");
        assert_eq!(remove_language_value(text, "markdown", "editor.tabSize"), text);
        assert_eq!(remove_language_value(text, "rust", "editor.tabSize"), text);
    }

    #[test]
    fn remove_value_drops_entry_and_separator() {
        let text = "{\n    // comment\n    \"a\": 1, // a\n    \"b\": [1, 2],\n    \"c\": \"x\"\n}\n";
        assert_eq!(remove_value(text, "b"), "{\n    // comment\n    \"a\": 1, // a\n    \"c\": \"x\"\n}\n");
        assert_eq!(remove_value(text, "c"), "{\n    // comment\n    \"a\": 1, // a\n    \"b\": [1, 2]\n}\n");
        assert_eq!(remove_value(text, "a"), "{\n    // comment\n     // a\n    \"b\": [1, 2],\n    \"c\": \"x\"\n}\n", "a comment on the same line is kept");
        assert_eq!(remove_value(r#"{"a":1,"b":2}"#, "a"), r#"{"b":2}"#);
        assert_eq!(remove_value(r#"{"a":1,"b":2}"#, "b"), r#"{"a":1}"#);
        assert_eq!(remove_value("{\r\n  \"a\": 1,\r\n  \"b\": 2\r\n}", "a"), "{\r\n  \"b\": 2\r\n}");
        assert_eq!(remove_value("{}", "a"), "{}");
        for key in ["a", "b", "c"] {
            let out = remove_value(text, key);
            let v: serde_json::Value = parse_jsonc(&out).unwrap();
            assert!(v.get(key).is_none() && v.as_object().unwrap().len() == 2, "{out}");
        }
    }

    #[test]
    fn secondary_fonts_fall_back_to_editor() {
        let mut s = Settings { font_family: "'Fira Code', monospace".into(), font_size: 16., ..Settings::default() };
        assert_eq!((s.code_lens_font(), s.inlay_hints_font(), s.debug_console_font()), ("Fira Code", "Fira Code", "Fira Code"));
        assert_eq!((s.code_lens_font_size(), s.inlay_hints_font_size()), (16. * 0.9, 16.));
        s.inlay_hints_font_size = 12.;
        s.code_lens_font_size = 11.;
        s.debug_console_font_family = "Consolas, monospace".into();
        assert_eq!((s.code_lens_font_size(), s.inlay_hints_font_size(), s.debug_console_font()), (11., 12., "Consolas"));
        s.inlay_hints_font_size = 20.;
        assert_eq!(s.inlay_hints_font_size(), 16., "larger than the editor font is not used");
        assert_eq!((s.chat_font(), s.chat_code_font()), (None, "Fira Code"), "chat default: UI font + editor font");
        s.chat_font_family = "'Inter', sans-serif".into();
        s.chat_editor_font_family = "JetBrains Mono".into();
        assert_eq!((s.chat_font(), s.chat_code_font()), (Some("Inter"), "JetBrains Mono"));
    }

    #[test]
    fn sidebar_metrics_grow_row_and_clamp() {
        let mut s = Settings::default();
        assert_eq!(s.sidebar_metrics(), (13., 15., 24.), "default matches the old look");
        assert!(!s.sidebar_right());
        s.sidebar_font_size = 18.;
        assert_eq!(s.sidebar_metrics().2, 29.);
        s.sidebar_icon_size = 100.;
        assert_eq!(s.sidebar_metrics(), (18., 40., 49.));
        s = parse_jsonc(r#"{"workbench.sideBar.location": "right"}"#).unwrap();
        assert!(s.sidebar_right());
    }

    #[test]
    fn pets_list_fills_missing_fields() {
        let s: Settings = parse_jsonc(r#"{ "tubruk.pets.list": [{ "kind": "fox", "name": "Dusk" }, {}] }"#).unwrap();
        assert_eq!(s.pets[0], Pet { kind: "fox".into(), name: "Dusk".into(), ..Pet::default() });
        assert_eq!(s.pets[1], Pet::default());
        assert_eq!(Settings::default().pets, vec![Pet::default()]);
    }

    #[test]
    fn schema_keys_have_values() {
        let defaults = Settings::default();
        for spec in schema() {
            let value = defaults.value(spec.key);
            let ok = match spec.kind {
                SettingKind::Bool => value.is_boolean(),
                SettingKind::Number { min, max, .. } => value.as_f64().is_some_and(|v| (min..=max).contains(&v)),
                SettingKind::Text | SettingKind::Font => value.is_string(),
                SettingKind::Theme | SettingKind::TerminalProfile => value.is_null() || value.is_string(),
                SettingKind::Enum(options) => {
                    // JSON booleans are shown as the options `true`/`false`.
                    let shown = value.as_bool().map(|b| b.to_string()).or_else(|| value.as_str().map(String::from));
                    shown.is_some_and(|v| options.iter().any(|(o, _)| *o == v))
                },
                SettingKind::Json => !value.is_null(),
                SettingKind::Pets => value.is_array(),
            };
            assert!(ok, "{} = {value}", spec.key);
        }
        assert_eq!(defaults.value("no.such"), serde_json::Value::Null);
        let keys: Vec<&str> = schema().iter().map(|s| s.key).collect();
        for key in COMMONLY_USED {
            assert!(keys.contains(key), "{key} is in the schema");
        }
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "no duplicate keys");
    }

    #[test]
    fn language_overrides_follow_vscode() {
        let s: Settings = parse_jsonc(
            r#"{
                "editor.tabSize": 4,
                "editor.wordWrap": "off",
                "editor.quickSuggestions": {"comments": "on"},
                "[rust]": {"editor.tabSize": 8, "editor.formatOnSave": true, "editor.defaultFormatter": "x.y"},
                "[markdown][plaintext]": {"editor.fontSize": 20},
                "[python]": {"editor.tabSize": "wide"},
            }"#,
        )
        .unwrap();
        assert_eq!(s.for_language("go"), s, "no override = exactly the same");
        let rust = s.for_language("rust");
        assert_eq!((rust.tab_size, rust.format_on_save), (8, true));
        assert_eq!(rust.other["editor.defaultFormatter"], "x.y", "unknown keys are overridden too");
        assert_eq!(rust.font_size, s.font_size);
        // The `[markdown]` default wins over the user's global key, objects merged per key.
        let md = s.for_language("markdown");
        assert_eq!((md.word_wrap.as_str(), md.font_size), ("on", 20.0));
        assert_eq!(md.quick_suggestions, json!({"comments": "off", "strings": "off", "other": "off"}));
        assert!(!md.quick_suggestions());
        assert_eq!(s.for_language("plaintext").font_size, 20.0, "combined [a][b]");
        assert_eq!(s.for_language("python").tab_size, 4, "wrong type ignored");
        assert_eq!(s.for_language("yaml").tab_size, 2);
        // The user's `"[markdown]"` wins over its language default.
        let s: Settings = parse_jsonc(r#"{"[markdown]": {"editor.wordWrap": "bounded"}}"#).unwrap();
        assert_eq!(s.for_language("markdown").word_wrap, "bounded");
        let s: Settings = parse_jsonc(r#"{"[markdown]": {"workbench.colorTheme": "x", "files.eol": "\n", "prettier.semi": false}}"#).unwrap();
        let md = s.for_language("markdown");
        assert_eq!(md.color_theme, s.color_theme, "workbench options can't be per language");
        assert_eq!((md.eol.as_str(), &md.other["prettier.semi"]), ("\n", &json!(false)));
        assert!(language_ids("editor.tabSize").is_none());
        assert!(language_ids("[]").is_none());
        assert_eq!(language_ids("[a][b]").unwrap().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn labels_follow_vscode() {
        let l = |key| {
            let (prefix, name) = label(key);
            format!("{prefix}{name}")
        };
        assert_eq!(l("editor.fontSize"), "Editor: Font Size");
        assert_eq!(l("editor.minimap.enabled"), "Editor › Minimap: Enabled");
        assert_eq!(l("terminal.integrated.defaultProfile.windows"), "Terminal › Integrated › Default Profile: Windows");
        assert_eq!(l("files.eol"), "Files: Eol");
        assert_eq!(l("plain"), "Plain");
    }

    #[test]
    fn font_ligatures_follow_vscode() {
        let mut s = Settings::default();
        assert_eq!(s.font_features(), [("liga".to_string(), 0), ("calt".to_string(), 0)], "off by default");
        s.font_ligatures = json!(true);
        assert!(s.font_features().is_empty(), "on = font default");
        s.font_ligatures = json!("'ss01', \"calt\" off, 'cv01' 2, 'xx', bad");
        let want: Vec<(String, u32)> = vec![("ss01".into(), 1), ("calt".into(), 0), ("cv01".into(), 2)];
        assert_eq!(s.font_features(), want);
        assert_eq!(s.terminal_font_features(), ligatures_off());
        s.terminal_ligatures = true;
        assert!(s.terminal_font_features().is_empty());
    }

    #[test]
    fn derived_values() {
        let mut s = Settings::default();
        assert_eq!(s.line_height_px(), 21.);
        s.line_height = 2.;
        assert_eq!(s.line_height_px(), 28., "multiplier");
        s.line_height = 24.;
        assert_eq!(s.line_height_px(), 24., "pixels");
        assert_eq!(s.font_weight(), 400.);
        s.font_weight = "bold".into();
        assert_eq!(s.font_weight(), 700.);
        s.font_weight = "300".into();
        assert_eq!(s.font_weight(), 300.);
        assert_eq!(s.terminal_font(), s.primary_font());
        s.terminal_font_family = "'Fira Code', monospace".into();
        assert_eq!(s.terminal_font(), "Fira Code");
        s.rulers = vec![json!(80), json!({"column": 120, "color": "#ff0000"}), json!("x")];
        assert_eq!(s.ruler_columns(), [80, 120]);
        assert!(s.excluded_globs().contains(&"**/.git".to_string()));
        assert!(s.quick_suggestions());
        s.quick_suggestions = json!({"other": "off"});
        assert!(!s.quick_suggestions());
        s.quick_suggestions = json!(false);
        assert!(!s.quick_suggestions());
    }

    #[test]
    fn bom_is_ignored() {
        let s: Settings = parse_jsonc("\u{feff}{ \"editor.tabSize\": 2 }").unwrap();
        assert_eq!(s.tab_size, 2);
    }

    #[test]
    fn missing_file_gives_default() {
        let s: Settings = load(Path::new("missing/settings.json")).unwrap();
        assert_eq!(s, Settings::default());
    }
}
