# VS Code features vs Tubruk

List of VS Code features compiled from the `microsoft/vscode` source (commit `ec5194d7`, Dec 11 2026):
`src/vs/editor/contrib/*` (text editor features), `src/vs/workbench/contrib/*` (workbench features),
`src/vs/workbench/browser/parts/*` (window parts), and `extensions/*` (built-in extensions). Command
names are taken from the action registrations in the source. Tubruk status is checked against the source in `crates/`,
`CLAUDE.md`, and `ROADMAP.md`.

Legend:

- ✅ present in Tubruk
- 🟡 partial, or present in a different form (see notes)
- ❌ not yet
- ➖ not relevant to Tubruk (Electron/web/Microsoft-specific)

## Summary

| Area | ✅ | 🟡 | ❌ |
|---|---|---|---|
| 1. Text editor | 75 | 10 | 45 |
| 2. Workbench: layout, tabs, explorer, files | 30 | 5 | 30 |
| 3. Search, quick access, navigation | 11 | 2 | 7 |
| 4. Language features + languages | 52 | 3 | 24 |
| 5. Source control | 20 | 3 | 9 |
| 6. Debug | 13 | 3 | 16 |
| 7. Terminal | 9 | 2 | 20 |
| 8. Settings, keybindings, themes | 11 | 3 | 15 |
| 9. AI / chat / agent | 6 | 4 | 10 |
| 10. Miscellaneous (notebook, testing, tasks, remote, etc.) | 5 | 4 | 16 |
| **Total** | **232** | **39** | **192** |

Counts are computed from the tables below. Biggest gaps: tasks, testing, notebooks, remote
development, inline completions (ghost text), watch/hover in debug, and advanced terminal features
(links, search, shell integration).

---

## 1. Text editor (`src/vs/editor/contrib`)

### 1.1 Cursor & multi-cursor (`multicursor`, `cursorUndo`, `anchorSelect`, `lineSelection`)

| Feature | Status | Notes |
|---|---|---|
| Cursor movement by character/word/line/page/document + selection | ✅ | `cursor*`, `cursor*Select` |
| Alt+click adds a cursor | ✅ | |
| Add Cursor Above/Below (Ctrl+Alt+↑/↓) | ✅ | |
| Add Selection to Next Find Match (Ctrl+D) | ✅ | Missing: case-insensitive matching |
| Add Selection to Previous Find Match | ❌ | |
| Move Last Selection to Next/Previous Find Match (Ctrl+K Ctrl+D) | ❌ | |
| Select All Occurrences of Find Match (Ctrl+Shift+L) | ✅ | |
| Change All Occurrences (Ctrl+F2) | ❌ | |
| Add Cursors to Line Ends (Shift+Alt+I) | ❌ | |
| Add Cursors to Top/Bottom | ❌ | |
| Column (box) selection: Shift+Alt+drag, Ctrl+Shift+Alt+arrows/PageUp/PageDown | ✅ | `editor.columnSelection` mode (plain drag = column) not yet |
| Focus Next/Previous Cursor | ❌ | |
| Remove secondary cursors (Esc) | ✅ | |
| Cursor Undo (Ctrl+U) | ✅ | |
| Cursor Redo | ❌ | |
| Selection anchor (Set/Go to/Select from Anchor) | ❌ | |
| Expand Line Selection (Ctrl+L) | ✅ | |
| Smooth caret animation, cursor style/width/blinking, surrounding lines | ✅ | |
| `editor.multiCursorModifier` (ctrlCmd/alt) | ❌ | |

### 1.2 Line & text operations (`linesOperations`, `caretOperations`, `wordOperations`, `wordPartOperations`, `inPlaceReplace`)

| Feature | Status | Notes |
|---|---|---|
| Move Line Up/Down (Alt+↑/↓) | ✅ | Missing: indentation adjustment |
| Copy Line Up/Down (Shift+Alt+↑/↓) | ✅ | |
| Duplicate Selection | ✅ | |
| Delete Line (Ctrl+Shift+K) | ✅ | |
| Insert Line Above/Below | ✅ | |
| Indent/Outdent Line (Ctrl+] / Ctrl+[) | ✅ | |
| Join Lines | ✅ | |
| Sort Lines Ascending/Descending | ✅ | Not yet locale/numeric aware |
| Delete Duplicate Lines | ✅ | |
| Reverse Lines | ✅ | |
| Trim Trailing Whitespace (Ctrl+K Ctrl+X) | ✅ | |
| Transpose Characters / Transpose Letters | ❌ | |
| Delete All Left / Delete All Right | ❌ | |
| Transform to Uppercase/Lowercase/Title Case | ✅ | |
| Transform to Snake/Camel/Pascal/Kebab Case | ✅ | Same rules and test cases as VS Code |
| Delete Word Left/Right | ✅ | |
| Word-part navigation (camelCase/snake_case) | ❌ | `cursorWordPart*` |
| Move Selected Text Left/Right | ❌ | `caretOperations` |
| Replace with Next/Previous Value (Ctrl+Shift+./,) | ❌ | `inPlaceReplace` |
| Insert Final New Line (command) | 🟡 | Only via `files.insertFinalNewline` on save |
| Ctrl+↑/↓ scroll by line | ✅ | |

### 1.3 Clipboard, drag & drop, paste (`clipboard`, `dnd`, `dropOrPasteInto`)

| Feature | Status | Notes |
|---|---|---|
| Copy/Cut/Paste, `editor.emptySelectionClipboard` | ✅ | |
| Copy with Syntax Highlighting | ❌ | |
| Paste As… / Paste as Text / paste provider (e.g. paste image → Markdown link) | ❌ | |
| Drag & drop text within the editor | ❌ | |
| Drop file into the editor (insert path/link) | ❌ | |
| Format on Paste (`editor.formatOnPaste`) | ❌ | |

### 1.4 Comments & indentation (`comment`, `indentation`)

| Feature | Status | Notes |
|---|---|---|
| Toggle Line Comment (Ctrl+/), follows embedded language | ✅ | |
| Toggle Block Comment (Shift+Alt+A) | ✅ | |
| Add/Remove Line Comment (separate) | ❌ | |
| Auto-indent on Enter, closing bracket aligned | ✅ | |
| Detect Indentation from Content | ✅ | `editor.detectIndentation` |
| Indent Using Spaces/Tabs, Change Tab Display Size | 🟡 | Via settings/`.editorconfig`, no command/status bar picker yet |
| Convert Indentation to Spaces/Tabs | ❌ | |
| Reindent Lines / Reindent Selected Lines | ❌ | |
| `.editorconfig` | ✅ | Built into Tubruk (VS Code needs an extension) |

### 1.5 Find & replace in file (`find`)

| Feature | Status | Notes |
|---|---|---|
| Find / Replace (Ctrl+F / Ctrl+H), F3/Shift+F3 | ✅ | |
| Case, whole word, regex options | ✅ | |
| Replace One / Replace All | ✅ | |
| Find with Selection (Ctrl+E), Find Next/Previous Selection (Ctrl+F3) | 🟡 | Ctrl+E is in the keymap; Ctrl+F3 not yet |
| Find in Selection | ❌ | |
| Preserve Case on replace | ❌ | |
| Match markers in the overview scrollbar | ✅ | |
| Search history (↑/↓ in the input) | ❌ | |

### 1.6 Folding (`folding`)

| Feature | Status | Notes |
|---|---|---|
| Fold/Unfold, Fold All/Unfold All | ✅ | |
| Chevrons in the gutter | ✅ | |
| Indentation-based folding | ✅ | `editor.foldingStrategy` |
| Folding from the language server (`foldingRange`) | ✅ | Indentation fallback until the server answers |
| `#region` markers / Fold All Regions / Unfold All Regions | ✅ | One marker pattern for all languages |
| Fold Recursively, Fold Level N, Fold All Except Selected, Fold All Block Comments | 🟡 | All present; inner folds are not remembered when the outer fold is opened |
| Toggle Fold (Ctrl+K Ctrl+L), Unfold Recursively | ✅ | |
| Go to Parent Fold, Next/Previous Folding Range | ❌ | |
| Create Folding Range from Selection (manual) | ❌ | |
| Toggle Import Fold | ❌ | |

### 1.7 Editor display (`stickyScroll`, `unicodeHighlighter`, `gpu`, `fontZoom`, `middleScroll`, `sectionHeaders`, ...)

| Feature | Status | Notes |
|---|---|---|
| Line numbers | ✅ | `editor.lineNumbers` |
| Minimap (syntax colors, slider, click/drag) | ✅ | |
| Section headers in the minimap (`// MARK:`, `#region`) | ❌ | |
| Overview scrollbar with markers | ✅ | |
| Indent guides, bracket pair guides | 🟡 | Indent guides present; bracket pair guides not yet |
| Bracket pair colorization | ✅ | Not yet in embedded languages |
| Render whitespace, rulers, render line highlight | ✅ | |
| Word wrap (`editor.wordWrap`, Alt+Z, wrapping indent) | ✅ | |
| Sticky Scroll (scope headers stick to the top) | ✅ | From fold ranges, not the symbol outline; clicking a header jumps |
| Unicode highlighting (ambiguous/invisible characters) | ❌ | |
| Unusual Line Terminators (LS/PS) | ❌ | |
| Long lines helper | ❌ | |
| Separate editor font zoom (Ctrl+scroll, `editor.mouseWheelZoom`) | 🟡 | Whole-window zoom (`window.zoomLevel`) is present |
| Middle-click scroll (autoscroll) | ❌ | |
| Smooth scrolling | ✅ | |
| GPU rendering | ✅ | Built into GPUI |
| Placeholder text in an empty editor | ❌ | |
| Read-only message | ❌ | |
| Inspect Editor Tokens and Scopes | ✅ | |
| Toggle Tab Key Moves Focus (Ctrl+M) | ❌ | |
| Editor context menu | ✅ | |

### 1.8 Brackets (`bracketMatching`)

| Feature | Status | Notes |
|---|---|---|
| Bracket matching highlight | ✅ | |
| Go to Bracket (Ctrl+Shift+\\) | ✅ | |
| Select to Bracket | ❌ | |
| Remove Brackets | ❌ | |
| Auto-closing & auto-surround | ✅ | |

### 1.9 Language intelligence in the editor (`suggest`, `hover`, `parameterHints`, `codeAction`, `codelens`, ...)

| Feature | Status | Notes |
|---|---|---|
| Suggest/IntelliSense (Ctrl+Space, automatic) | ✅ | Per-kind icons, side docs, resolve, commit characters |
| Suggest selection memory (`recentlyUsed`) | ✅ | |
| Word-based suggestions | ✅ | |
| Snippets (tabstops, multi-cursor) | ✅ | Missing: choice `${1|a,b|}`, placeholder mirrors |
| User snippets (`*.code-snippets`, per language) | ✅ | Missing: date/`$CLIPBOARD`/`$UUID` variables |
| Inline completions / ghost text (Copilot, NES) | ❌ | `inlineCompletions` |
| Hover (mouse & Ctrl+K Ctrl+I) | ✅ | |
| Parameter hints / signature help | ✅ | |
| Code actions, Quick Fix (Ctrl+.), lightbulb | ✅ | |
| Separate Refactor… / Source Action… menus | 🟡 | Everything via Quick Fix |
| Organize Imports / Fix All (commands) | 🟡 | Via `editor.codeActionsOnSave` |
| Code lens | ✅ | |
| Color decorators | ✅ | |
| Color picker (`colorPresentation`) | ✅ | Click the color swatch; original text format is kept, clicking the label = other format |
| Document links (Ctrl+click links in code) | ❌ | |
| Linked editing (paired HTML tags) | ✅ | `editor.linkedEditing`, Start Linked Editing (Ctrl+Shift+F2) |
| Rename symbol (F2) + multi-file preview | ✅ | |
| Format Document/Selection, format on save/type | ✅ | Project Prettier/Pint/Biome too |
| Go to Definition/Declaration/Type Definition/Implementation | ✅ | |
| Open Definition to the Side | ❌ | |
| Peek Definition/References/Implementations | 🟡 | Peek references & multiple results present; Peek Definition (Alt+F12) not yet |
| Go to Next/Previous Problem (F8) | ✅ | |
| Word/symbol highlight (`documentHighlight`) | ✅ | |
| Go to Next/Previous Symbol Highlight | ❌ | |
| Selection highlight (occurrences of the selected text) | ❌ | |
| Expand/Shrink Selection | 🟡 | tree-sitter; server `selectionRange` not yet |
| Semantic tokens | ✅ | |
| Inlay hints | ✅ | |
| Breadcrumbs (file + symbol) | ✅ | |
| Inline progress | ❌ | |
| Structural diff | ❌ | VS Code experiment |

---

## 2. Workbench: layout, tabs, explorer, files

### 2.1 Window parts (`browser/parts`)

| Feature | Status | Notes |
|---|---|---|
| Custom titlebar + command center | ✅ | |
| Menu bar | ✅ | No keyboard navigation yet (Alt, arrows) |
| Activity bar | ✅ | |
| Primary side bar | ✅ | |
| Secondary side bar (auxiliary bar) | ✅ | Used by Claude Code |
| Bottom panel (Ctrl+J), maximize panel | ✅ | |
| Move panel position (left/right/top) | ❌ | |
| Move views between containers (drag view) | ❌ | |
| Status bar | ✅ | |
| Notifications (toast) | ✅ | |
| Notification center (notification history) | ❌ | |
| Banner | 🟡 | Merge/rebase banner in SCM |
| Dialogs (save confirmation, etc.) | ✅ | |
| Zen Mode | ❌ | |
| Centered Layout | ❌ | |
| Full screen toggle | ❌ | |
| Named layouts / customize layout | ❌ | |
| Hide activity bar / status bar / breadcrumbs | ✅ | |

### 2.2 Editor groups & tabs (`browser/parts/editor`)

| Feature | Status | Notes |
|---|---|---|
| Tabs, dirty indicator, middle-click close | ✅ | |
| Close / Close Others / to the Right / Saved / All | ✅ | |
| Split right/down, nested, draggable sash | ✅ | |
| Drag tabs within the strip and between panes | ✅ | |
| Focus group 1/2/3, next/previous | ✅ | |
| Ctrl+Tab MRU picker | ❌ | Currently tab order |
| Preview mode (temporary italic tab) | ❌ | |
| Pin tab / sticky tab | ❌ | |
| Lock group | ❌ | |
| Reopen Closed Editor (Ctrl+Shift+T) | ❌ | |
| Maximize/Toggle editor group | ❌ | |
| Editor in a separate window (auxiliary window) | ❌ | |
| New window (Ctrl+Shift+N) | ✅ | |
| Tab wrapping / multi-row tabs | ❌ | |
| Navigate Back/Forward (Alt+←/→) | ❌ | |

### 2.3 Explorer & files (`files`, `workspace`)

| Feature | Status | Notes |
|---|---|---|
| File tree, .gitignore, `files.exclude` | ✅ | |
| File watcher, automatic reload | ✅ | |
| New File/Folder, inline Rename, Delete | ✅ | Delete is permanent (no Recycle Bin yet) |
| Drag & drop to move files | ✅ | |
| Copy/Cut/Paste files, Duplicate | ❌ | |
| Undo file operations | ❌ | |
| Select for Compare / Compare with Selected | ❌ | |
| Copy Path / Copy Relative Path | ✅ | |
| Reveal in File Explorer / Open in Integrated Terminal | ✅ | |
| Collapse All, Refresh | ✅ | |
| Git and problem decorations | 🟡 | Git present; problem colors/badges in the explorer not yet |
| File nesting | ❌ | |
| Open Editors view | ❌ | |
| Outline view (sidebar) | ❌ | Outline via the `@` picker and breadcrumbs |
| Timeline view | ✅ | Git + Local History |
| Save / Save As | ✅ | |
| Save All | ❌ | |
| Revert File | ❌ | |
| Auto save (`files.autoSave`) | ✅ | |
| Hot exit / restore unsaved content | ❌ | |
| Restore tabs/windows on startup | 🟡 | Last opened folder (`recent.json`); tabs not yet |
| Open Recent | ✅ | |
| Conflict between a file changed on disk and unsaved changes | ❌ | |
| Encoding: detection, Reopen/Save with Encoding | 🟡 | UTF-8 + BOM preserved; switching encoding not yet |
| Line endings (LF/CRLF) preserved, `files.eol` | ✅ | Changing EOL via the status bar not yet |
| Untitled files | ✅ | |
| Local History (`localHistory`) | ✅ | |
| Multi-root workspace (`.code-workspace`) | ❌ | |
| Workspace trust | ✅ | Asked per folder, Restricted Mode; single files opened without a folder are not asked about |
| Large file / binary file handling | 🟡 | > 8 MB without highlighting |
| Image/audio/video preview (`mediaPreview`) | ❌ | |
| Hex editor / binary | ❌ | |

---

## 3. Search, quick access, navigation (`search`, `searchEditor`, `quickaccess`, `gotoSymbol`, `markers`)

| Feature | Status | Notes |
|---|---|---|
| Quick Open (Ctrl+P) fuzzy | ✅ | |
| Command Palette (Ctrl+Shift+P) | ✅ | |
| Go to Line (`:`) | ✅ | |
| Go to Symbol in Editor (`@`) | ✅ | |
| Go to Symbol in Workspace (`#`) | ✅ | tree-sitter index fallback |
| `?` help, `view `, `term `, `task `, `debug `, `ext ` prefixes | ❌ | |
| Command palette history (recently used) | ❌ | |
| Find in Files / Replace in Files | ✅ | |
| Files to include / exclude, `search.exclude` | ❌ | |
| Search unsaved editor contents | ❌ | |
| Search Editor (search results as a tab) | ❌ | |
| Tree vs list view of results, collapse | 🟡 | |
| Replace preview (per-file diff) | ❌ | |
| Problems panel, filter, collapse | ✅ | |
| Breadcrumb navigation | ✅ | |
| Call hierarchy, type hierarchy | ✅ | |
| References view sidebar (`references-view`) | 🟡 | Peek + picker |
| Peek view | ✅ | |
| Go to Next/Previous Change (Alt+F3/F5) | ✅ | |
| Bookmarks | ❌ | An extension in VS Code, listed for comparison |

---

## 4. Language features (LSP & built-in language extensions)

### 4.1 Infrastructure

| Feature | Status | Notes |
|---|---|---|
| LSP client (stdio), incremental sync, cancel | ✅ | |
| Multiple servers per file, merged results | ✅ | |
| Automatic server download, bundled Node.js | ✅ | |
| Restart language server | ✅ | |
| `workspace/configuration`, didChangeConfiguration | ✅ | |
| didChangeWatchedFiles | ✅ | |
| willRenameFiles / didRenameFiles | ✅ | |
| Full WorkspaceEdit + preview (`bulkEdit`) | ✅ | |
| Language status item (`languageStatus`) | ❌ | |
| Automatic language detection for untitled files (`languageDetection`, ML) | ❌ | |
| Change Language Mode (language picker in the status bar) | ❌ | |
| `files.associations` | ✅ | |
| One server per project root / multi-root | ❌ | |
| Server stderr to Output | ❌ | |

### 4.2 VS Code built-in language extensions (`extensions/*-language-features`)

| Extension | Status | Notes |
|---|---|---|
| `typescript-language-features` (JS/TS) | ✅ | typescript-language-server + bundled TS 6 |
| `html-language-features` | ✅ | vscode-langservers-extracted |
| `css-language-features` (CSS/SCSS/Less) | ✅ | |
| `json-language-features` + schema | ✅ | Schemas for common config files |
| `markdown-language-features` | ✅ | Preview + marksman. Missing: math, mermaid |
| `markdown-math`, `mermaid-markdown-features` | ❌ | |
| `php-language-features` | ✅ | intelephense |
| `configuration-editing` (settings.json/keybindings.json completion) | 🟡 | JSON server runs, Tubruk settings schema not yet |
| `emmet` | 🟡 | Markup (HTML/JSX/templates) + CSS, completion suggestions and Tab; no Wrap with Abbreviation, filters, `lorem` |
| `merge-conflict` | ✅ | Code lens Accept Current/Incoming/Both |
| `references-view` | 🟡 | Call/type hierarchy in the sidebar |
| `npm` (NPM Scripts view, run script) | ❌ | |
| `grunt`, `gulp`, `jake` (task detection) | ❌ | |
| `debug-auto-launch`, `debug-server-ready` | ❌ | |
| `ipynb`, `notebook-renderers` | ❌ | |
| `simple-browser` | ❌ | |
| `pdf-preview` | ❌ | |
| `terminal-suggest` | ❌ | |
| `extension-editing` | ➖ | |
| `log` (`.log` file highlighting) | ❌ | |

### 4.3 VS Code built-in language grammars (`extensions/<language>`)

| Language | Status | Language | Status |
|---|---|---|---|
| Batch (`bat`) | ✅ | Lua | ✅ |
| Clojure | ❌ | Makefile | ✅ |
| CoffeeScript | ❌ | Markdown | ✅ |
| C/C++ | ✅ | Objective-C | ✅ |
| C# | ✅ | Perl | ❌ |
| CSS | ✅ | PHP | ✅ |
| Dart | ✅ | PowerShell | ✅ |
| Diff | ✅ | Pug | ❌ |
| Dockerfile | ✅ | Python | ✅ |
| dotenv | ✅ | R | ✅ |
| F# | ✅ | Razor | ❌ |
| Go | ✅ | reStructuredText | ❌ |
| Groovy | ✅ | Ruby | ✅ |
| Handlebars | ✅ | Rust | ✅ |
| HLSL | ✅ | SCSS | ✅ |
| HTML | ✅ | ShaderLab | ❌ |
| INI | ✅ | Shell | ✅ |
| Java | ✅ | SQL | ✅ |
| JavaScript | ✅ | Swift | ✅ |
| JSON | ✅ | TypeScript | ✅ |
| Julia | ❌ | Visual Basic | ❌ |
| LaTeX | ❌ | XML | ✅ |
| Less | ✅ | YAML | ✅ |

Tubruk also supports languages VS Code doesn't ship (Kotlin, Scala, Elixir, Zig, Nix, Vue,
Svelte, Astro, Prisma, GraphQL, Terraform, Blade, Twig, Jinja, etc.).

---

## 5. Source control (`scm`, `extensions/git`, `extensions/github`, `mergeEditor`, `multiDiffEditor`)

| Feature | Status | Notes |
|---|---|---|
| Multi-repo (parent repo + subfolders) | ✅ | |
| Status, stage/unstage/discard (file, folder, many) | ✅ | |
| Commit, amend, signoff, no-verify, empty, smart commit | ✅ | |
| Commit input validation, message history | ✅ | |
| Tree/list view, untracked changes | ✅ | |
| Fetch/Pull/Push/Sync/Publish, ahead/behind | ✅ | |
| Branch: checkout/create/rename/delete | ✅ | |
| Merge branch (`git.merge`) | ❌ | |
| Rebase branch (`git.rebase`) | ❌ | |
| Tags, remotes, worktrees | ✅ | |
| Full stash support | ✅ | |
| Cherry-pick, undo last commit | ✅ | |
| Init / Clone / Open Repository / Close | ✅ | |
| Askpass / credentials | ✅ | |
| Gutter quick diff, Stage/Revert hunk | ✅ | |
| Inline peek diff in the gutter (quick diff widget) | ❌ | |
| Inline blame + status bar | ✅ | |
| SCM Graph, Show All Branches | ✅ | |
| Diff editor side-by-side/inline, editable | ✅ | |
| Multi-file diff (`multiDiffEditor`) | 🟡 | View Stash / Open Changes for all files in one tab |
| Merge conflicts: banner, abort/continue, code lens | ✅ | |
| 3-way merge editor | ❌ | |
| File history (`git.viewFileHistory`) | ✅ | |
| Add to .gitignore | ✅ | |
| Git output log | ✅ | |
| Submodules | ❌ | |
| Git status colors on tabs | ❌ | |
| Commit message generation (AI) | ❌ | |
| Incoming/outgoing changes view | 🟡 | Ahead/behind + graph |
| GitHub: publish to GitHub, PRs, issues, auth | ❌ | `extensions/github`, `github-authentication` |
| Edit sessions / Continue On | ❌ | `editSessions` |
| Partial stage per line (not per hunk) | 🟡 | `stageSelectedRanges` per hunk |

---

## 6. Debug (`debug`)

| Feature | Status | Notes |
|---|---|---|
| DAP client (stdio/TCP) | ✅ | |
| `launch.json` + variable substitution, templates | ✅ | |
| Built-in adapters (debugpy, lldb-dap, codelldb, gdb, dlv) | ✅ | |
| Breakpoints (F9, gutter click), verification | ✅ | |
| Conditional breakpoints, hit count, logpoints | ✅ | |
| Function breakpoints | ❌ | |
| Data breakpoints | ❌ | |
| Inline (column) breakpoints | ❌ | |
| Exception breakpoints | 🟡 | Default filters are sent; UI selection not yet |
| Breakpoints shift with edits, persisted across restarts | ❌ | |
| Debug toolbar (continue/step/restart/stop) | ✅ | |
| Variables view (lazy expand) | ✅ | |
| Set Value on variables | ❌ | |
| Watch view | ❌ | |
| Call stack, click a frame | ✅ | |
| Other threads, frames without a file (`sourceReference`) | ❌ | |
| Debug console / REPL evaluate | ✅ | |
| Debug hover (variable value on hover) | ❌ | |
| Inline values | ❌ | |
| Loaded scripts view | ❌ | |
| Disassembly view | ❌ | |
| Memory/hex view | ❌ | |
| `runInTerminal` | ❌ | |
| Compound launch, multi-session | ❌ | |
| Attach to process (process picker) | ❌ | |
| Run Without Debugging (Ctrl+F5) | ❌ | |
| Colored status bar while debugging | ✅ | |
| Debug from code lens (rust-analyzer) | ✅ | |
| Copy call stack / value / as expression | ✅ | |
| Remove all breakpoints, Go to breakpoint | ✅ | |
| Enable/disable breakpoints (without removing) | 🟡 | |
| Movable toolbar | 🟡 | |

---

## 7. Terminal (`terminal`, `terminalContrib`, `externalTerminal`)

| Feature | Status | Notes |
|---|---|---|
| Integrated terminal (ConPTY), colors, truecolor | ✅ | |
| Multiple sessions, split, session list | ✅ | |
| Shell profiles (PowerShell, Git Bash, CMD, WSL), default profile | ✅ | |
| Custom profiles (`terminal.integrated.profiles.*`) | ❌ | |
| Selection, copy/paste, bracketed paste | ✅ | |
| Kill/Kill All, Clear | ✅ | |
| Maximize panel | ✅ | |
| Font, cursor style, scrollback, ligatures | ✅ | |
| Find in terminal | ❌ | `terminalContrib/find` |
| Clickable links (URL, file:line) | ❌ | `terminalContrib/links` |
| Shell integration (command decorations, navigation between commands) | ❌ | |
| Terminal sticky scroll | ❌ | |
| Terminal quick fix | ❌ | |
| Terminal suggest (completion) | ❌ | |
| Mouse reporting for programs (vim, htop) | ❌ | |
| Double-click selects a word | ❌ | |
| IME in the terminal | ❌ | |
| Cursor blinking | ❌ | |
| OSC 4/10/11/52 (colors, clipboard) | ❌ | |
| Draggable split width | ❌ | |
| Terminal in the editor area / separate window | ❌ | |
| Terminal rename/color/icon | ❌ | |
| Run Selected Text in Terminal | ❌ | |
| Send to Claude Code (Tubruk-specific) | ✅ | |
| Open in Integrated Terminal (from the explorer) | ✅ | |
| External terminal (Ctrl+Shift+C) | ❌ | |
| Terminal accessibility buffer | ❌ | |
| Persistent sessions (reconnect after reload) | ❌ | |
| Environment variable collection (extensions) | ➖ | |
| Images/sixel in the terminal | ❌ | |
| Separate terminal zoom | 🟡 | Follows window zoom |
| Developer: show escape sequences | 🟡 | |

---

## 8. Settings, keybindings, themes, profiles (`preferences`, `keybindings`, `themes`, `userDataProfile`, `userDataSync`)

| Feature | Status | Notes |
|---|---|---|
| `settings.json` (JSONC), applied immediately | ✅ | |
| Settings UI (categories, search, `@modified`, `@id:`, `@lang:`) | ✅ | |
| Per-language settings `"[lang]"` | ✅ | |
| Workspace settings (`.vscode/settings.json`) | ❌ | |
| Folder settings (multi-root) | ❌ | |
| List/object editors in the Settings UI | 🟡 | Via "Edit in settings.json" |
| `keybindings.json` | ✅ | |
| Keyboard Shortcuts editor (UI, key recording) | ❌ | |
| When-clause contexts | 🟡 | Limited contexts (`KNOWN_CONTEXTS`) |
| Other keymaps (Vim, Emacs, Sublime…) | ❌ | |
| Color theme picker with preview | ✅ | |
| VS Code theme format (`colors`, `tokenColors`) | ✅ | |
| `.tmTheme` | ❌ | |
| File icon theme (VS Code format) | ✅ | Material built in; font icons not yet |
| Product icon theme | ❌ | |
| High contrast themes | ❌ | |
| Auto-switch theme with the OS (`window.autoDetectColorScheme`) | ❌ | |
| `workbench.colorCustomizations` / `editor.tokenColorCustomizations` | 🟡 | |
| Profiles (`userDataProfile`) | ❌ | |
| Settings Sync (`userDataSync`) | ❌ | |
| Keybindings export | ❌ | |
| Policy (enterprise) | ➖ | |
| Window zoom (Ctrl+= / Ctrl+-) | ✅ | |
| Display language / language pack (`localization`) | ❌ | |
| `workbench.fontFamily` | ❌ | |
| Reduce motion | ✅ | |
| Welcome page | ✅ | |
| Walkthroughs / Getting Started | ❌ | |
| Release notes | ❌ | |
| Auto update | ✅ | GitHub Release + installer |

---

## 9. AI, chat, agent (`chat`, `inlineChat`, `inlineCompletions`, `mcp`, `sessions`, `speech`)

Tubruk doesn't imitate Copilot Chat; the equivalent is the Claude Code integration.

| Feature | Status | Notes |
|---|---|---|
| Chat panel in the side bar | ✅ | Claude Code (`claudeCode.preferredLocation`) |
| Chat in an editor tab | ✅ | `claude-code.openInNewTab` |
| Chat session history/list | ✅ | Claude Code sessions |
| Agent mode (edit files, run tools) | ✅ | Via Claude Code |
| Review agent edits (diff, keep/undo) | ✅ | Claude edit cards in DiffView, rewind |
| `@file` context, selection | ✅ | `insertAtMention` |
| Model / effort picker | 🟡 | `set_model`, effort |
| MCP server registry / MCP management | 🟡 | Via Claude Code (plugins, hooks, permissions) |
| Editor as an MCP tool (diagnostics, definitions, references) | 🟡 | `tubruk` server |
| Inline chat (Ctrl+I in the editor) | ❌ | |
| Inline completions / ghost text | ❌ | |
| Next Edit Suggestions | ❌ | |
| Terminal chat / quick chat | ❌ | |
| Chat in a separate window (`chatWindow`) | ❌ | |
| Fix with AI from Quick Fix | 🟡 | "Fix with Claude" |
| Generate commit message | ❌ | |
| Voice / speech-to-text (`speech`, `agentsVoice`) | ❌ | |
| Remote coding agents | ❌ | |
| AI settings search | ❌ | |
| AI rename suggestions | ❌ | |

---

## 10. Miscellaneous

| Feature | Status | Notes |
|---|---|---|
| Tasks (`tasks.json`, Run Task, problem matchers) | ❌ | `tasks` |
| Run code lens (rust-analyzer ▶ Run) | 🟡 | The only "run" path for now |
| Testing (Test Explorer, gutter run, coverage) | ❌ | `testing` |
| Notebook / Jupyter | ❌ | `notebook`, `interactive`, `replNotebook` |
| Comments API (review comments in the gutter) | ❌ | `comments` |
| Webview / custom editor API | ❌ | `webview*`, `customEditor` |
| Extensions: install, enable/disable, uninstall | 🟡 | Own WASM system; no marketplace or VS Code API |
| Extension marketplace / recommendations | ❌ | |
| Remote: SSH, WSL, Dev Containers, Tunnels | ❌ | `remote`, `remoteTunnel` |
| Port forwarding | ❌ | `tunnel-forwarding` |
| Accounts / authentication (GitHub, Microsoft) | ❌ | `authentication` |
| Output panel | 🟡 | One channel + Git + Debug Console; channel/log level selection not yet |
| Logs (Developer: Show Logs, log level) | 🟡 | `crash.log` only |
| Process Explorer | ❌ | |
| Startup performance (`performance`) | ❌ | |
| Issue reporter | ❌ | |
| Accessibility: screen reader, accessible view, audio cues | ❌ | `accessibility`, `accessibilitySignals` |
| Share (link to GitHub/vscode.dev) | ❌ | |
| Browser view / simple browser | ❌ | |
| Markdown preview (sync scroll, checkboxes, images) | ✅ | |
| URL handler (`vscode://` / `tubruk://`) | ❌ | |
| Emergency alerts, surveys, telemetry | ➖ | |
| Installer, crash log | ✅ | |
| CLI (`tubruk <folder/file>`) | ✅ | Missing: `--diff`, `--goto file:line:column`, `--wait` |
| Pets (VS Code Pets is an extension) | ✅ | Built into Tubruk |
| Now Playing (media) | ✅ | Tubruk-specific |
