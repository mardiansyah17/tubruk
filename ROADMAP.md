# Roadmap

## Stage 0 — Foundation (done)

- Workspace with crates `app`, `editor`, `ui`, `syntax`, `lsp`, `project`, `terminal`,
  `settings`, `theme`, `platform`.
- GPUI window: open (Ctrl+O), display, edit, save (Ctrl+S / Ctrl+Shift+S).
- Editor core: rope, multi-cursor (Alt+click, Ctrl+Alt+↑/↓), undo/redo, auto-indent, mouse and
  keyboard selection, clipboard, IME input.
- Ctrl+D (select word, then add the next occurrence; from a cursor it searches whole words, wrapping to
  the start of the document), Ctrl+Shift+L (all occurrences), Alt+↑/↓ move line, Shift+Alt+↑/↓ copy
  line, Ctrl+Shift+K delete line (cursor stays in its column); one undo step per action.
  Ctrl+G Go to Line/Column (quick open with `:` prefix: `12`, `12:5`, `-1` from the bottom). Not yet:
  editor scrolling to the line while typing in Ctrl+G, adjusting indentation when lines are moved,
  skipping folds as a unit, case-insensitive Ctrl+D (find bar Aa option).
- Ctrl+L select line, Ctrl+Enter / Ctrl+Shift+Enter insert line below/above, Ctrl+] / Ctrl+[
  (and Tab/Shift+Tab on multi-line selections) indent/outdent, Ctrl+Delete delete word right,
  Shift+Alt+A block comment, Ctrl+U cursor undo, Ctrl+↑/↓ scroll by line, Ctrl+K Ctrl+X trim
  trailing whitespace; in the palette: Transform to Uppercase/Lowercase/Title Case, Sort Lines
  Ascending/Descending, Join Lines. Not yet: locale/number-aware Sort Lines (Intl.Collator), Ctrl+↑/↓
  pulling the cursor into view.
- Confirmation before discarding changes (Ctrl+O and when closing the window).
- VS Code-format settings, keybindings, and themes from `%APPDATA%\tubruk\`.
- Panics are logged to `<config>/crash.log` (UTC time, version, message, backtrace; cleared after
  1 MB), because release builds have no console.

## Stage 1 — Tabs & splits (done)

- Several files open as tabs (Ctrl+N, Ctrl+O multi-file), modified indicator ●,
  Ctrl+Tab / Ctrl+PageUp/PageDown, Ctrl+W, middle click to close.
- Split pane right (Ctrl+\) and down (Ctrl+K Ctrl+\), can be nested; move focus with
  Ctrl+1/2/3 and Ctrl+K Ctrl+←/→.
- Per-tab save confirmation when closing a tab and when closing the window.
- Confirmation dialogs are drawn in the window in the theme's colors (`workspace/prompt.rs`), not by the OS: Tab/arrows,
  Enter, Esc; modal, one per window.
- Lock Tab (tab right-click menu, `tubruk.toggleTabLock`): closing a locked tab asks first; Close Others/All/Saved/
  to the Right offer to keep the locked ones. Locks are stored in the folder's session.
- One document can be shown in several panes: text and undo are shared, selections per view.
- Split borders can be dragged (sizes stored as weights, scaling when the window is resized).
- Files dropped on a pane open there as tabs (from outside or the explorer), a folder from outside turns the editor area
  into a drop stage (`workspace/folder_drop.rs`): a folder that opens and shows the files inside it, with the targets Open
  Here / New Window when a project is open (dropped outside them: asked). Over an agent tab they end above the composer,
  which shows itself as the third target from the start of the drag. The stage never stands still while the folder is
  held; the folder is opened once its landing has played. Files and folders dropped
  there are added to the conversation instead.
- Not yet: dragging tabs between panes, MRU picker for Ctrl+Tab.

## Stage 2 — File explorer & search (done)

- Open folder (Ctrl+K Ctrl+O, or `tubruk <folder>`); file tree sidebar (Ctrl+B,
  Ctrl+Shift+E) that respects .gitignore.
- File watcher (`project::watch`, `notify` crate): the explorer follows changes, open files that
  are unmodified are reloaded automatically.
- Paste in the explorer also takes what another app copied: files, or an image (screenshot, picture from the browser),
  saved as `image.png` in the selected folder (undo with Ctrl+Z). Not yet: files copied here pasted in the OS file manager.
- Quick open (Ctrl+P) with fuzzy matching; command palette (Ctrl+Shift+P / F1).
- Find & replace in a file (Ctrl+F / Ctrl+H, F3, Aa / whole word / regex options) and across the
  project (Ctrl+Shift+F / Ctrl+Shift+H).
- Not yet: conflict dialog when a file changes on disk while there are unsaved changes,
  project search over unsaved editor contents, file operations (create/delete/rename) in the
  explorer.

## Stage 3 — Syntax highlighting (done)

- tree-sitter in `syntax`: incremental parsing per edit (reparse when needed), the grammar crate's
  built-in `highlights.scm` query (own queries in `crates/grammars/queries/` for
  Kotlin, Groovy, Terraform/HCL, GraphQL, Dockerfile).
- Grammars built into the binary: Rust, JavaScript/JSX, TypeScript/TSX, Python, JSON, Go, TOML, C,
  CSS/SCSS, HTML, YAML, Markdown, Shell. The rest are dynamic libraries per language (`grammars` crate,
  `cargo grammars`), loaded when their first file is opened from `grammars/` next to the exe or
  from the config folder; those not installed are logged to Output. 50+ languages: Rust, JavaScript/JSX,
  TypeScript/TSX, Python, JSON, Go, TOML, C, C++, CUDA, Objective-C, C#, Java, Kotlin, Scala,
  Groovy, Swift, Dart, PHP, Ruby, Lua, R, Elixir, Erlang, Haskell, OCaml, F#, Elm, Zig, Nix,
  SQL, GraphQL, Protocol Buffers, CSS/SCSS/Less, HTML, Vue, Svelte, ERB/EJS, XML, YAML,
  Markdown, INI, Properties, Terraform, Dockerfile, Makefile, CMake, Shell, PowerShell, Batch,
  GLSL, HLSL, Diff, Blade, Twig, Jinja, Prisma, Astro, Handlebars/Mustache, MDX (as
  Markdown), `.env`, ignore files. Files without a distinctive extension
  are recognized by name (Dockerfile, Makefile, CMakeLists.txt, Gemfile, `.gitignore`).
- Language detection: `files.associations` (glob → language id, like VS Code), double suffixes
  (`.blade.php`, `.html.twig`, `.html.j2`), `.env.*`, extension, then file name. Not yet:
  `files.associations` for files already open and for the LSP `languageId`.
- tree-sitter captures are mapped to TextMate scopes, then to the VS Code theme's `tokenColors`
  (color + italic/bold; themes without `tokenColors` use the built-in theme).
- Project rules: `.editorconfig` (indentation, line endings, final newline, trailing whitespace;
  `editorconfig.enable`), and Format Document / `editor.formatOnSave` use the project's Prettier or Pint
  when installed (`editor.defaultFormatter`, also per language `"[php]"`, wins).
  Projects with `biome.json` are formatted by the Biome server. Not yet: Format Selection via Prettier.
- Colors on par with the VS Code TextMate grammars (measured per character by a harness): Python (MagicPython,
  including regex in raw strings, format placeholders, f-strings), Less, GraphQL, SQL (files and
  PHP strings, VS Code SQL grammar rules), Prisma, `.env`, ignore files, Blade, Twig, Jinja.
  Not yet: GraphQL injection in JS `` gql`...` ``, Blade directive arguments as a single PHP expression.
- Bracket matching (brackets in strings/comments are ignored when a grammar exists),
  Ctrl+Shift+\ jumps to the pair.
- Bracket pair colorization (`editor.bracketPairColorization.enabled`, on by default): the levels of
  `()` `[]` `{}` are counted together like VS Code, colors from `editorBracketHighlight.foreground1..6`
  (transparent ones skipped), unpaired ones `unexpectedBracket.foreground`. `${ }` is not
  colored and doesn't add a level. Not yet: embedded languages (`<script>`, Markdown code blocks),
  `independentColorPoolPerBracketType`.
- Auto-indentation: Enter after `{ [ (` (and `:` in Python) increases indentation, Enter
  between `{}` splits into three lines, closing brackets are aligned with their opener.
- Indentation-based code folding per editor: chevrons in the gutter, Ctrl+Shift+[ / ],
  Ctrl+K Ctrl+0 / Ctrl+K Ctrl+J.
- Not yet: per-block folding from the syntax tree, nested folds, injections (JS in HTML,
  Markdown inline bold/italic, etc.), background parsing for large files (> 8 MB without
  highlighting), `tokenColors` from `.tmTheme` files. A real SCSS grammar (its crate fails to
  compile with MSVC; currently uses the CSS grammar), LaTeX, Solidity, Julia, Perl.
  Downloading grammars from within the editor (currently built with `cargo grammars` or copied manually),
  installing grammars without a restart.

## Stage 3.5 — Modern UI (done)

- Custom titlebar with a command center (click = quick open) and our own window buttons on
  Windows; activity bar (Explorer, Search, Keybindings, Settings); sidebar width can be dragged.
- SVG icons per file type in the explorer, tabs, breadcrumbs, pickers, and search results; indent
  guides in the explorer.
- Tabs with an accent line, ● turns into × on hover, path tooltip; breadcrumbs above the
  editor; welcome screen with shortcuts matching the active keymap.
- Editor: indent guides, overview scrollbar (draggable/clickable) with search result and
  cursor markers, syntax-colored minimap (click/drag to scroll, `editor.minimap.enabled`,
  automatically hidden in narrow panes).
- Word wrap like VS Code: `editor.wordWrap` (`off`/`on`/`wordWrapColumn`/`bounded`),
  `editor.wordWrapColumn`, `editor.wrappingIndent`; Alt+Z (View: Toggle Word Wrap) toggles
  per document without changing settings. ↑/↓/Home/End/PageUp/PageDown per display row, End
  stops at the end of the row first, clicking right of a row puts the cursor at the end of that row; the
  Claude Code composer always wraps and its height follows the number of rows.
- Per-language settings like VS Code: a `"[markdown]": {...}` block (also `"[a][b]"`) overrides
  `editor.*`/`diffEditor.*` options and file options (`files.eol`, trim) for documents of that language, including
  keys owned by language servers/formatters (`editor.defaultFormatter`, `editor.codeActionsOnSave`).
  VS Code's language defaults are included (`[markdown]` wordWrap on + quick suggestions off, `[yaml]` 2 spaces,
  `[makefile]` tabs) and win over the user's global keys. Language ids follow `files.associations`.
  Settings dialog: the `@lang:markdown` filter shows that language's effective values, and changes /
  Reset Setting / Edit in settings.json go into its block.
- Pickers with highlighted matching letters, shortcut chips, and a hint footer; find bar and
  search panel with toggles inside the input.
- Ctrl+K Ctrl+S opens `keybindings.json`; `settings.json` via "Preferences: Open Settings
  (JSON)".
- Settings UI (Ctrl+, / gear icon) like VS Code: nested left list (Commonly Used, Text
  Editor › Cursor/Font/Formatting/Minimap/Suggestions/Files, Workbench, Window, Features,
  Extensions) with result counts while searching, titles from keys ("Editor › Minimap: Enabled"),
  `@modified` and `@id:` filters, enums with a description per value, gear menu (Reset Setting
  removes the entry, Copy Setting ID, Copy Setting as JSON), and "Edit in settings.json" for
  arrays/objects. Esc closes the menu, then clears the search, then closes the dialog.
  Not yet: User/Workspace tabs (`.vscode/settings.json`), list editor for arrays, keyboard
  navigation, clicking the left list scrolling (it currently filters).
- 68 VS Code settings in the UI (previously 8), all working: editor (lineNumbers,
  renderWhitespace, rulers, renderLineHighlight,
  cursorStyle/Width/Blinking/SmoothCaretAnimation/SurroundingLines, lineHeight, fontWeight,
  fontLigatures (boolean or `font-feature-settings` string), insertSpaces +
  detectIndentation, autoClosing*, autoSurround, emptySelectionClipboard,
  scrollBeyondLastLine, smoothScrolling, scroll sensitivity, minimap maxColumn/showSlider,
  guides, matchBrackets, folding, glyphMargin, hover, suggestions, formatOnSave), files
  (autoSave, trim/finalNewline, eol, exclude), workbench (statusBar, activityBar, tree
  indent/guides, reduceMotion, breadcrumbs, commandCenter), terminal (font, size,
  lineHeight, cursorStyle, scrollback, fontLigatures.enabled), `scm.diffDecorations`. Defaults
  follow VS Code except deliberate differences: git blame, smoothScrolling, cursorSmoothCaretAnimation
  (`explicit`), `workbench.tree.indent` (14).
- settings.json is applied immediately when saved (from an editor tab or the UI), without a restart.
  Broken JSON is reported and the old settings stay in use. Terminal scrollback and cursor shape
  apply to new terminals.
- Card layout: the sidebar, each pane, and the bottom panel become rounded cards over the window
  background; the gaps between cards can be dragged (sidebar, splits, panel height).
- Menu bar in the titlebar (File, Edit, Selection, View, Go, Terminal) with shortcuts from the
  active keymap; hovering moves between menus while one menu is open.
- Bottom panel (Ctrl+J): Terminal (Ctrl+`) and Output (workspace message history) tabs.
- Chrome-style tabs: the active tab is rounded with concave corners, `+` button, separator lines.
  Tabs are dragged directly in the strip (other tabs shift with animation, the tab slides into its slot when
  released); pulled out of the strip it floats and can be dropped onto another pane's strip.
- Not yet: custom titlebar on Linux (client-side decorations), VS Code-format icon themes,
  `workbench.fontFamily` setting, keyboard menu navigation (Alt, Esc, arrows).

## Stage 3.6 — Animation & themes (done)

- Built-in themes: Default Dark, Midnight, Ember (dark) and Default Light, Paper, Sakura (light).
  The theme picker (Ctrl+K Ctrl+T, palette icon in the activity bar, View menu) previews themes as
  they are selected with the arrows, Esc reverts, Enter saves `workbench.colorTheme` to settings.json
  without breaking comments. Keys missing in custom themes fall back to the built-in theme of the same kind.
- Animation: the sidebar and bottom panel slide, pickers/menus/tooltips/find bar fade in, the welcome
  screen enters in stages, new tabs appear and other tabs slide to close the gap of a closed tab,
  the ● dot pops, the activity bar accent line grows, explorer chevrons rotate (spring), input
  borders light up on focus, new panes fade in, status messages slide in.
- Editor: the text cursor glides when moved by the keyboard, blinking fades (rendering only at each
  fade step), mouse wheel scrolling is smoothed (touchpads aren't).
- Mouse cursor per component: hand for clickable things, arrow in the gutter/scrollbar, hand on
  fold chevrons, I-beam in text and the terminal, resize/grab cursor kept while dragging.
- Not yet: color transitions on hover (GPUI has no style transitions yet), close animations for
  pickers/menus.

## Stage 4 — LSP (done)

- `lsp::Client`: servers over stdio (without a console window, npm `.cmd` shims found too),
  other messages held until `initialize` is answered, requests as futures, requests from the server
  answered automatically. UTF-16 positions are converted in `editor::Buffer`.
- Built-in servers when on PATH: rust-analyzer, typescript-language-server, pyright, gopls,
  clangd. `"lsp.servers"` in settings.json adds/replaces/disables
  (`{"pyright": {"command": ""}}`) servers by name.
- Open documents are synchronized (didOpen/didChange/didSave/didClose); incremental didChange
  (one changed range) when the server supports it. Abandoned requests (superseded completion,
  hover, signature help) are canceled with `$/cancelRequest`.
- Diagnostics: squiggly lines, scrollbar markers, error/warning counts in the status bar,
  messages on hover. Server progress (indexing) in the status bar.
- Hover (mouse at rest, Ctrl+K Ctrl+I), go to definition (F12, Ctrl+click), automatic completion while
  typing and Ctrl+Space (snippet → first tabstop selected, auto-import), rename (F2,
  other files opened as unsaved tabs), format (Shift+Alt+F), restart server from the
  command palette.
- Built-in servers when on PATH also for PHP (intelephense), Java (jdtls), C# (csharp-ls),
  Kotlin, Scala (metals), Swift (sourcekit-lsp), Dart, Ruby (ruby-lsp), Lua, Elixir, Erlang,
  Haskell, OCaml, F#, Elm, Zig, Nix, HTML/CSS/JSON (vscode-langservers-extracted), Vue, Svelte,
  YAML, TOML (taplo), XML (lemminx), Markdown (marksman), Bash, Terraform, Dockerfile, CMake.
- Several servers per file, like several VS Code extensions for one file: a main server
  plus extra servers that only run when the project uses their tool (config file at the root
  or a package in `package.json`; `"additional": true` for user `lsp.servers` entries):
  - ESLint (`eslint.config.*`, `.eslintrc*`, or the `eslint` package): diagnostics (pull), quick
    fixes, and `editor.codeActionsOnSave` (`source.fixAll.eslint`, also other kinds like
    `source.organizeImports`) before format on save;
  - Biome (`biome.json`), run from the project's `node_modules`, preferred for formatting;
  - Ruff for Python: always formats (pyright doesn't format), lints only if the project
    configures Ruff;
  - Tailwind CSS: class completion, CSS hover, class conflict diagnostics, Tailwind version
    following the project's `node_modules`;
  - Vue 3 (hybrid mode): Vue server for templates, TypeScript server with the Vue plugin for
    `<script>` and template expressions; `tsserver/request` forwarded by the editor;
  - Angular (`@angular/core` package): template completion, hover, definition, and diagnostics, with
    the project's TypeScript and `@angular/language-service` when present;
  - Stylelint (`.stylelintrc*`, `stylelint.config.*`) for CSS/SCSS/Less, using the project's
    Stylelint;
  - Deno (`deno.json`/`deno.jsonc`, `deno` from PATH) **replaces** the TypeScript server for
    that project.
  New main servers: Astro and MDX (Volar server, `typescript.tsdk` from the project or the TypeScript
  installed alongside the server).
  Completion, hover, and code actions are merged from all servers; diagnostics are stored per
  server; other requests go to the first server that supports them (definition/references try the
  next server if the answer is empty). Color swatches (`textDocument/documentColor`, CSS and
  Tailwind; `editor.colorDecorators`). Not yet: ESLint for `.vue`/`.svelte`
  (`eslint.validate`, `eslint.probe`), Tailwind/ESLint detection in monorepos, color picker,
  Angular template syntax-specific colors (`@if`, `*ngIf` colored as plain HTML), references
  from `.ts` that include usages in Angular templates.
- Automatic download like VS Code: built-in servers not on PATH (or on PATH but
  dying immediately, e.g. a rustup proxy without the component) are installed in the background into `<config>/servers/`:
  rust-analyzer, clangd, lua-language-server, marksman, zls, taplo, lemminx (XML, native binary),
  Ruff from GitHub releases; npm servers (including Prisma, Angular, Astro, MDX, Stylelint, and GraphQL; GraphQL only if the project has
  `graphql.config.*`/`.graphqlrc*`); gopls via `go install`. TypeScript is pinned to `typescript@6` because
  TS 7 (native) no longer ships `tsserver.js`. Not yet: automatic updates (delete the folder
  to re-download), Java/.NET/Ruby servers.
- The editor's own Node.js, like Electron's built-in Node in VS Code: releases ship `node/` (LTS,
  ~110 MB) next to the exe (`release.sh` via `cargo run -p xtask -- node`). npm servers are
  installed (`npm install --ignore-scripts`) and run directly by that Node (the `bin` script
  from package.json, not the `.cmd` shim that looks for `node` on PATH), not the user's Node. Exe-only builds (e.g. `cargo run`) download it once into
  `<config>/servers/node/`. Old npm servers installed with the user's npm are reinstalled once.
- Editor-provided settings per built-in server (`workspace/server_config.rs`), like their VS Code extensions;
  user values always win:
  - TypeScript uses the editor's bundled version (`tsserver.path` to the downloaded TS 6), like the
    VS Code default; `typescript.tsdk` = "Use Workspace Version". Servers from the user's PATH are not
    changed. Long-term upgrade: TS 7's built-in LSP (`tsc --lsp --stdio`), native and without
    Node.
  - Pyright uses the project venv (`.venv`, `venv`, `env` at the root, must contain `pyvenv.cfg`)
    via `python.pythonPath`, unless the user sets `python.pythonPath`/
    `python.defaultInterpreterPath` or the project's pyright config picks its own `venv`. Not yet:
    conda, poetry venvs outside the project, interpreter picker.
  - The JSON server gets schemas for common config files (`package.json`, `tsconfig*.json`,
    `jsconfig.json`, `composer.json`, `.eslintrc`, `.prettierrc`, `.babelrc`, `lerna.json`,
    `deno.json`) via `json/schemaAssociations`, user `json.schemas` first, and
    `json.validate.enable` default true (without that key the server disables validation).
    `json.schemaDownload.enable: false` disables the built-in schemas.
- Completion: icons per kind (colors from the theme's `symbolIcon.*`), parameters from
  `labelDetails.detail` shown faintly after the name.
- Find references (Shift+F12, peek), signature help (automatic on the server's trigger
  characters, Ctrl+Shift+Space; active parameter highlighted), code action / quick fix (Ctrl+.;
  `codeAction/resolve`, `workspace/executeCommand`, and `workspace/applyEdit` from the server).
- Server settings like VS Code: settings.json keys unknown to the editor
  (`"rust-analyzer.check.command": "clippy"`, `"python.analysis.*"`) are answered via
  `workspace/configuration` and resent (`didChangeConfiguration`) when settings.json
  changes; `initializationOptions` per `lsp.servers` entry.
- `workspace/didChangeWatchedFiles`: patterns from `client/registerCapability` are matched against
  project watcher events (git checkout, files created outside the editor). Not yet: new files are sent as
  "changed", files outside the project folder aren't watched.
- Servers that die after running are restarted automatically (giving up after 5 times within 3
  minutes, like VS Code).
- Inlay hints (`editor.inlayHints.enabled`): types and parameter names inserted into lines
  (`DisplayLine::with_inlays`, `editorInlayHint.*` boxes), requested per viewport (visible
  lines plus one screen above and below) 300 ms after the text stops changing or scrolling
  leaves that range, repeated on `workspace/inlayHint/refresh` or a
  `ContentModified` error. While waiting, hints and diagnostics are shifted to follow edits. Hint tooltips
  show when the mouse is over them; Ctrl+click on label parts that have a location (e.g. `Vec` in
  `: Vec<&str>`) opens their definition.
- Highlighting of symbol usages at the cursor (`textDocument/documentHighlight`,
  `editor.occurrencesHighlight`), reads and writes in different colors.
- Diagnostic tags: unused code is faded (`editorUnnecessaryCode.opacity`),
  deprecated is struck through; hint diagnostics are no longer dropped (their message shows on hover).
- Navigation (tree-sitter first, LSP after): file outline (Ctrl+Shift+O, `@` in the picker;
  `tags.scm` then `documentSymbol`), project-wide symbols (Ctrl+T, `#`; `workspace/symbol`),
  symbol segments in breadcrumbs, Go to Implementation (Ctrl+F12) / Type Definition /
  Declaration, Expand/Shrink Selection (Shift+Alt+→/←, tree-sitter ancestor nodes), location
  peek (Shift+F12 and multiple go-to results): a panel below the line with a preview and a list
  per file. Location items in pickers (`@`, `#`, references) show a code snippet below the
  list. While no server is ready (none, just started, or still indexing), `#`
  uses a project-wide `tags.scm` index built in the background (discarded when files change), also
  when the server answers empty. Not yet: `selectionRange` from the server.
- Claude MCP tools (`claude_tools.rs`): `goToDefinition` (also declaration/typeDefinition/
  implementation), `findReferences`, `hover`, `documentSymbols` (tree-sitter fallback),
  `workspaceSymbols`, `callHierarchy` (callers/callees one level deep, the call
  lines), plus `getDiagnostics`. Files that aren't open are registered with the server
  as hidden documents (max 8); requests are retried on `ContentModified`/server restart,
  and empty answers are waited out while the server is still indexing (`$/progress`, first 5 seconds).
  Not yet: `rename` (needs tool permission and a DiffView preview).
- Claude Code in the editor workflow: context window meter in the composer (main conversation tokens
  from the last message's `usage`, percentage of `modelUsage.contextWindow` at the end of a turn;
  yellow ≥75%, red ≥90%), "Fix with Claude" at the end of the Quick Fix list when there are diagnostics in the
  selection (prompt `@file#line` + the message and its source, sent immediately), and terminal output
  to the Claude input (Alt+K in the terminal or right click → Send to Claude Code: the selection, or the visible
  screen, as a code block). The terminal right-click menu also has Copy/Paste.
- Problems panel (Ctrl+Shift+M, click the counts in the status bar): error/warning/info diagnostics
  of all files grouped by file, count badges on tabs, click opens the location. F8/Shift+F8 jump to the next/previous
  problem across files and show its message. File groups can be collapsed (click the
  header, or Collapse All), a filter box filters messages, sources, and paths. Diagnostics of closed
  files are no longer removed (the server clears them).
- Refactoring and workflow:
  - Lightbulb in the gutter of the cursor line when the server has code actions there (requested 250 ms
    after the cursor rests); click opens the Quick Fix list.
  - Rename (F2) uses `prepareRename`: positions that can't be renamed are rejected immediately, initial
    name from the server. Renames and code actions that touch more than one file or
    create/move/delete files are first shown as a preview in a DiffView (only lines
    around the changes, Apply/Discard); Apply is refused if files changed since the preview was created.
  - Full `WorkspaceEdit`: `CreateFile`, `RenameFile` (tabs follow the new path), `DeleteFile`
    (tabs closed). `workspace/applyEdit` is answered after the edit is actually applied, with
    `failureReason` on failure.
  - Rename files/folders from the explorer (right click → Rename…): `workspace/willRenameFiles` (e.g.
    Rust `mod`, TS imports) applied first, then `didRenameFiles`. The right-click menu also has
    New File…/New Folder… (`a/b.rs` creates subfolders), Copy Path/Copy Relative Path, and
    Delete (confirmation, deleted permanently, its tabs closed).
  - Format Selection (Ctrl+K Ctrl+F, `rangeFormatting`; empty selection = cursor line) and
    `editor.formatOnType` (`onTypeFormatting` on the server's trigger characters).
  - `completionItem/resolve`: documentation of the highlighted suggestion next to the list, additional edits
    (auto-import) only sent on resolve are applied after the suggestion is accepted.
  - `commitCharacters` (`editor.acceptSuggestionOnCommitCharacter`): typing `.`/`(`/`;` with a
    highlighted suggestion accepts it first, then the character is typed.
  - Word suggestions from documents (`editor.wordBasedSuggestions`: `currentDocument`,
    `matchingDocuments` (default, open documents of the same language), `allDocuments`) when the server
    has no suggestions or there is no server. Documents over 2 million chars are skipped.
  - `editor.suggest.insertMode` (`insert`/`replace`; `InsertReplaceEdit` from the server, without
    an edit: up to the end of the word), Shift+Enter/Shift+Tab accept with the opposite mode.
  - `editor.suggestSelection` (`first`, `recentlyUsed`, `recentlyUsedByPrefix`) and `preselect`
    from the server (`editor_view/suggest_memory.rs`, per project folder and language like VS Code,
    2000 entries). The memory is saved to `<config>/suggest-memory.json` 5 seconds after a suggestion
    is accepted and when the window closes, merged first with the file's contents so several Tubruk processes
    don't overwrite each other.
  - Deprecated suggestions (`tags`/`deprecated`) are struck through and faded.
  - `editor.acceptSuggestionOnEnter: smart`: Enter only accepts suggestions that change the text; a word
    that is already typed in full gets a new line.
  - Multi-cursor: suggestions are applied at all cursors; other cursors only replace text identical
    to that at the main cursor, snippet tabstops follow at all cursors.
- Code understanding:
  - Semantic tokens (`editor.semanticHighlighting.enabled`): LSP token types are mapped to standard
    TextMate scopes (`variable.parameter`, `entity.name.function.macro`, ...) so existing theme
    `tokenColors` apply, layered over the tree-sitter colors. `mutable` variables
    are underlined via `markup.underline` (like rust-analyzer in VS Code). Small files
    `full` then `full/delta`, large files (3000+ lines) `range` per viewport;
    `workspace/semanticTokens/refresh` is supported.
  - Code lens (`editor.codeLens`, color `editorCodeLens.foreground`): extra rows above lines
    (`Rows` in `EditorView`: folds + lens rows), lenses without a command are resolved. rust-analyzer
    commands are run by the editor: `▶ Run` in a new terminal, `Debug` builds the target via
    `cargo --message-format=json` then opens an `lldb` DAP session, `references`/`implementations`
    open a peek. Other commands via `workspace/executeCommand`.
  - Call hierarchy (Shift+Alt+H) and type hierarchy (Show Type Hierarchy) in the sidebar: the tree
    expands per level, the direction can be flipped (callers ↔ callees, supertypes ↔ subtypes),
    click opens the location.
  - Lenses without a command are resolved only around the viewport; their rows are reserved so lines
    don't jump when the titles arrive.
- Snippet completion: Tab/Shift+Tab jump between tabstops (tabstops with the same number become several
  cursors), ending at `$0`, when the cursor leaves the snippet, or Esc. Outside a snippet,
  Shift+Tab decreases the line's indentation (`outdent`). Not yet: identical placeholder text isn't
  copied to other occurrences, choice menus `${1|a,b|}`.
- Live templates and postfix completion (`workspace/templates.rs`), included in the completion menu
  alongside server suggestions, also without a server:
  - VS Code-format user snippets in `<config>/snippets/`: `<languageId>.json` or
    `*.code-snippets` (`scope`), string/array prefix, string/array body, variables `$TM_FILENAME`,
    `$TM_FILEPATH`, `$RELATIVE_FILEPATH`, `$TM_LINE_NUMBER`, `$WORKSPACE_NAME`, etc. File →
    Snippets (Snippets: Configure Snippets) opens the active language's file (created with an example);
    reloaded after saving.
  - Postfix: prefix starting with `.` (`expr.if` → body with `${EXPR}` = `expr`). Built-in for
    JS/TS (`.log`, `.if`, `.not`, `.return`, `.const`, `.let`, `.await`, `.for`) and Python
    (`.print`, `.if`, `.not`, `.return`, `.len`, `.for`, `.var`); Rust/Go/Java from their servers.
    The expression is taken from the text before the dot (names, `.`/`::`, matched brackets, strings).
  - Continuation lines of the body follow the cursor line's indentation, tabs become the editor's indentation unit.
  - Not yet: date/`$CLIPBOARD`/`$UUID` variables, choosing a larger expression
    (`a + b.if` only takes `b`), `editor.snippetSuggestions`.
- Not yet: one server per project root, server stderr to Output, delete to Recycle Bin.

## Stage 5 — Terminal (done)

- The shell (`platform::default_shell()`) runs in a pseudo-terminal: ConPTY on Windows, pty on
  Unix, via `alacritty_terminal`'s `tty` module (no need for our own ConPTY code in
  `platform`); screen emulation is also by `alacritty_terminal`. Interactive programs (vim, REPLs,
  prompts), Ctrl+C, Esc, and colors work.
- `TerminalView` paints the screen per cell: 16 ANSI colors from the theme (`terminal.ansi*`), 256
  colors and truecolor, bold/italic/underline/strikethrough/dim, block/bar cursor (outline
  when unfocused).
- The keyboard is captured before keybindings, so the shell's Ctrl+W/Ctrl+B/Ctrl+P reach the
  shell; only important workbench shortcuts (command palette, quick open, toggle panel/terminal,
  sidebar, find in files, switch editor/group) still go to the editor.
- Mouse selection, Ctrl+C copies when there is a selection (otherwise ^C), Ctrl+V pastes (bracketed
  paste), scroll history with the mouse wheel (arrows in vim/less), pty size follows the panel.
- Multiple sessions: Ctrl+Shift+` or the + button; sessions close themselves when the shell exits.
- Shell profiles: PowerShell (pwsh when present), Git Bash, Command Prompt, WSL distros (Windows) or
  the contents of `/etc/shells` (Unix), detected by `platform::shell_profiles()`. Dropdown next to the + button:
  new terminal, split, terminal per profile, split with profile, open settings, choose default
  profile (`terminal.integrated.defaultProfile.<os>`, saved to settings.json).
- Split terminal (Ctrl+Shift+5): sessions side by side in one group. Session list on the right of the panel
  (more than one session) with split/kill buttons per session, middle click closes; `···` menu;
  the panel can be maximized (`workbench.action.toggleMaximizedPanel`).
- Not yet: mouse reporting for programs (clicks in vim/htop), double click to select a word, search in the
  terminal, clickable links, IME input, cursor blinking, custom profiles
  (`terminal.integrated.profiles.*`), draggable split widths, terminal in a new
  window, tasks (Run Task), answering color/clipboard queries (OSC 4/10/11/52).

## Stage 6 — Git (done)

- The `git` crate calls the `git` CLI (no `gix`, to keep the build light): porcelain status,
  index contents, stage/unstage (also in repos without commits), discard, commit/amend, per-line blame
  (`--contents -`, so unsaved editor contents are taken into account), and log + lane graph
  layout. Line diffs for the gutter are computed in-process (`similar` crate) against the index version.
- Explorer: colored file names and status letters (M/A/D/R/U/!), folders get a dot when their contents
  changed.
- Editor gutter: blue line (modified), green (added), and red marker (deleted), updating
  while typing.
- Blame of the cursor line at the end of the line (`git.blame.editorDecoration.enabled`, on by default).
- Source Control view (Ctrl+Shift+G, activity bar icon with a change count badge):
  Repositories section (branch, `*` when there are changes), Changes (commit message, Commit button
  with a Stage All & Commit / Amend dropdown, staged and unstaged groups, open/discard/
  stage/unstage buttons on hover), and a Graph of HEAD + upstream history with lanes, merge commits, and
  branch/remote/tag badges.
- Remotes and branches: ahead/behind upstream in the status bar (click = Sync, branch without upstream =
  Publish, icon spins while running), Sync Changes / Publish Branch buttons replace Commit
  when there are no changes, repo menu (Pull, Push, Fetch, Sync/Publish, Checkout to, Create/
  Rename/Delete Branch), commands `git.fetch/pull/push/sync/publish/checkout/branch/
  deleteBranch/renameBranch`, Sync confirmation (`git.confirmSync`). Clicking the branch in the status bar
  opens the checkout picker (remote branch → the local branch tracking it). Authentication via Git
  Credential Manager, or the editor's own askpass (`git::askpass`: the editor exe becomes
  `GIT_ASKPASS`/`SSH_ASKPASS`, prompts forwarded over token-protected localhost TCP to a "Git
  Authentication" picker; passwords/passphrases are masked, Escape = cancel).
- Hunks: clicking a change line in the gutter (or right-clicking the gutter) → Stage Change / Revert Change;
  `git.stageSelectedRanges` (Ctrl+K Ctrl+Alt+S) and `git.revertSelectedRanges` (Ctrl+K Ctrl+R)
  for hunks in the selection; Alt+F3 / Shift+Alt+F3 jump to the next/previous change. Staging a
  hunk writes new index contents via `hash-object --path` + `update-index` (filters like
  `git add`). Not yet: inline diff peek like VS Code.
- Merge conflicts: Merge Changes group (staging files that still contain markers asks for confirmation,
  `git.stageAllMerge`), Accept Current/Incoming/Both code lenses above `<<<<<<<` and block backgrounds
  (`merge.*Background`), Merge/Rebase/Cherry-pick/Revert banner with Continue and Abort
  (`git.mergeAbort`), commit message filled from `MERGE_MSG`, the Commit button becomes Continue during
  a rebase. Not yet: Compare Changes and a 3-way merge editor.
- Stash: `git.stash` / `stashIncludeUntracked` / `stashStaged` (optional message), Apply/Pop
  (latest or pick), Drop (confirmation), View Stash (diff of all files in one tab, including
  untracked files in the stash's third parent); also in the repo menu.
- Interactive graph: clicking a commit opens the list of files it changed (lane lines pass through), clicking a
  file = that commit's diff; right-click menu: Open Changes (all files), Checkout (Detached), Create
  Branch/Tag from commit, Cherry Pick, Undo Last Commit (`git.undoCommit`, its message goes back to the
  input).
- Commit input: multi-line (Enter new line, Ctrl+Enter commit, height follows content up to 10
  lines), message history ↑/↓ at the start/end of the input (while the window is open), line length
  warnings (`git.inputValidation`, `inputValidationSubjectLength`, `inputValidationLength`), smart
  commit with an Always option (`git.enableSmartCommit`), Commit (Signed Off) / Commit Empty /
  Commit (No Verify) menu (`git.allowNoVerifyCommit`).
- `git.showOutput`: git commands that change the repo and their stderr output (hook messages) are logged to the
  Output tab; error toasts show only the first line.
- Change list: tree view (`scm.defaultViewMode`, button in the title; single-child folders
  compacted, collapsible, stage/unstage per folder), Untracked Changes group
  (`git.untrackedChanges`: mixed/separate/hidden), Ctrl/Shift+click selects multiple files to
  stage/unstage/discard, Add to .gitignore.
- Branch in the status bar. Status stays fresh when files change and when git is run from the
  terminal (the watcher lets `.git/index`, `HEAD`, `refs` through).
- Local History (independent of git): every save records a file snapshot in
  `<config>/History/<path hash>/` (`workbench.localHistory.enabled`, `maxFileEntries` = 50,
  files > 1 MB skipped, content identical to the last snapshot isn't recorded again); the first
  save also records the old content on disk. Auto save within 1 minute of the last auto snapshot
  overwrites it (manual saves always create a new snapshot); snapshots older than
  `workbench.localHistory.maxDays` (7, not a VS Code setting) are discarded. File → Local History… (Local History: Find Entry to
  Restore) lists the active file's snapshots, Enter opens a snapshot ↔ current content diff, Restore
  replaces the document's content (one undo step, unsaved). Not yet: snapshots when files are changed
  outside the editor, history of deleted files, snapshot labels/names.
- File history: `git.viewFileHistory` (also Open File History in the Source Control file menu)
  lists commits that changed the active file (following renames), picking one opens its diff. Blame
  of the active line in the status bar (`git.blame.statusBarItem.enabled`, click = open its commit); editor and
  status bar blame text use VS Code templates (`git.blame.*.template`: subject,
  authorName, authorEmail, authorDate, authorDateAgo, hash, hashShort).
- Folders without a repo: Initialize Repository / Clone Repository buttons in Source Control,
  `git.init`, `git.clone` (URL → destination folder → Open / Open in New Window).
- Tags (`git.createTag` with an optional message = annotated tag, `git.deleteTag`, `git.pushTags`),
  remotes (`git.addRemote`, `git.removeRemote`), worktrees (`git.createWorktree` in
  `<repo>.worktrees/<branch>`, `git.openWorktree`, `git.deleteWorktree` with forced-delete confirmation);
  all also in the repo menu.
- Diff view: inline mode (`diffEditor.renderSideBySide`, button in the header, `toggle.diff.renderSideBySide`),
  Next/Previous Change (Alt+F5 / Shift+Alt+F5, Alt+F3 too, ↑/↓ buttons, the target block gets an
  outline), working tree diff: the Open File button and double click open the file in the side pane at
  that line, the diff follows the open document's content live (including unsaved changes),
  Revert Block / Stage Block buttons at the start of each block.
- The working tree diff is editable in place: the new side is the file's document `EditorView` (sharing
  the document with tabs that already have it open, following Save/dirty/close prompts), the old side is a
  read-only editor; deleted/added lines are aligned with zone rows in `EditorView` (hatched
  fillers, or syntax-colored old lines in inline mode), both sides' scrolling synchronized.
- Timeline below the Explorer: git commits (`--follow`) and Local History snapshots of the active file (or
  the active diff tab's file), newest first; click opens its diff.
- Graph: "Show All Branches" button (all local branches, remotes, tags). Commit message history is
  saved in `<config>/commit-history.json` (last 50). `git.openRepository` (repos outside the
  project folder) and `git.close`/Close Repository in the repo menu.
- Performance: the repo list is only searched again at startup, on Refresh, or when a `.git` folder appears/disappears;
  `git log` only when the ref signature (`show-ref --head`) changes; index contents of open documents are only
  re-read when their blob id (`ls-files -s`, one process per repo) changes; `git.statusLimit`
  truncates the change list; `git.optimisticUpdate` shows stage/unstage results before git
  finishes.
- Not yet: Find/language server features that use the active editor don't target editors in diff tabs yet,
  submodules, status colors on tabs,
  opened/closed repos and graph mode aren't remembered across sessions.

## Stage 7 — Debugger (DAP) (done)

- `dap` crate: Debug Adapter Protocol client (stdio and TCP transports, framing reused from the
  `lsp` crate), session sequence initialize → launch/attach → initialized → setBreakpoints →
  configurationDone, common requests (threads, stackTrace, scopes, variables, step, evaluate).
- VS Code-format `.vscode/launch.json`: substitution of `${workspaceFolder}`, `${file}` and
  its derivatives, `${env:NAME}`, per-OS overrides; launch.json templates per language.
- Built-in adapters per `type`: debugpy (Python), lldb-dap, codelldb (TCP), `gdb -i dap`, `dlv dap`
  (TCP); `"debug.adapters"` in settings.json adds/replaces. Missing adapters give a
  message on how to install them.
- Breakpoints in the left gutter column (click or F9), verified/unverified, resent
  when changed during a session.
- Run and Debug view (Ctrl+Shift+D): pick a configuration or create launch.json, Variables section
  (lazy expand), Call Stack (clicking a frame opens the file), Breakpoints.
- Floating debug toolbar (F5 start/continue, F6 pause, F10/F11/Shift+F11 step, Ctrl+Shift+F5
  restart, Shift+F5 stop), frame line highlighted with an arrow in the gutter, colored status bar while
  debugging, Debug Console tab (adapter output + evaluate in the selected frame), Run menu.
- Tested end-to-end with a real debugpy (test `crates/dap/tests/debugpy.rs` is skipped when
  debugpy isn't installed).
- Not yet: breakpoints shifting when text is edited and persisted across restarts, conditional
  breakpoints/hit counts/logpoints, exception breakpoints in the UI, watches, variable value hover,
  `runInTerminal` (programs that need stdin; Python needs `"console": "internalConsole"`), frames of
  other threads and frames without a file (`sourceReference`), separate Terminate vs Disconnect buttons,
  restart via the DAP `restart` request, a movable toolbar, adapters other than debugpy not yet
  tested for real.

## Stage 8 — Extensions (done)

- `extension` crate: an extension = a folder with `extension.json` (`api: 1`) that contributes
  commands, themes, and language servers. Paths escaping the extension folder are rejected.
- Commands run as WebAssembly modules (`.wasm` or `.wat`) in wasmtime without WASI
  (no file/network/process access), limited by fuel and memory. JSON ABI without callbacks:
  editor context in, actions out (replaceSelection, insertText, showMessage, openFile).
- Loaded from `%APPDATA%\tubruk\extensions\` at startup; `"extensions.disabled"` in
  settings.json. Extension themes appear in the theme picker, extension language servers rank below
  user settings, extension commands go into the command palette (edits become one undo step).
- Extensions view (Ctrl+Shift+X): list of installed ones and those that failed to load, enable/disable,
  uninstall, Install from Folder, Reload Extensions.
- Example: `extensions/examples/hello-ext` (two WAT commands + one theme).
- Cost: wasmtime + cranelift add about 12 MB to the release binary. A lighter alternative
  (the Pulley interpreter) hasn't been tried.
- Not yet: marketplace/extension downloads, automatic reload when the folder changes, keybindings for
  extension commands, a `category` field in the manifest, multi-cursor/other-position edit actions, indicators
  and cancellation for running commands, tree-sitter grammars from extensions, a disabled extension's
  theme falling back to the default theme immediately.

## Stage 8.5 — Installer & updater (done)

- `release.sh` packages `dist/tubruk/` into `dist/tubruk-setup.exe` (Inno Setup 6,
  `installer.iss`): per-user into `%LOCALAPPDATA%\Programs\Tubruk` without UAC, Start Menu shortcut,
  desktop icon and PATH options, uninstaller. `./release.sh publish` creates a GitHub Release.
- Updater: release builds check GitHub `releases/latest` once at startup, download the installer
  to temp, then a toast points to Help › Restart to Update (asks to save documents, runs the
  installer `/SILENT`, the app reopens). Help › Check for Updates… for a manual check.
- Not yet: code signing (SmartScreen warns about the unsigned installer), installer signature
  verification beyond HTTPS, an `update.mode` setting, delta updates (every update re-downloads
  Node.js inside the installer), periodic checks besides at startup.

## Stage 8.6 — Markdown (done)

- Markdown Preview (`markdown.showPreview` Ctrl+Shift+V, `markdown.showPreviewToSide` Ctrl+K V,
  button in the tab bar of `.md` files): a tab that follows its source document while typing (from any
  split). Editor and preview scrolling follow each other. Headings, styled text, nested lists,
  tables, quotes, rules, local and https images (downloaded via `curl` into
  `%TEMP%\tubruk-images\`; http shown as a link); code blocks colored by their language's grammar
  (the source editor's injection highlighting). Links: URLs to the browser, relative files to the editor (images to
  the OS default app), `#heading` to that heading. Task checkboxes are clickable (toggling `[ ]`/`[x]` in
  the source), text can be selected with the mouse (across blocks) and copied (Ctrl+C, Ctrl+A), double
  clicking a block opens its line in the editor.
- Markdown editor: Enter continues lists (`- `, `* `, incrementing numbers, `- [ ] `) and quotes (`> `),
  Enter on an empty item ends the list; Ctrl+B/Ctrl+I/Alt+S bold/italic/strikethrough (Markdown All in One
  commands, keybinding context `Editor && markdown`, so Ctrl+B in other files still
  closes the sidebar).
- Not yet: raw HTML, math/mermaid, selection inside table cells (tables get copied when they are
  in the middle of a selection), renumbering ordered lists, the https image cache is never cleaned.

## Stage 9 — macOS port (in progress)

- Build and all tests run on macOS (Apple Silicon). Needs Xcode + Metal Toolchain
  (`xcodebuild -downloadComponent MetalToolchain`); GPUI with the `font-kit` feature (without it
  macOS uses an empty text system).
- macOS keymap: Ctrl → Cmd automatically, with VS Code macOS-style exceptions in `MAC_KEYS`
  (⌥←/→ per word, ⌘←/→ line start/end, ⌘⇧Z, ⌃G, ⌘G, ⌃Space, ⌃\`); shortcut labels like ⇧⌘P;
  terminal Cmd+C/V, Ctrl always goes to the shell.
- Native menu bar (`ui/src/app_menu.rs`): Tubruk menu (Settings, Services, Hide, Quit), the contents of
  `MENUS`, Window, Help; Cmd+Q asks to save per window.
- `dist/Tubruk.app` + `dist/Tubruk.dmg` bundle through `./release.sh` (Node.js in
  `Contents/Resources`, ad-hoc signing); PATH comes from the login shell when opened from Finder.
- App life cycle (`app_menu::SystemRequests`, `platform::app_lifecycle`): the app stays in the Dock without
  windows and reopens from there, Dock menu, files/folders opened from Finder (`CFBundleDocumentTypes`), and
  quitting from the Dock or by logging out asks to save unsaved changes.
- Titlebar: double click runs the system action, no logo, no traffic light space in full screen, dot in
  the close button for unsaved changes. System text keys (⌃A/E/K, ⌘⌫, ...) in `MAC_EXTRA_KEYS`.
- Audio/video tabs through AVPlayer (no webm/mkv), GitHub/GitLab tokens in the Keychain.
- Now Playing through MediaRemote, read by an `osascript` helper process (`platform/src/media_mac.js`).
- Updater (`platform::update`): `Tubruk.dmg` from the latest release is copied next to the running app and
  checked (bundle id, version, signature, same team when signed with a Developer ID); Restart to Update asks to
  save in every window, quits, and a script swaps the bundles and reopens the app (the old version comes back
  if that fails). Off outside a `.app`; asks to move the app to Applications when it can't replace itself.
- Not yet: Developer ID signing + notarization,
  universal build (x86_64), pets and the real-audio spectrum (stubs in `platform`: NSWindow,
  Core Audio tap), CI for Windows + macOS.
