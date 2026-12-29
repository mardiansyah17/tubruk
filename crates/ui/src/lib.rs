//! GPUI view components: workspace (panes/tabs/splits, sidebar, find bar, pickers), editor
//! with syntax highlighting and folding, status bar, and the command tables.

mod anim;
mod app_menu;
mod asset_view;
mod bookmarks;
pub mod crash_reports;
mod agent_view;
mod diff_view;
mod editor_view;
mod emmet;
mod fonts;
mod icons;
mod markdown;
mod markdown_preview;
mod media;
mod pets;
mod scrollbar;
mod terminal_view;
mod workspace;

pub use app_menu::{SystemRequests, install as install_app_menu};
pub use editor_view::EditorView;
pub use fonts::{bundled_families, bundled_fonts};
pub use icons::Assets;
use editor_view::*;
use gpui::{Action, App, KeyBinding, KeyBindingContextPredicate};
use settings::Keybinding;
pub use workspace::{Extensions, Workspace, folder_to_restore, install_prompts, open_window, start_askpass};
/// The editor exe's askpass mode (see `git::askpass`): called first thing in `main`.
pub use git::askpass::client_main as askpass_main;
/// Lottie player: ThorVG in the `tubruk.exe --lottie-worker` worker process (`lottie::worker_main`).
pub use lottie::{set_worker as set_lottie_worker, worker_main as lottie_worker_main};
use workspace::*;

/// App name shown to the user (window title, titlebar).
pub const APP_NAME: &str = "Tubruk";

/// VS Code command name → action + its keybinding context. Used for both built-in
/// keybindings and the user's `keybindings.json`.
pub(crate) type ActionFn = fn() -> Box<dyn Action>;

const COMMANDS: &[(&str, ActionFn, Option<&str>)] = &[
    ("workbench.action.files.newUntitledFile", || Box::new(NewFile), None),
    ("workbench.action.files.openFile", || Box::new(Open), None),
    ("workbench.action.files.openFolder", || Box::new(OpenFolder), None),
    ("workbench.action.closeFolder", || Box::new(CloseFolder), None),
    ("workbench.action.openRecent", || Box::new(OpenRecent), None),
    ("workbench.trust.manage", || Box::new(ManageTrust), None),
    ("workbench.action.newWindow", || Box::new(NewWindow), None),
    ("workbench.action.quickOpen", || Box::new(QuickOpen), None),
    ("workbench.action.gotoSymbol", || Box::new(GoToSymbol), None),
    ("workbench.action.showAllSymbols", || Box::new(ShowAllSymbols), None),
    ("workbench.action.gotoLine", || Box::new(GoToLine), None),
    ("workbench.action.showCommands", || Box::new(CommandPalette), None),
    ("workbench.action.openSettings", || Box::new(OpenSettingsUi), None),
    ("workbench.action.openSettingsJson", || Box::new(OpenSettings), None),
    ("workbench.action.openGlobalKeybindingsFile", || Box::new(OpenKeybindings), None),
    ("workbench.action.selectTheme", || Box::new(SelectTheme), None),
    ("workbench.action.toggleSidebarVisibility", || Box::new(ToggleSidebar), None),
    ("workbench.action.zoomIn", || Box::new(ZoomIn), None),
    ("workbench.action.zoomOut", || Box::new(ZoomOut), None),
    ("workbench.action.zoomReset", || Box::new(ZoomReset), None),
    ("workbench.view.explorer", || Box::new(ShowExplorer), None),
    ("workbench.action.togglePanel", || Box::new(TogglePanel), None),
    ("workbench.action.toggleMaximizedPanel", || Box::new(ToggleMaximizedPanel), None),
    ("workbench.action.terminal.toggleTerminal", || Box::new(ToggleTerminal), None),
    ("workbench.action.terminal.new", || Box::new(NewTerminal), None),
    ("workbench.action.terminal.kill", || Box::new(KillTerminal), None),
    ("workbench.action.terminal.split", || Box::new(SplitTerminal), None),
    ("workbench.action.terminal.newWithProfile", || Box::new(NewTerminalWithProfile), None),
    ("workbench.action.terminal.selectDefaultShell", || Box::new(SelectDefaultProfile), None),
    ("workbench.action.output.toggleOutput", || Box::new(ShowOutput), None),
    ("workbench.actions.view.problems", || Box::new(ShowProblems), None),
    ("editor.action.marker.nextInFiles", || Box::new(NextProblem), None),
    ("editor.action.marker.prevInFiles", || Box::new(PreviousProblem), None),
    ("workbench.action.findInFiles", || Box::new(FindInFiles), None),
    ("workbench.action.replaceInFiles", || Box::new(ReplaceInFiles), None),
    ("actions.find", || Box::new(Find), None),
    ("editor.action.startFindReplaceAction", || Box::new(FindReplace), None),
    ("editor.action.nextMatchFindAction", || Box::new(FindNext), None),
    ("editor.action.previousMatchFindAction", || Box::new(FindPrevious), None),
    ("toggleFindCaseSensitive", || Box::new(ToggleCaseSensitive), None),
    ("toggleFindWholeWord", || Box::new(ToggleWholeWord), None),
    ("toggleFindRegex", || Box::new(ToggleRegex), None),
    ("editor.action.replaceOne", || Box::new(ReplaceOne), None),
    ("editor.action.replaceAll", || Box::new(ReplaceAll), None),
    ("workbench.action.files.save", || Box::new(Save), None),
    ("workbench.action.files.saveAs", || Box::new(SaveAs), None),
    ("workbench.action.closeActiveEditor", || Box::new(CloseActiveEditor), None),
    // Not a VS Code name (its pinned tabs also move to the front and skip Ctrl+W).
    ("tubruk.toggleTabLock", || Box::new(ToggleTabLock), None),
    // ponytail: Ctrl+Tab switches straight to the next tab, without a most-recently-used (MRU) picker.
    ("workbench.action.nextEditorInGroup", || Box::new(NextEditor), None),
    ("workbench.action.previousEditorInGroup", || Box::new(PreviousEditor), None),
    ("workbench.action.splitEditor", || Box::new(SplitRight), None),
    ("workbench.action.splitEditorRight", || Box::new(SplitRight), None),
    ("workbench.action.splitEditorDown", || Box::new(SplitDown), None),
    ("workbench.action.focusNextGroup", || Box::new(FocusNextGroup), None),
    ("workbench.action.focusPreviousGroup", || Box::new(FocusPreviousGroup), None),
    ("workbench.action.focusFirstEditorGroup", || Box::new(FocusGroup1), None),
    ("workbench.action.focusSecondEditorGroup", || Box::new(FocusGroup2), None),
    ("workbench.action.focusThirdEditorGroup", || Box::new(FocusGroup3), None),
    ("cursorLeft", || Box::new(MoveLeft), Some("Editor")),
    ("cursorRight", || Box::new(MoveRight), Some("Editor")),
    ("cursorUp", || Box::new(MoveUp), Some("Editor")),
    ("cursorDown", || Box::new(MoveDown), Some("Editor")),
    ("cursorWordLeft", || Box::new(MoveWordLeft), Some("Editor")),
    ("cursorWordRight", || Box::new(MoveWordRight), Some("Editor")),
    ("cursorHome", || Box::new(MoveLineStart), Some("Editor")),
    ("cursorEnd", || Box::new(MoveLineEnd), Some("Editor")),
    ("cursorTop", || Box::new(MoveDocStart), Some("Editor")),
    ("cursorBottom", || Box::new(MoveDocEnd), Some("Editor")),
    ("cursorPageUp", || Box::new(PageUp), Some("Editor")),
    ("cursorPageDown", || Box::new(PageDown), Some("Editor")),
    ("cursorLeftSelect", || Box::new(SelectLeft), Some("Editor")),
    ("cursorRightSelect", || Box::new(SelectRight), Some("Editor")),
    ("cursorUpSelect", || Box::new(SelectUp), Some("Editor")),
    ("cursorDownSelect", || Box::new(SelectDown), Some("Editor")),
    ("cursorWordLeftSelect", || Box::new(SelectWordLeft), Some("Editor")),
    ("cursorWordRightSelect", || Box::new(SelectWordRight), Some("Editor")),
    ("cursorHomeSelect", || Box::new(SelectLineStart), Some("Editor")),
    ("cursorEndSelect", || Box::new(SelectLineEnd), Some("Editor")),
    ("cursorTopSelect", || Box::new(SelectDocStart), Some("Editor")),
    ("cursorBottomSelect", || Box::new(SelectDocEnd), Some("Editor")),
    ("editor.action.selectAll", || Box::new(SelectAll), Some("Editor")),
    ("editor.action.insertCursorAbove", || Box::new(AddCursorAbove), Some("Editor")),
    ("editor.action.insertCursorBelow", || Box::new(AddCursorBelow), Some("Editor")),
    ("editor.action.addSelectionToNextFindMatch", || Box::new(AddSelectionToNextMatch), Some("Editor")),
    ("editor.action.selectHighlights", || Box::new(SelectAllMatches), Some("Editor")),
    ("editor.action.moveLinesUpAction", || Box::new(MoveLinesUp), Some("Editor")),
    ("editor.action.moveLinesDownAction", || Box::new(MoveLinesDown), Some("Editor")),
    ("editor.action.copyLinesUpAction", || Box::new(CopyLinesUp), Some("Editor")),
    ("editor.action.copyLinesDownAction", || Box::new(CopyLinesDown), Some("Editor")),
    ("editor.action.deleteLines", || Box::new(DeleteLines), Some("Editor")),
    ("expandLineSelection", || Box::new(ExpandLineSelection), Some("Editor")),
    ("editor.action.insertLineAfter", || Box::new(InsertLineAfter), Some("Editor")),
    ("editor.action.insertLineBefore", || Box::new(InsertLineBefore), Some("Editor")),
    ("editor.action.indentLines", || Box::new(IndentLines), Some("Editor")),
    ("editor.action.outdentLines", || Box::new(OutdentLines), Some("Editor")),
    ("editor.action.blockComment", || Box::new(ToggleBlockComment), Some("Editor")),
    ("editor.action.transformToUppercase", || Box::new(TransformToUppercase), Some("Editor")),
    ("editor.action.transformToLowercase", || Box::new(TransformToLowercase), Some("Editor")),
    ("editor.action.transformToTitlecase", || Box::new(TransformToTitlecase), Some("Editor")),
    ("editor.action.transformToSnakecase", || Box::new(TransformToSnakecase), Some("Editor")),
    ("editor.action.transformToCamelcase", || Box::new(TransformToCamelcase), Some("Editor")),
    ("editor.action.transformToPascalcase", || Box::new(TransformToPascalcase), Some("Editor")),
    ("editor.action.transformToKebabcase", || Box::new(TransformToKebabcase), Some("Editor")),
    ("editor.action.reverseLines", || Box::new(ReverseLines), Some("Editor")),
    ("editor.action.removeDuplicateLines", || Box::new(DeleteDuplicateLines), Some("Editor")),
    ("editor.action.duplicateSelection", || Box::new(DuplicateSelection), Some("Editor")),
    ("cursorColumnSelectUp", || Box::new(ColumnSelectUp), Some("Editor")),
    ("cursorColumnSelectDown", || Box::new(ColumnSelectDown), Some("Editor")),
    ("cursorColumnSelectLeft", || Box::new(ColumnSelectLeft), Some("Editor")),
    ("cursorColumnSelectRight", || Box::new(ColumnSelectRight), Some("Editor")),
    ("cursorColumnSelectPageUp", || Box::new(ColumnSelectPageUp), Some("Editor")),
    ("cursorColumnSelectPageDown", || Box::new(ColumnSelectPageDown), Some("Editor")),
    ("editor.action.sortLinesAscending", || Box::new(SortLinesAscending), Some("Editor")),
    ("editor.action.sortLinesDescending", || Box::new(SortLinesDescending), Some("Editor")),
    ("editor.action.joinLines", || Box::new(JoinLines), Some("Editor")),
    ("editor.action.trimTrailingWhitespace", || Box::new(TrimTrailingWhitespace), Some("Editor")),
    ("cursorUndo", || Box::new(CursorUndo), Some("Editor")),
    ("scrollLineUp", || Box::new(ScrollLineUp), Some("Editor")),
    ("scrollLineDown", || Box::new(ScrollLineDown), Some("Editor")),
    ("removeSecondaryCursors", || Box::new(CollapseCursors), Some("Editor")),
    ("deleteLeft", || Box::new(Backspace), Some("Editor")),
    ("deleteRight", || Box::new(Delete), Some("Editor")),
    ("deleteWordLeft", || Box::new(DeleteWordLeft), Some("Editor")),
    ("deleteWordRight", || Box::new(DeleteWordRight), Some("Editor")),
    ("deleteAllLeft", || Box::new(DeleteAllLeft), Some("Editor")),
    ("deleteAllRight", || Box::new(DeleteAllRight), Some("Editor")),
    ("type.newline", || Box::new(Newline), Some("Editor")),
    ("type.lineBreak", || Box::new(LineBreak), Some("Editor")),
    ("tab", || Box::new(Tab), Some("Editor")),
    ("outdent", || Box::new(Outdent), Some("Editor")),
    ("editor.action.clipboardCopyAction", || Box::new(Copy), Some("Editor")),
    ("editor.action.clipboardCutAction", || Box::new(Cut), Some("Editor")),
    ("editor.action.clipboardPasteAction", || Box::new(Paste), Some("Editor")),
    ("undo", || Box::new(Undo), Some("Editor")),
    ("redo", || Box::new(Redo), Some("Editor")),
    ("editor.fold", || Box::new(Fold), Some("Editor")),
    ("editor.unfold", || Box::new(Unfold), Some("Editor")),
    ("editor.foldAll", || Box::new(FoldAll), Some("Editor")),
    ("editor.unfoldAll", || Box::new(UnfoldAll), Some("Editor")),
    ("editor.toggleFold", || Box::new(ToggleFold), Some("Editor")),
    ("editor.foldRecursively", || Box::new(FoldRecursively), Some("Editor")),
    ("editor.unfoldRecursively", || Box::new(UnfoldRecursively), Some("Editor")),
    ("editor.foldLevel1", || Box::new(FoldLevel1), Some("Editor")),
    ("editor.foldLevel2", || Box::new(FoldLevel2), Some("Editor")),
    ("editor.foldLevel3", || Box::new(FoldLevel3), Some("Editor")),
    ("editor.foldLevel4", || Box::new(FoldLevel4), Some("Editor")),
    ("editor.foldLevel5", || Box::new(FoldLevel5), Some("Editor")),
    ("editor.foldLevel6", || Box::new(FoldLevel6), Some("Editor")),
    ("editor.foldLevel7", || Box::new(FoldLevel7), Some("Editor")),
    ("editor.foldAllBlockComments", || Box::new(FoldAllBlockComments), Some("Editor")),
    ("editor.foldAllMarkerRegions", || Box::new(FoldAllMarkerRegions), Some("Editor")),
    ("editor.unfoldAllMarkerRegions", || Box::new(UnfoldAllMarkerRegions), Some("Editor")),
    ("editor.foldAllExcept", || Box::new(FoldAllExcept), Some("Editor")),
    ("editor.unfoldAllExcept", || Box::new(UnfoldAllExcept), Some("Editor")),
    ("editor.action.jumpToBracket", || Box::new(JumpToBracket), Some("Editor")),
    ("editor.action.smartSelect.expand", || Box::new(ExpandSelection), Some("Editor")),
    ("editor.action.smartSelect.shrink", || Box::new(ShrinkSelection), Some("Editor")),
    ("editor.action.revealDefinition", || Box::new(GoToDefinition), Some("Editor")),
    ("editor.action.linkedEditing", || Box::new(StartLinkedEditing), Some("Editor")),
    ("editor.action.revealDeclaration", || Box::new(GoToDeclaration), Some("Editor")),
    ("editor.action.goToTypeDefinition", || Box::new(GoToTypeDefinition), Some("Editor")),
    ("editor.action.goToImplementation", || Box::new(GoToImplementation), Some("Editor")),
    ("editor.action.showHover", || Box::new(ShowHover), Some("Editor")),
    ("editor.action.inspectTMScopes", || Box::new(InspectTokens), Some("Editor")),
    ("editor.action.triggerSuggest", || Box::new(TriggerSuggest), Some("Editor")),
    ("editor.action.rename", || Box::new(RenameSymbol), Some("Editor")),
    ("deleteFile", || Box::new(DeletePermanently), Some("Explorer")),
    ("editor.action.formatDocument", || Box::new(FormatDocument), Some("Editor")),
    ("editor.action.formatSelection", || Box::new(FormatSelection), Some("Editor")),
    ("editor.action.goToReferences", || Box::new(FindReferences), Some("Editor")),
    ("editor.action.triggerParameterHints", || Box::new(TriggerParameterHints), Some("Editor")),
    ("editor.action.quickFix", || Box::new(QuickFix), Some("Editor")),
    ("editor.action.commentLine", || Box::new(ToggleLineComment), Some("Editor")),
    ("editor.action.toggleWordWrap", || Box::new(ToggleWordWrap), Some("Editor")),
    ("editor.showCallHierarchy", || Box::new(ShowCallHierarchy), Some("Editor")),
    ("editor.showTypeHierarchy", || Box::new(ShowTypeHierarchy), Some("Editor")),
    ("markdown.showPreview", || Box::new(ShowMarkdownPreview), Some("Editor")),
    ("markdown.showPreviewToSide", || Box::new(ShowMarkdownPreviewToSide), Some("Editor")),
    ("markdown.showSource", || Box::new(ShowMarkdownSource), Some("MarkdownPreview")),
    // Command names from the Markdown All in One extension.
    ("markdown.extension.editing.toggleBold", || Box::new(ToggleBold), Some("Editor && markdown")),
    ("markdown.extension.editing.toggleItalic", || Box::new(ToggleItalic), Some("Editor && markdown")),
    ("markdown.extension.editing.toggleStrikethrough", || Box::new(ToggleStrikethrough), Some("Editor && markdown")),
    ("workbench.action.localHistory.restoreViaPicker", || Box::new(ShowLocalHistory), None),
    ("update.checkForUpdates", || Box::new(CheckForUpdates), None),
    ("workbench.action.showAboutDialog", || Box::new(ShowAbout), None),
    ("update.restartToUpdate", || Box::new(RestartToUpdate), None),
    ("workbench.action.openSnippets", || Box::new(ConfigureSnippets), None),
    ("tubruk.pets.manage", || Box::new(ManagePets), None),
    ("tubruk.media.playPause", || Box::new(MediaPlayPause), None),
    ("tubruk.media.next", || Box::new(MediaNext), None),
    ("tubruk.media.previous", || Box::new(MediaPrevious), None),
    // Not a VS Code name (there each extension has its own restart command).
    ("languageServer.restart", || Box::new(RestartLanguageServers), None),
    ("workbench.view.scm", || Box::new(ShowScm), None),
    ("git.commit", || Box::new(GitCommit), None),
    ("git.refresh", || Box::new(GitRefresh), None),
    ("git.stageAll", || Box::new(GitStageAll), None),
    ("git.unstageAll", || Box::new(GitUnstageAll), None),
    ("git.stage", || Box::new(GitStage), None),
    ("git.unstage", || Box::new(GitUnstage), None),
    ("git.fetch", || Box::new(GitFetch), None),
    ("git.pull", || Box::new(GitPull), None),
    ("git.push", || Box::new(GitPush), None),
    ("git.sync", || Box::new(GitSync), None),
    ("git.publish", || Box::new(GitPublish), None),
    ("git.checkout", || Box::new(GitCheckout), None),
    ("git.branch", || Box::new(GitBranch), None),
    ("git.deleteBranch", || Box::new(GitDeleteBranch), None),
    ("git.renameBranch", || Box::new(GitRenameBranch), None),
    ("git.stageSelectedRanges", || Box::new(GitStageSelectedRanges), None),
    ("git.revertSelectedRanges", || Box::new(GitRevertSelectedRanges), None),
    ("git.mergeAbort", || Box::new(GitMergeAbort), None),
    ("git.stageAllMerge", || Box::new(GitStageAllMerge), None),
    ("git.stash", || Box::new(GitStash), None),
    ("git.stashIncludeUntracked", || Box::new(GitStashIncludeUntracked), None),
    ("git.stashStaged", || Box::new(GitStashStaged), None),
    ("git.stashApply", || Box::new(GitStashApply), None),
    ("git.stashApplyLatest", || Box::new(GitStashApplyLatest), None),
    ("git.stashPop", || Box::new(GitStashPop), None),
    ("git.stashPopLatest", || Box::new(GitStashPopLatest), None),
    ("git.stashDrop", || Box::new(GitStashDrop), None),
    ("git.stashView", || Box::new(GitStashView), None),
    ("git.undoCommit", || Box::new(GitUndoCommit), None),
    ("git.showOutput", || Box::new(GitShowOutput), None),
    ("git.viewFileHistory", || Box::new(GitViewFileHistory), None),
    ("git.init", || Box::new(GitInit), None),
    ("git.clone", || Box::new(GitClone), None),
    ("github.signIn", || Box::new(GitHubSignIn), None),
    ("github.signOut", || Box::new(GitHubSignOut), None),
    ("github.publish", || Box::new(PublishToGitHub), None),
    ("gitlab.signIn", || Box::new(GitLabSignIn), None),
    ("gitlab.signOut", || Box::new(GitLabSignOut), None),
    ("gitlab.publish", || Box::new(PublishToGitLab), None),
    ("git.openRepository", || Box::new(GitOpenRepository), None),
    ("git.close", || Box::new(GitCloseRepository), None),
    ("git.createTag", || Box::new(GitCreateTag), None),
    ("git.deleteTag", || Box::new(GitDeleteTag), None),
    ("git.pushTags", || Box::new(GitPushTags), None),
    ("git.addRemote", || Box::new(GitAddRemote), None),
    ("git.removeRemote", || Box::new(GitRemoveRemote), None),
    ("git.createWorktree", || Box::new(GitCreateWorktree), None),
    ("git.openWorktree", || Box::new(GitOpenWorktree), None),
    ("git.deleteWorktree", || Box::new(GitDeleteWorktree), None),
    ("workbench.action.editor.nextChange", || Box::new(NextChange), None),
    ("workbench.action.editor.previousChange", || Box::new(PreviousChange), None),
    ("workbench.action.compareEditor.nextChange", || Box::new(NextChange), None),
    ("workbench.action.compareEditor.previousChange", || Box::new(PreviousChange), None),
    ("toggle.diff.renderSideBySide", || Box::new(ToggleDiffInline), None),
    ("workbench.view.debug", || Box::new(ShowDebug), None),
    // F5 starts a session, or continues if stopped (in VS Code via a `when` clause).
    ("workbench.action.debug.start", || Box::new(DebugStart), None),
    ("workbench.action.debug.continue", || Box::new(DebugContinue), None),
    ("workbench.action.debug.stop", || Box::new(DebugStop), None),
    ("workbench.action.debug.restart", || Box::new(DebugRestart), None),
    ("workbench.action.debug.stepOver", || Box::new(DebugStepOver), None),
    ("workbench.action.debug.stepInto", || Box::new(DebugStepInto), None),
    ("workbench.action.debug.stepOut", || Box::new(DebugStepOut), None),
    ("workbench.action.debug.pause", || Box::new(DebugPause), None),
    ("workbench.action.debug.configure", || Box::new(OpenLaunchJson), None),
    ("workbench.debug.action.toggleRepl", || Box::new(ToggleDebugConsole), None),
    ("editor.debug.action.toggleBreakpoint", || Box::new(ToggleBreakpoint), None),
    ("workbench.view.extensions", || Box::new(ShowExtensions), None),
    ("claude-code.openInNewTab", || Box::new(OpenClaude), None),
    ("codex.openInNewTab", || Box::new(OpenCodex), None),
    ("codex.sidebar.open", || Box::new(OpenCodexSidebar), None),
    ("codex.showSessions", || Box::new(ShowCodexSessions), None),
    ("gemini.openInNewTab", || Box::new(OpenGemini), None),
    ("gemini.sidebar.open", || Box::new(OpenGeminiSidebar), None),
    ("gemini.showSessions", || Box::new(ShowGeminiSessions), None),
    ("claude-vscode.sidebar.open", || Box::new(OpenClaudeSidebar), None),
    ("claude-code.showSessions", || Box::new(ShowClaudeSessions), None),
    ("claude-vscode.focus", || Box::new(FocusClaude), None),
    ("claude-vscode.insertAtMention", || Box::new(InsertAtMention), Some("Editor")),
    // Not a VS Code extension command: terminal selection (or its screen) to the Claude Code input.
    ("claude-code.sendTerminalOutput", || Box::new(SendTerminalOutput), Some("Terminal")),
    ("workbench.action.toggleAuxiliaryBar", || Box::new(ToggleAuxiliaryBar), None),
    // Not a VS Code name (there it's `installVSIX`); the extension folder is copied as is.
    ("workbench.extensions.action.installFromFolder", || Box::new(InstallExtensionFromFolder), None),
    ("developer.reloadExtensions", || Box::new(ReloadExtensions), None),
];

/// Built-in keybindings (VS Code format, following VS Code on Windows).
const DEFAULT_KEYS: &[(&str, &str)] = &[
    ("ctrl+n", "workbench.action.files.newUntitledFile"),
    ("ctrl+o", "workbench.action.files.openFile"),
    ("ctrl+k ctrl+o", "workbench.action.files.openFolder"),
    ("ctrl+k f", "workbench.action.closeFolder"),
    ("ctrl+r", "workbench.action.openRecent"),
    ("ctrl+shift+n", "workbench.action.newWindow"),
    ("ctrl+p", "workbench.action.quickOpen"),
    ("ctrl+e", "workbench.action.quickOpen"),
    ("ctrl+shift+o", "workbench.action.gotoSymbol"),
    ("ctrl+shift+m", "workbench.actions.view.problems"),
    ("f8", "editor.action.marker.nextInFiles"),
    ("shift+f8", "editor.action.marker.prevInFiles"),
    ("ctrl+t", "workbench.action.showAllSymbols"),
    ("ctrl+g", "workbench.action.gotoLine"),
    ("ctrl+shift+p", "workbench.action.showCommands"),
    ("f1", "workbench.action.showCommands"),
    ("ctrl+,", "workbench.action.openSettings"),
    ("ctrl+k ctrl+s", "workbench.action.openGlobalKeybindingsFile"),
    ("ctrl+k ctrl+t", "workbench.action.selectTheme"),
    ("ctrl+b", "workbench.action.toggleSidebarVisibility"),
    ("ctrl+=", "workbench.action.zoomIn"),
    ("ctrl+-", "workbench.action.zoomOut"),
    ("ctrl+shift+e", "workbench.view.explorer"),
    ("ctrl+shift+g", "workbench.view.scm"),
    ("ctrl+k ctrl+alt+s", "git.stageSelectedRanges"),
    ("ctrl+k ctrl+r", "git.revertSelectedRanges"),
    ("alt+f3", "workbench.action.editor.nextChange"),
    ("shift+alt+f3", "workbench.action.editor.previousChange"),
    ("alt+f5", "workbench.action.compareEditor.nextChange"),
    ("shift+alt+f5", "workbench.action.compareEditor.previousChange"),
    ("ctrl+j", "workbench.action.togglePanel"),
    ("ctrl+`", "workbench.action.terminal.toggleTerminal"),
    ("ctrl+shift+`", "workbench.action.terminal.new"),
    ("ctrl+shift+5", "workbench.action.terminal.split"),
    ("ctrl+k ctrl+h", "workbench.action.output.toggleOutput"),
    ("ctrl+shift+f", "workbench.action.findInFiles"),
    ("ctrl+shift+h", "workbench.action.replaceInFiles"),
    ("ctrl+f", "actions.find"),
    ("ctrl+h", "editor.action.startFindReplaceAction"),
    ("f3", "editor.action.nextMatchFindAction"),
    ("shift+f3", "editor.action.previousMatchFindAction"),
    ("alt+c", "toggleFindCaseSensitive"),
    ("alt+w", "toggleFindWholeWord"),
    ("alt+r", "toggleFindRegex"),
    ("ctrl+shift+1", "editor.action.replaceOne"),
    ("ctrl+alt+enter", "editor.action.replaceAll"),
    ("ctrl+s", "workbench.action.files.save"),
    ("ctrl+shift+s", "workbench.action.files.saveAs"),
    ("ctrl+w", "workbench.action.closeActiveEditor"),
    ("ctrl+f4", "workbench.action.closeActiveEditor"),
    ("ctrl+tab", "workbench.action.nextEditorInGroup"),
    ("ctrl+shift+tab", "workbench.action.previousEditorInGroup"),
    ("ctrl+pagedown", "workbench.action.nextEditorInGroup"),
    ("ctrl+pageup", "workbench.action.previousEditorInGroup"),
    ("ctrl+\\", "workbench.action.splitEditor"),
    ("ctrl+k ctrl+\\", "workbench.action.splitEditorDown"),
    ("ctrl+k ctrl+right", "workbench.action.focusNextGroup"),
    ("ctrl+k ctrl+left", "workbench.action.focusPreviousGroup"),
    ("ctrl+1", "workbench.action.focusFirstEditorGroup"),
    ("ctrl+2", "workbench.action.focusSecondEditorGroup"),
    ("ctrl+3", "workbench.action.focusThirdEditorGroup"),
    ("left", "cursorLeft"),
    ("right", "cursorRight"),
    ("up", "cursorUp"),
    ("down", "cursorDown"),
    ("ctrl+left", "cursorWordLeft"),
    ("ctrl+right", "cursorWordRight"),
    ("home", "cursorHome"),
    ("end", "cursorEnd"),
    ("ctrl+home", "cursorTop"),
    ("ctrl+end", "cursorBottom"),
    ("pageup", "cursorPageUp"),
    ("pagedown", "cursorPageDown"),
    ("shift+left", "cursorLeftSelect"),
    ("shift+right", "cursorRightSelect"),
    ("shift+up", "cursorUpSelect"),
    ("shift+down", "cursorDownSelect"),
    ("ctrl+shift+left", "cursorWordLeftSelect"),
    ("ctrl+shift+right", "cursorWordRightSelect"),
    ("shift+home", "cursorHomeSelect"),
    ("shift+end", "cursorEndSelect"),
    ("ctrl+shift+home", "cursorTopSelect"),
    ("ctrl+shift+end", "cursorBottomSelect"),
    ("ctrl+a", "editor.action.selectAll"),
    ("ctrl+alt+up", "editor.action.insertCursorAbove"),
    ("ctrl+alt+down", "editor.action.insertCursorBelow"),
    ("ctrl+d", "editor.action.addSelectionToNextFindMatch"),
    ("ctrl+shift+l", "editor.action.selectHighlights"),
    ("alt+up", "editor.action.moveLinesUpAction"),
    ("alt+down", "editor.action.moveLinesDownAction"),
    ("shift+alt+up", "editor.action.copyLinesUpAction"),
    ("shift+alt+down", "editor.action.copyLinesDownAction"),
    ("ctrl+shift+k", "editor.action.deleteLines"),
    ("ctrl+l", "expandLineSelection"),
    ("ctrl+enter", "editor.action.insertLineAfter"),
    ("ctrl+shift+enter", "editor.action.insertLineBefore"),
    ("ctrl+]", "editor.action.indentLines"),
    ("ctrl+[", "editor.action.outdentLines"),
    ("shift+alt+a", "editor.action.blockComment"),
    ("ctrl+k ctrl+x", "editor.action.trimTrailingWhitespace"),
    ("ctrl+u", "cursorUndo"),
    ("ctrl+up", "scrollLineUp"),
    ("ctrl+down", "scrollLineDown"),
    ("escape", "removeSecondaryCursors"),
    ("backspace", "deleteLeft"),
    ("shift+backspace", "deleteLeft"),
    ("delete", "deleteRight"),
    ("ctrl+backspace", "deleteWordLeft"),
    ("ctrl+delete", "deleteWordRight"),
    ("enter", "type.newline"),
    ("shift+enter", "type.lineBreak"),
    ("tab", "tab"),
    ("shift+tab", "outdent"),
    ("ctrl+c", "editor.action.clipboardCopyAction"),
    ("ctrl+x", "editor.action.clipboardCutAction"),
    ("ctrl+v", "editor.action.clipboardPasteAction"),
    ("ctrl+z", "undo"),
    ("ctrl+y", "redo"),
    ("ctrl+shift+z", "redo"),
    ("ctrl+shift+[", "editor.fold"),
    ("ctrl+shift+]", "editor.unfold"),
    ("ctrl+k ctrl+0", "editor.foldAll"),
    ("ctrl+k ctrl+j", "editor.unfoldAll"),
    ("ctrl+shift+alt+up", "cursorColumnSelectUp"),
    ("ctrl+shift+alt+down", "cursorColumnSelectDown"),
    ("ctrl+shift+alt+left", "cursorColumnSelectLeft"),
    ("ctrl+shift+alt+right", "cursorColumnSelectRight"),
    ("ctrl+shift+alt+pageup", "cursorColumnSelectPageUp"),
    ("ctrl+shift+alt+pagedown", "cursorColumnSelectPageDown"),
    ("ctrl+k ctrl+l", "editor.toggleFold"),
    ("ctrl+k ctrl+[", "editor.foldRecursively"),
    ("ctrl+k ctrl+]", "editor.unfoldRecursively"),
    ("ctrl+k ctrl+1", "editor.foldLevel1"),
    ("ctrl+k ctrl+2", "editor.foldLevel2"),
    ("ctrl+k ctrl+3", "editor.foldLevel3"),
    ("ctrl+k ctrl+4", "editor.foldLevel4"),
    ("ctrl+k ctrl+5", "editor.foldLevel5"),
    ("ctrl+k ctrl+6", "editor.foldLevel6"),
    ("ctrl+k ctrl+7", "editor.foldLevel7"),
    ("ctrl+k ctrl+/", "editor.foldAllBlockComments"),
    ("ctrl+k ctrl+8", "editor.foldAllMarkerRegions"),
    ("ctrl+k ctrl+9", "editor.unfoldAllMarkerRegions"),
    ("ctrl+k ctrl+-", "editor.foldAllExcept"),
    ("ctrl+k ctrl+=", "editor.unfoldAllExcept"),
    ("ctrl+shift+\\", "editor.action.jumpToBracket"),
    ("shift+alt+right", "editor.action.smartSelect.expand"),
    ("shift+alt+left", "editor.action.smartSelect.shrink"),
    ("f12", "editor.action.revealDefinition"),
    ("ctrl+shift+f2", "editor.action.linkedEditing"),
    ("ctrl+f12", "editor.action.goToImplementation"),
    ("ctrl+k ctrl+i", "editor.action.showHover"),
    ("ctrl+space", "editor.action.triggerSuggest"),
    ("f2", "editor.action.rename"),
    ("shift+alt+f", "editor.action.formatDocument"),
    ("ctrl+k ctrl+f", "editor.action.formatSelection"),
    ("shift+f12", "editor.action.goToReferences"),
    ("ctrl+shift+space", "editor.action.triggerParameterHints"),
    ("ctrl+.", "editor.action.quickFix"),
    ("ctrl+/", "editor.action.commentLine"),
    ("alt+z", "editor.action.toggleWordWrap"),
    ("shift+alt+h", "editor.showCallHierarchy"),
    ("ctrl+shift+v", "markdown.showPreview"),
    ("ctrl+k v", "markdown.showPreviewToSide"),
    ("ctrl+b", "markdown.extension.editing.toggleBold"),
    ("ctrl+i", "markdown.extension.editing.toggleItalic"),
    ("alt+s", "markdown.extension.editing.toggleStrikethrough"),
    ("ctrl+shift+d", "workbench.view.debug"),
    ("f5", "workbench.action.debug.start"),
    ("shift+f5", "workbench.action.debug.stop"),
    ("ctrl+shift+f5", "workbench.action.debug.restart"),
    ("f10", "workbench.action.debug.stepOver"),
    ("f11", "workbench.action.debug.stepInto"),
    ("shift+f11", "workbench.action.debug.stepOut"),
    ("f6", "workbench.action.debug.pause"),
    ("f9", "editor.debug.action.toggleBreakpoint"),
    ("ctrl+shift+y", "workbench.debug.action.toggleRepl"),
    ("ctrl+shift+x", "workbench.view.extensions"),
    ("ctrl+escape", "claude-vscode.focus"),
    ("alt+k", "claude-vscode.insertAtMention"),
    ("alt+k", "claude-code.sendTerminalOutput"),
    ("ctrl+alt+b", "workbench.action.toggleAuxiliaryBar"),
];

/// Built-in keybindings that only apply in specific GPUI contexts (key, command, context).
/// Enter/↑/↓/Esc in find bar and picker inputs aren't needed here: their editor actions aren't
/// handled by single-line inputs, so they bubble up to the find bar/picker.
const CONTEXT_KEYS: &[(&str, &str, &str)] = &[
    ("shift+enter", "editor.action.previousMatchFindAction", "FindBar"),
    // The peek panel has no text input, so its navigation keys are bound to its own context.
    ("up", "cursorUp", "Peek"),
    ("down", "cursorDown", "Peek"),
    ("enter", "type.newline", "Peek"),
    ("escape", "removeSecondaryCursors", "Peek"),
    // Explorer: navigation, selection, and file operations via the same editor actions.
    ("up", "cursorUp", "Explorer"),
    ("down", "cursorDown", "Explorer"),
    ("shift+up", "cursorUpSelect", "Explorer"),
    ("shift+down", "cursorDownSelect", "Explorer"),
    ("left", "cursorLeft", "Explorer"),
    ("right", "cursorRight", "Explorer"),
    ("home", "cursorHome", "Explorer"),
    ("end", "cursorEnd", "Explorer"),
    ("enter", "type.newline", "Explorer"),
    ("escape", "removeSecondaryCursors", "Explorer"),
    ("ctrl+a", "editor.action.selectAll", "Explorer"),
    ("ctrl+c", "editor.action.clipboardCopyAction", "Explorer"),
    ("ctrl+x", "editor.action.clipboardCutAction", "Explorer"),
    ("ctrl+v", "editor.action.clipboardPasteAction", "Explorer"),
    ("ctrl+z", "undo", "Explorer"),
    ("ctrl+y", "redo", "Explorer"),
    ("ctrl+shift+z", "redo", "Explorer"),
    ("delete", "deleteRight", "Explorer"),
    ("shift+delete", "deleteFile", "Explorer"),
    ("f2", "editor.action.rename", "Explorer"),
    // Markdown Preview text selection.
    ("ctrl+c", "editor.action.clipboardCopyAction", "MarkdownPreview"),
    ("ctrl+a", "editor.action.selectAll", "MarkdownPreview"),
    ("ctrl+shift+v", "markdown.showSource", "MarkdownPreview"),
    // Claude Code transcript text selection.
    ("ctrl+c", "editor.action.clipboardCopyAction", "ClaudeTranscript"),
    ("ctrl+a", "editor.action.selectAll", "ClaudeTranscript"),
];

/// GPUI context names that may be used as `when` in keybindings.json.
const KNOWN_CONTEXTS: &[&str] = &["ClaudeTranscript", "Editor", "Explorer", "FindBar", "MarkdownPreview", "Peek", "Picker", "ProjectSearch", "Terminal"];

/// Commands shown in the command palette along with their titles.
pub(crate) const PALETTE: &[(&str, &str)] = &[
    ("workbench.action.files.newUntitledFile", "File: New File"),
    ("workbench.action.files.openFile", "File: Open File…"),
    ("workbench.action.files.openFolder", "File: Open Folder…"),
    ("workbench.action.closeFolder", "File: Close Folder"),
    ("workbench.action.openRecent", "File: Open Recent…"),
    ("workbench.trust.manage", "Workspaces: Manage Workspace Trust"),
    ("workbench.action.newWindow", "New Window"),
    ("workbench.action.files.save", "File: Save"),
    ("workbench.action.files.saveAs", "File: Save As…"),
    ("workbench.action.closeActiveEditor", "View: Close Editor"),
    ("tubruk.toggleTabLock", "View: Lock/Unlock Tab"),
    ("workbench.action.quickOpen", "Go to File…"),
    ("workbench.action.gotoSymbol", "Go to Symbol in Editor…"),
    ("workbench.action.showAllSymbols", "Go to Symbol in Workspace…"),
    ("workbench.action.gotoLine", "Go to Line/Column…"),
    ("workbench.action.openSettings", "Preferences: Open Settings"),
    ("workbench.action.openSettingsJson", "Preferences: Open Settings (JSON)"),
    ("workbench.action.openGlobalKeybindingsFile", "Preferences: Open Keybindings (JSON)"),
    ("workbench.action.selectTheme", "Preferences: Color Theme"),
    ("workbench.action.toggleSidebarVisibility", "View: Toggle Sidebar Visibility"),
    ("workbench.action.zoomIn", "View: Zoom In"),
    ("workbench.action.zoomOut", "View: Zoom Out"),
    ("workbench.action.zoomReset", "View: Reset Zoom"),
    ("workbench.view.explorer", "View: Explorer"),
    ("workbench.action.togglePanel", "View: Toggle Panel Visibility"),
    ("workbench.action.toggleMaximizedPanel", "View: Toggle Maximized Panel"),
    ("workbench.action.terminal.toggleTerminal", "Terminal: Toggle Terminal"),
    ("workbench.action.terminal.new", "Terminal: New Terminal"),
    ("workbench.action.terminal.kill", "Terminal: Kill the Active Terminal"),
    ("workbench.action.terminal.split", "Terminal: Split Terminal"),
    ("workbench.action.terminal.newWithProfile", "Terminal: New Terminal with Profile…"),
    ("workbench.action.terminal.selectDefaultShell", "Terminal: Select Default Profile"),
    ("workbench.action.output.toggleOutput", "View: Output"),
    ("workbench.actions.view.problems", "View: Problems"),
    ("editor.action.marker.nextInFiles", "Go to Next Problem in Files (Error, Warning, Info)"),
    ("editor.action.marker.prevInFiles", "Go to Previous Problem in Files (Error, Warning, Info)"),
    ("workbench.action.findInFiles", "Search: Find in Files"),
    ("workbench.action.replaceInFiles", "Search: Replace in Files"),
    ("actions.find", "Find in Editor"),
    ("editor.action.startFindReplaceAction", "Replace in Editor"),
    ("workbench.action.splitEditorRight", "View: Split Editor Right"),
    ("workbench.action.splitEditorDown", "View: Split Editor Down"),
    ("workbench.action.nextEditorInGroup", "View: Next Editor"),
    ("workbench.action.previousEditorInGroup", "View: Previous Editor"),
    ("workbench.action.focusNextGroup", "View: Focus Next Group"),
    ("workbench.action.focusPreviousGroup", "View: Focus Previous Group"),
    ("editor.action.selectAll", "Select All"),
    ("editor.action.smartSelect.expand", "Expand Selection"),
    ("editor.action.smartSelect.shrink", "Shrink Selection"),
    ("editor.action.addSelectionToNextFindMatch", "Add Selection To Next Find Match"),
    ("editor.action.selectHighlights", "Select All Occurrences of Find Match"),
    ("editor.action.moveLinesUpAction", "Move Line Up"),
    ("editor.action.moveLinesDownAction", "Move Line Down"),
    ("editor.action.copyLinesUpAction", "Copy Line Up"),
    ("editor.action.copyLinesDownAction", "Copy Line Down"),
    ("editor.action.deleteLines", "Delete Line"),
    ("expandLineSelection", "Expand Line Selection"),
    ("editor.action.insertLineAfter", "Insert Line Below"),
    ("editor.action.insertLineBefore", "Insert Line Above"),
    ("editor.action.indentLines", "Indent Line"),
    ("editor.action.outdentLines", "Outdent Line"),
    ("editor.action.blockComment", "Toggle Block Comment"),
    ("editor.action.transformToUppercase", "Transform to Uppercase"),
    ("editor.action.transformToLowercase", "Transform to Lowercase"),
    ("editor.action.transformToTitlecase", "Transform to Title Case"),
    ("editor.action.transformToSnakecase", "Transform to Snake Case"),
    ("editor.action.transformToCamelcase", "Transform to Camel Case"),
    ("editor.action.transformToPascalcase", "Transform to Pascal Case"),
    ("editor.action.transformToKebabcase", "Transform to Kebab Case"),
    ("editor.action.reverseLines", "Reverse Lines"),
    ("editor.action.removeDuplicateLines", "Delete Duplicate Lines"),
    ("editor.action.duplicateSelection", "Duplicate Selection"),
    ("editor.action.sortLinesAscending", "Sort Lines Ascending"),
    ("editor.action.sortLinesDescending", "Sort Lines Descending"),
    ("editor.action.joinLines", "Join Lines"),
    ("editor.action.trimTrailingWhitespace", "Trim Trailing Whitespace"),
    ("cursorUndo", "Cursor Undo"),
    ("editor.fold", "Fold"),
    ("editor.unfold", "Unfold"),
    ("editor.foldAll", "Fold All"),
    ("editor.unfoldAll", "Unfold All"),
    ("editor.toggleFold", "Toggle Fold"),
    ("editor.foldRecursively", "Fold Recursively"),
    ("editor.unfoldRecursively", "Unfold Recursively"),
    ("editor.foldLevel1", "Fold Level 1"),
    ("editor.foldLevel2", "Fold Level 2"),
    ("editor.foldLevel3", "Fold Level 3"),
    ("editor.foldLevel4", "Fold Level 4"),
    ("editor.foldLevel5", "Fold Level 5"),
    ("editor.foldLevel6", "Fold Level 6"),
    ("editor.foldLevel7", "Fold Level 7"),
    ("editor.foldAllBlockComments", "Fold All Block Comments"),
    ("editor.foldAllMarkerRegions", "Fold All Regions"),
    ("editor.unfoldAllMarkerRegions", "Unfold All Regions"),
    ("editor.foldAllExcept", "Fold All Except Selected"),
    ("editor.unfoldAllExcept", "Unfold All Except Selected"),
    ("editor.action.jumpToBracket", "Go to Bracket"),
    ("editor.action.revealDefinition", "Go to Definition"),
    ("editor.action.linkedEditing", "Start Linked Editing"),
    ("editor.action.revealDeclaration", "Go to Declaration"),
    ("editor.action.goToTypeDefinition", "Go to Type Definition"),
    ("editor.action.goToImplementation", "Go to Implementations"),
    ("editor.action.showHover", "Show Hover"),
    ("editor.action.inspectTMScopes", "Developer: Inspect Editor Tokens and Scopes"),
    ("editor.action.triggerSuggest", "Trigger Suggest"),
    ("editor.action.rename", "Rename Symbol"),
    ("editor.action.formatDocument", "Format Document"),
    ("editor.action.formatSelection", "Format Selection"),
    ("editor.action.goToReferences", "Go to References"),
    ("editor.action.triggerParameterHints", "Trigger Parameter Hints"),
    ("editor.action.quickFix", "Quick Fix…"),
    ("editor.action.commentLine", "Toggle Line Comment"),
    ("editor.action.toggleWordWrap", "View: Toggle Word Wrap"),
    ("editor.showCallHierarchy", "Calls: Show Call Hierarchy"),
    ("editor.showTypeHierarchy", "Types: Show Type Hierarchy"),
    ("workbench.action.localHistory.restoreViaPicker", "Local History: Find Entry to Restore"),
    ("markdown.showPreview", "Markdown/SVG: Open Preview"),
    ("markdown.showPreviewToSide", "Markdown/SVG: Open Preview to the Side"),
    ("markdown.showSource", "Markdown/SVG: Show Source"),
    ("markdown.extension.editing.toggleBold", "Markdown: Toggle Bold"),
    ("markdown.extension.editing.toggleItalic", "Markdown: Toggle Italic"),
    ("markdown.extension.editing.toggleStrikethrough", "Markdown: Toggle Strikethrough"),
    ("update.checkForUpdates", "Update: Check for Updates…"),
    ("workbench.action.showAboutDialog", "Help: About"),
    ("update.restartToUpdate", "Update: Restart to Update"),
    ("workbench.action.openSnippets", "Snippets: Configure Snippets"),
    ("tubruk.pets.manage", "Pets: Manage Pets"),
    ("tubruk.media.playPause", "Media: Play/Pause"),
    ("tubruk.media.next", "Media: Next Track"),
    ("tubruk.media.previous", "Media: Previous Track"),
    ("languageServer.restart", "Language Server: Restart"),
    ("workbench.view.scm", "View: Source Control"),
    ("git.commit", "Git: Commit"),
    ("git.refresh", "Git: Refresh"),
    ("git.stageAll", "Git: Stage All Changes"),
    ("git.unstageAll", "Git: Unstage All Changes"),
    ("git.stage", "Git: Stage This File"),
    ("git.unstage", "Git: Unstage This File"),
    ("git.fetch", "Git: Fetch"),
    ("git.pull", "Git: Pull"),
    ("git.push", "Git: Push"),
    ("git.sync", "Git: Sync"),
    ("git.publish", "Git: Publish Branch…"),
    ("git.checkout", "Git: Checkout to…"),
    ("git.branch", "Git: Create Branch…"),
    ("git.deleteBranch", "Git: Delete Branch…"),
    ("git.renameBranch", "Git: Rename Branch…"),
    ("git.stageSelectedRanges", "Git: Stage Selected Ranges"),
    ("git.revertSelectedRanges", "Git: Revert Selected Ranges"),
    ("git.mergeAbort", "Git: Abort Merge / Rebase"),
    ("git.stageAllMerge", "Git: Stage All Merge Changes"),
    ("git.stash", "Git: Stash"),
    ("git.stashIncludeUntracked", "Git: Stash (Include Untracked)"),
    ("git.stashStaged", "Git: Stash Staged"),
    ("git.stashApply", "Git: Apply Stash…"),
    ("git.stashApplyLatest", "Git: Apply Latest Stash"),
    ("git.stashPop", "Git: Pop Stash…"),
    ("git.stashPopLatest", "Git: Pop Latest Stash"),
    ("git.stashDrop", "Git: Drop Stash…"),
    ("git.stashView", "Git: View Stash…"),
    ("git.undoCommit", "Git: Undo Last Commit"),
    ("git.showOutput", "Git: Show Git Output"),
    ("git.viewFileHistory", "Git: View File History"),
    ("git.init", "Git: Initialize Repository"),
    ("git.clone", "Git: Clone"),
    ("github.signIn", "GitHub: Sign In"),
    ("github.signOut", "GitHub: Sign Out"),
    ("github.publish", "Publish to GitHub"),
    ("gitlab.signIn", "GitLab: Sign In"),
    ("gitlab.signOut", "GitLab: Sign Out"),
    ("gitlab.publish", "Publish to GitLab"),
    ("git.openRepository", "Git: Open Repository"),
    ("git.close", "Git: Close Repository"),
    ("git.createTag", "Git: Create Tag"),
    ("git.deleteTag", "Git: Delete Tag"),
    ("git.pushTags", "Git: Push Tags"),
    ("git.addRemote", "Git: Add Remote…"),
    ("git.removeRemote", "Git: Remove Remote"),
    ("git.createWorktree", "Git: Create Worktree…"),
    ("git.openWorktree", "Git: Open Worktree…"),
    ("git.deleteWorktree", "Git: Delete Worktree…"),
    ("workbench.action.editor.nextChange", "Go to Next Change"),
    ("workbench.action.editor.previousChange", "Go to Previous Change"),
    ("workbench.action.compareEditor.nextChange", "Compare: Go to Next Change"),
    ("workbench.action.compareEditor.previousChange", "Compare: Go to Previous Change"),
    ("toggle.diff.renderSideBySide", "View: Toggle Inline View"),
    ("workbench.view.debug", "View: Show Run and Debug"),
    ("workbench.action.debug.start", "Debug: Start Debugging"),
    ("workbench.action.debug.continue", "Debug: Continue"),
    ("workbench.action.debug.stop", "Debug: Stop"),
    ("workbench.action.debug.restart", "Debug: Restart"),
    ("workbench.action.debug.stepOver", "Debug: Step Over"),
    ("workbench.action.debug.stepInto", "Debug: Step Into"),
    ("workbench.action.debug.stepOut", "Debug: Step Out"),
    ("workbench.action.debug.pause", "Debug: Pause"),
    ("workbench.action.debug.configure", "Debug: Open launch.json"),
    ("workbench.debug.action.toggleRepl", "View: Toggle Debug Console"),
    ("editor.debug.action.toggleBreakpoint", "Debug: Toggle Breakpoint"),
    ("workbench.view.extensions", "View: Show Extensions"),
    ("claude-code.openInNewTab", "Claude Code: Open in New Tab"),
    ("codex.openInNewTab", "Codex: Open in New Tab"),
    ("codex.sidebar.open", "Codex: Open in Side Bar"),
    ("codex.showSessions", "Codex: Show Sessions"),
    ("gemini.openInNewTab", "Gemini: Open in New Tab"),
    ("gemini.sidebar.open", "Gemini: Open in Side Bar"),
    ("gemini.showSessions", "Gemini: Show Sessions"),
    ("claude-vscode.sidebar.open", "Claude Code: Open in Side Bar"),
    ("claude-code.showSessions", "Claude Code: Show Sessions"),
    ("claude-vscode.focus", "Claude Code: Focus Input"),
    ("claude-vscode.insertAtMention", "Claude Code: Insert @-Mention Reference"),
    ("claude-code.sendTerminalOutput", "Claude Code: Send Terminal Output"),
    ("workbench.action.toggleAuxiliaryBar", "View: Toggle Secondary Side Bar Visibility"),
    ("undo", "Undo"),
    ("redo", "Redo"),
];

/// One menu row: label and command name, or `None` for a separator.
pub(crate) type MenuItem = Option<(&'static str, &'static str)>;

/// Menu bar contents in the titlebar. Actions and shortcuts come from COMMANDS and the active keymap.
pub(crate) const MENUS: &[(&str, &[MenuItem])] = &[
    (
        "File",
        &[
            Some(("New File", "workbench.action.files.newUntitledFile")),
            Some(("New Window", "workbench.action.newWindow")),
            None,
            Some(("Open File…", "workbench.action.files.openFile")),
            Some(("Open Folder…", "workbench.action.files.openFolder")),
            Some(("Open Recent…", "workbench.action.openRecent")),
            None,
            Some(("Save", "workbench.action.files.save")),
            Some(("Save As…", "workbench.action.files.saveAs")),
            Some(("Local History…", "workbench.action.localHistory.restoreViaPicker")),
            None,
            Some(("Settings", "workbench.action.openSettings")),
            Some(("Settings (JSON)", "workbench.action.openSettingsJson")),
            Some(("Keybindings (JSON)", "workbench.action.openGlobalKeybindingsFile")),
            Some(("Snippets", "workbench.action.openSnippets")),
            Some(("Color Theme…", "workbench.action.selectTheme")),
            None,
            Some(("Close Editor", "workbench.action.closeActiveEditor")),
            Some(("Close Folder", "workbench.action.closeFolder")),
        ],
    ),
    (
        "Edit",
        &[
            Some(("Undo", "undo")),
            Some(("Redo", "redo")),
            None,
            Some(("Cut", "editor.action.clipboardCutAction")),
            Some(("Copy", "editor.action.clipboardCopyAction")),
            Some(("Paste", "editor.action.clipboardPasteAction")),
            None,
            Some(("Find", "actions.find")),
            Some(("Replace", "editor.action.startFindReplaceAction")),
            None,
            Some(("Toggle Line Comment", "editor.action.commentLine")),
            Some(("Toggle Block Comment", "editor.action.blockComment")),
            Some(("Format Document", "editor.action.formatDocument")),
            Some(("Rename Symbol", "editor.action.rename")),
            Some(("Quick Fix…", "editor.action.quickFix")),
            None,
            Some(("Find in Files", "workbench.action.findInFiles")),
            Some(("Replace in Files", "workbench.action.replaceInFiles")),
        ],
    ),
    (
        "Selection",
        &[
            Some(("Select All", "editor.action.selectAll")),
            Some(("Expand Selection", "editor.action.smartSelect.expand")),
            Some(("Shrink Selection", "editor.action.smartSelect.shrink")),
            Some(("Expand Line Selection", "expandLineSelection")),
            None,
            Some(("Copy Line Up", "editor.action.copyLinesUpAction")),
            Some(("Copy Line Down", "editor.action.copyLinesDownAction")),
            Some(("Move Line Up", "editor.action.moveLinesUpAction")),
            Some(("Move Line Down", "editor.action.moveLinesDownAction")),
            Some(("Duplicate Selection", "editor.action.duplicateSelection")),
            None,
            Some(("Add Cursor Above", "editor.action.insertCursorAbove")),
            Some(("Add Cursor Below", "editor.action.insertCursorBelow")),
            Some(("Add Next Occurrence", "editor.action.addSelectionToNextFindMatch")),
            Some(("Select All Occurrences", "editor.action.selectHighlights")),
            None,
            Some(("Go to Bracket", "editor.action.jumpToBracket")),
        ],
    ),
    (
        "View",
        &[
            Some(("Command Palette…", "workbench.action.showCommands")),
            Some(("Color Theme…", "workbench.action.selectTheme")),
            None,
            Some(("Explorer", "workbench.view.explorer")),
            Some(("Find", "workbench.action.findInFiles")),
            Some(("Source Control", "workbench.view.scm")),
            Some(("Run and Debug", "workbench.view.debug")),
            Some(("Extensions", "workbench.view.extensions")),
            Some(("Sidebar", "workbench.action.toggleSidebarVisibility")),
            Some(("Secondary Side Bar", "workbench.action.toggleAuxiliaryBar")),
            Some(("Panel", "workbench.action.togglePanel")),
            Some(("Problems", "workbench.actions.view.problems")),
            Some(("Output", "workbench.action.output.toggleOutput")),
            Some(("Debug Console", "workbench.debug.action.toggleRepl")),
            None,
            Some(("Zoom In", "workbench.action.zoomIn")),
            Some(("Zoom Out", "workbench.action.zoomOut")),
            Some(("Reset Zoom", "workbench.action.zoomReset")),
            None,
            Some(("Word Wrap", "editor.action.toggleWordWrap")),
            None,
            Some(("Split Editor Right", "workbench.action.splitEditorRight")),
            Some(("Split Editor Down", "workbench.action.splitEditorDown")),
            None,
            Some(("Fold All", "editor.foldAll")),
            Some(("Unfold All", "editor.unfoldAll")),
        ],
    ),
    (
        "Go",
        &[
            Some(("Go to File…", "workbench.action.quickOpen")),
            Some(("Go to Symbol in Workspace…", "workbench.action.showAllSymbols")),
            None,
            Some(("Go to Symbol in Editor…", "workbench.action.gotoSymbol")),
            Some(("Go to Line/Column…", "workbench.action.gotoLine")),
            Some(("Go to Definition", "editor.action.revealDefinition")),
            Some(("Go to Declaration", "editor.action.revealDeclaration")),
            Some(("Go to Type Definition", "editor.action.goToTypeDefinition")),
            Some(("Go to Implementations", "editor.action.goToImplementation")),
            Some(("Go to References", "editor.action.goToReferences")),
            Some(("Show Call Hierarchy", "editor.showCallHierarchy")),
            Some(("Show Type Hierarchy", "editor.showTypeHierarchy")),
            None,
            Some(("Next Problem", "editor.action.marker.nextInFiles")),
            Some(("Previous Problem", "editor.action.marker.prevInFiles")),
            None,
            Some(("Next Editor", "workbench.action.nextEditorInGroup")),
            Some(("Previous Editor", "workbench.action.previousEditorInGroup")),
            None,
            Some(("Next Group", "workbench.action.focusNextGroup")),
            Some(("Previous Group", "workbench.action.focusPreviousGroup")),
        ],
    ),
    (
        "Run",
        &[
            Some(("Start Debugging", "workbench.action.debug.start")),
            Some(("Stop Debugging", "workbench.action.debug.stop")),
            Some(("Restart Debugging", "workbench.action.debug.restart")),
            None,
            Some(("Open Configurations", "workbench.action.debug.configure")),
            None,
            Some(("Step Over", "workbench.action.debug.stepOver")),
            Some(("Step Into", "workbench.action.debug.stepInto")),
            Some(("Step Out", "workbench.action.debug.stepOut")),
            Some(("Continue", "workbench.action.debug.continue")),
            Some(("Pause", "workbench.action.debug.pause")),
            None,
            Some(("Toggle Breakpoint", "editor.debug.action.toggleBreakpoint")),
        ],
    ),
    (
        "Terminal",
        &[
            Some(("New Terminal", "workbench.action.terminal.new")),
            Some(("Split Terminal", "workbench.action.terminal.split")),
            Some(("Kill Terminal", "workbench.action.terminal.kill")),
            Some(("Toggle Terminal", "workbench.action.terminal.toggleTerminal")),
        ],
    ),
    (
        "Help",
        &[
            Some(("Check for Updates…", "update.checkForUpdates")),
            Some(("Restart to Update", "update.restartToUpdate")),
            None,
            Some(("About Tubruk", "workbench.action.showAboutDialog")),
        ],
    ),
];

pub(crate) fn command_action(name: &str) -> Option<ActionFn> {
    COMMANDS.iter().find(|(n, ..)| *n == name).map(|(_, action, _)| *action)
}

/// Keybinding context of a command (e.g. `Editor`), `None` for global commands.
pub(crate) fn command_context(name: &str) -> Option<&'static str> {
    COMMANDS.iter().find(|(n, ..)| *n == name).and_then(|(.., context)| *context)
}

/// Default macOS keybindings that aren't just Ctrl → Cmd from [`DEFAULT_KEYS`], following VS Code on
/// macOS: commands here use this list instead of all their Windows keys. An empty list =
/// no default shortcut (Ctrl+↑/↓ belong to Mission Control).
const MAC_KEYS: &[(&str, &[&str])] = &[
    ("workbench.action.openRecent", &["ctrl+r"]),
    ("workbench.action.quickOpen", &["cmd+p"]),
    ("workbench.action.gotoLine", &["ctrl+g"]),
    ("workbench.view.scm", &["ctrl+shift+g"]),
    ("workbench.action.terminal.toggleTerminal", &["ctrl+`"]),
    ("workbench.action.terminal.new", &["ctrl+shift+`"]),
    // Cmd+Shift+5 = the macOS screenshot tool.
    ("workbench.action.terminal.split", &["ctrl+shift+5"]),
    ("editor.action.nextMatchFindAction", &["cmd+g", "f3"]),
    ("editor.action.previousMatchFindAction", &["cmd+shift+g", "shift+f3"]),
    ("editor.action.startFindReplaceAction", &["cmd+alt+f"]),
    ("toggleFindCaseSensitive", &["cmd+alt+c"]),
    ("toggleFindWholeWord", &["cmd+alt+w"]),
    ("toggleFindRegex", &["cmd+alt+r"]),
    ("workbench.action.closeActiveEditor", &["cmd+w"]),
    ("workbench.action.nextEditorInGroup", &["ctrl+tab", "cmd+alt+right", "cmd+shift+]"]),
    ("workbench.action.previousEditorInGroup", &["ctrl+shift+tab", "cmd+alt+left", "cmd+shift+["]),
    ("cursorWordLeft", &["alt+left"]),
    ("cursorWordRight", &["alt+right"]),
    ("cursorWordLeftSelect", &["shift+alt+left"]),
    ("cursorWordRightSelect", &["shift+alt+right"]),
    ("cursorHome", &["home", "cmd+left"]),
    ("cursorEnd", &["end", "cmd+right"]),
    ("cursorHomeSelect", &["shift+home", "shift+cmd+left"]),
    ("cursorEndSelect", &["shift+end", "shift+cmd+right"]),
    ("cursorTop", &["cmd+up", "cmd+home"]),
    ("cursorBottom", &["cmd+down", "cmd+end"]),
    ("cursorTopSelect", &["shift+cmd+up", "shift+cmd+home"]),
    ("cursorBottomSelect", &["shift+cmd+down", "shift+cmd+end"]),
    ("scrollLineUp", &[]),
    ("scrollLineDown", &[]),
    ("deleteWordLeft", &["alt+backspace"]),
    ("deleteWordRight", &["alt+delete"]),
    ("redo", &["cmd+shift+z"]),
    ("editor.fold", &["cmd+alt+["]),
    ("editor.unfold", &["cmd+alt+]"]),
    ("editor.action.smartSelect.expand", &["ctrl+shift+cmd+right"]),
    ("editor.action.smartSelect.shrink", &["ctrl+shift+cmd+left"]),
    // Cmd+Space = Spotlight.
    ("editor.action.triggerSuggest", &["ctrl+space"]),
];

/// macOS keys on top of [`DEFAULT_KEYS`] and [`CONTEXT_KEYS`]: the system-wide text editing keys (Ctrl+A/E/K/...)
/// and Finder-style explorer keys, like VS Code on macOS. Later entries win, so these override the shared ones.
const MAC_EXTRA_KEYS: &[(&str, &str, Option<&str>)] = &[
    ("cmd+backspace", "deleteAllLeft", None),
    ("cmd+delete", "deleteAllRight", None),
    ("ctrl+k", "deleteAllRight", None),
    ("ctrl+a", "cursorHome", None),
    ("ctrl+e", "cursorEnd", None),
    ("ctrl+shift+a", "cursorHomeSelect", None),
    ("ctrl+shift+e", "cursorEndSelect", None),
    ("ctrl+b", "cursorLeft", None),
    ("ctrl+f", "cursorRight", None),
    ("ctrl+p", "cursorUp", None),
    ("ctrl+n", "cursorDown", None),
    ("ctrl+h", "deleteLeft", None),
    ("ctrl+d", "deleteRight", None),
    ("enter", "editor.action.rename", Some("Explorer")),
    ("cmd+down", "type.newline", Some("Explorer")),
    ("cmd+backspace", "deleteRight", Some("Explorer")),
    ("cmd+alt+backspace", "deleteFile", Some("Explorer")),
];

/// Primary modifier prefix in UI text: `Ctrl+` (Windows/Linux) or `⌘` (macOS), e.g. "⌘Enter".
pub(crate) fn secondary_prefix() -> &'static str {
    if platform::MACOS { "⌘" } else { "Ctrl+" }
}

pub fn default_keybindings() -> Vec<Keybinding> {
    keybindings_for(platform::MACOS)
}

/// Default keybindings for Windows/Linux, or macOS (`mac`): Ctrl → Cmd except [`MAC_KEYS`].
fn keybindings_for(mac: bool) -> Vec<Keybinding> {
    let plain = DEFAULT_KEYS.iter().map(|(key, command)| (*key, *command, None));
    let contextual = CONTEXT_KEYS.iter().map(|(key, command, when)| (*key, *command, Some(*when)));
    let mut out = Vec::new();
    let mut overridden: Vec<(&str, Option<&str>)> = Vec::new();
    for (key, command, when) in plain.chain(contextual) {
        let binding = |key: String| Keybinding { key, command: command.to_string(), when: when.map(str::to_string) };
        if !mac {
            out.push(binding(key.to_string()));
        } else if when.is_some() && !key.contains("ctrl") {
            // Context keys without Ctrl (Shift+Enter in the find bar) are the same on macOS.
            out.push(binding(key.to_string()));
        } else if let Some((_, keys)) = MAC_KEYS.iter().find(|(c, _)| *c == command) {
            // Commands with several Windows keys: their macOS keys are added only once.
            if !overridden.contains(&(command, when)) {
                overridden.push((command, when));
                out.extend(keys.iter().map(|k| binding(k.to_string())));
            }
        } else {
            out.push(binding(ctrl_to_cmd(key)));
        }
    }
    if mac {
        out.extend(MAC_EXTRA_KEYS.iter().map(|(key, command, when)| Keybinding { key: key.to_string(), command: command.to_string(), when: when.map(str::to_string) }));
    }
    out
}

/// `ctrl+k ctrl+s` → `cmd+k cmd+s`.
fn ctrl_to_cmd(key: &str) -> String {
    key.split(' ')
        .map(|chord| chord.split('+').map(|part| if part == "ctrl" { "cmd" } else { part }).collect::<Vec<_>>().join("+"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Convert VS Code-format keybindings to GPUI. Unknown commands are skipped and
/// their names returned so they can be reported.
pub fn gpui_keybindings(bindings: &[Keybinding], cx: &App) -> (Vec<KeyBinding>, Vec<String>) {
    let mut out = Vec::new();
    let mut unknown = Vec::new();
    for b in bindings {
        let Some((_, action, context)) = COMMANDS.iter().find(|(name, ..)| *name == b.command) else {
            unknown.push(b.command.clone());
            continue;
        };
        // ponytail: VS Code `when` clauses aren't translated yet; only our own context names
        // (KNOWN_CONTEXTS) are used, otherwise the context is taken from the COMMANDS table.
        let when = b.when.as_deref().filter(|w| KNOWN_CONTEXTS.contains(w));
        let predicate = when.or(*context).map(|c| KeyBindingContextPredicate::parse(c).unwrap().into());
        match KeyBinding::load(&b.gpui_keystrokes(), action(), predicate, false, None, cx) {
            Ok(k) => out.push(k),
            Err(_) => unknown.push(format!("{} ({})", b.command, b.key)),
        }
    }
    (out, unknown)
}

/// Keeps the mouse cursor `style` over the whole window while drawn, for the duration of a drag. Takes no space.
pub(crate) fn hold_cursor(style: gpui::CursorStyle) -> impl gpui::IntoElement {
    use gpui::Styled;
    gpui::canvas(|_, _, _| {}, move |_, _, window, _| window.set_window_cursor_style(style)).absolute().size_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keys_refer_to_known_commands() {
        for (key, command) in DEFAULT_KEYS {
            assert!(command_action(command).is_some(), "{key} → {command} is not in COMMANDS");
        }
        for (key, command, context) in CONTEXT_KEYS {
            assert!(command_action(command).is_some(), "{key} → {command} is not in COMMANDS");
            assert!(KNOWN_CONTEXTS.contains(context));
        }
        for (command, _) in PALETTE {
            assert!(command_action(command).is_some(), "palette: {command} is not in COMMANDS");
        }
        for (menu, items) in MENUS {
            for (_, command) in items.iter().flatten() {
                assert!(command_action(command).is_some(), "menu {menu}: {command} is not in COMMANDS");
            }
        }
        for (command, _) in MAC_KEYS {
            assert!(DEFAULT_KEYS.iter().any(|(_, c)| c == command), "MAC_KEYS: {command} is not in DEFAULT_KEYS");
        }
        for (key, command, context) in MAC_EXTRA_KEYS {
            assert!(command_action(command).is_some(), "{key} → {command} is not in COMMANDS");
            assert!(context.is_none_or(|c| KNOWN_CONTEXTS.contains(&c)));
        }
    }

    #[test]
    fn mac_keymap_uses_cmd() {
        let keys = |mac: bool, command: &str, when: Option<&str>| -> Vec<String> {
            keybindings_for(mac).into_iter().filter(|b| b.command == command && b.when.as_deref() == when).map(|b| b.key).collect()
        };
        assert_eq!(keys(false, "workbench.action.files.save", None), ["ctrl+s"]);
        assert_eq!(keys(true, "workbench.action.files.save", None), ["cmd+s"]);
        assert_eq!(keys(true, "workbench.action.openGlobalKeybindingsFile", None), ["cmd+k cmd+s"], "chord");
        assert_eq!(keys(true, "redo", None), ["cmd+shift+z"], "two Windows keys → one macOS key");
        assert_eq!(keys(true, "cursorWordLeft", None), ["alt+left"]);
        assert!(keys(true, "scrollLineUp", None).is_empty());
        assert_eq!(keys(true, "editor.action.clipboardCopyAction", Some("MarkdownPreview")), ["cmd+c"], "context is kept");
        assert!(keybindings_for(true).iter().all(|b| !b.key.contains("ctrl+") || MAC_KEYS.iter().any(|(c, k)| *c == b.command && k.contains(&b.key.as_str()))
            || MAC_EXTRA_KEYS.iter().any(|(k, c, _)| *c == b.command && *k == b.key)));
        assert_eq!(keys(true, "editor.action.previousMatchFindAction", Some("FindBar")), ["shift+enter"], "context keys survive MAC_KEYS");
        assert_eq!(keys(true, "redo", Some("Explorer")), ["cmd+shift+z"]);
        // Windows/Linux get exactly the two shared tables, nothing from the macOS ones.
        let shared = DEFAULT_KEYS.iter().map(|(k, c)| (*k, *c)).chain(CONTEXT_KEYS.iter().map(|(k, c, _)| (*k, *c)));
        assert!(keybindings_for(false).iter().map(|b| (b.key.as_str(), b.command.as_str())).eq(shared));
    }
}
