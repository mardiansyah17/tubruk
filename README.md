# Tubruk

A native code editor built with Rust and [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui).
The goal is to stay as light as Zed while offering features close to VS Code, and to read
VS Code-format settings, keybindings, and themes.

Tubruk primarily targets **Windows**. A macOS port is in progress (see [ROADMAP.md](ROADMAP.md)).

> Status: early (0.x). Expect rough edges and breaking changes.

## Features

- **Editing:** multi-cursor, column selection, folding, word wrap, sticky scroll, minimap,
  bracket pair colorization, snippets, live templates, Emmet, Markdown preview.
- **Languages:** tree-sitter highlighting for 50+ languages, colored to match VS Code themes;
  built-in LSP client that downloads common language servers on demand (bundled Node.js for npm
  servers); diagnostics, completion, hover, code actions, refactoring previews, call/type hierarchy,
  code lens, semantic tokens.
- **Workspace:** file explorer, fuzzy file/symbol pickers, project-wide search and replace,
  splits and tabs, integrated terminal, Local History.
- **Git:** source control panel, inline and side-by-side diffs, hunk staging, blame, branches,
  stash, merge conflict resolution, GitHub/GitLab sign-in, clone, and publish.
- **Debugging:** Debug Adapter Protocol client reading `.vscode/launch.json`.
- **AI agents:** built-in chat tabs for [Claude Code](https://docs.anthropic.com/en/docs/claude-code),
  [Codex](https://github.com/openai/codex), and Gemini through Google's
  [Antigravity CLI](https://antigravity.google/docs/getting-started?tab=cli) (a missing CLI can be
  installed, and an outdated one updated, from the chat tab).
- **Extensions:** `extension.json` manifests with themes, language servers, and sandboxed WASM
  commands (see [extensions/examples/hello-ext](extensions/examples/hello-ext)).
- **Media:** image (with color picker), video, audio, and Lottie animation viewers.

## Install

### Windows

Run this in PowerShell:

```powershell
irm https://raw.githubusercontent.com/mardiansyah17/tubruk/main/install.ps1 | iex
```

[install.ps1](install.ps1) downloads the latest release and opens its installer. It installs per user
(no administrator rights) and updates itself from new releases.

Or download `tubruk-setup.exe` from [Releases](https://github.com/mardiansyah17/tubruk/releases). The
installer is not code-signed yet, so Windows SmartScreen may warn about a copy downloaded with a browser
(**More info → Run anyway**).

### macOS (Apple Silicon)

Run this in Terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/mardiansyah17/tubruk/main/install.sh | sh
```

[install.sh](install.sh) downloads the latest release and puts Tubruk in Applications, from where it
updates itself. To install to another folder, replace `sh` with `TUBRUK_DIR="$HOME/Applications" sh`.

Or download `Tubruk.dmg` from [Releases](https://github.com/mardiansyah17/tubruk/releases) and drag
Tubruk to Applications. Tubruk isn't notarized by Apple yet, so macOS blocks the first launch of a copy
downloaded with a browser ("Tubruk" Not Opened). To allow it:

1. Click **Done** in the warning (not **Move to Trash**).
2. Open **System Settings → Privacy & Security** and scroll down to the message about Tubruk.
3. Click **Open Anyway** and confirm.

## Building from source

Requirements (Windows):

- Rust (MSVC toolchain)
- Visual Studio Build Tools with the C++ workload and Windows SDK
- Git

```sh
cargo run                      # build and run the editor
cargo run -- path\to\file.rs   # open a file directly
cargo test --workspace         # unit tests
cargo build --release          # target/release/tubruk.exe
./release.sh                   # dist/tubruk/ + installer (needs Inno Setup 6)
```

The first build is slow: Cargo clones the Zed repository for GPUI and compiles its dependencies.

Settings, keybindings, and themes live in `%APPDATA%\tubruk\` and use the VS Code formats
(`settings.json`, `keybindings.json`).

## Data sent to the developers

Release builds send the following automatically. There is no setting to turn this off.

- **Installation count:** the first start of an installation, and of each new version, sends a random installation ID,
  the app version, and the OS version.
- **Crash and error reports:** when Tubruk crashes or shows an error message, it sends the message, where in Tubruk it
  happened (including a backtrace), the app and OS version, the CPU architecture, the time, and the installation ID.
  File paths, URLs, quoted names, and document text are stripped from messages, and memory dumps stay on your machine.

Builds without an API key (`TUBRUK_REPORT_KEY`, see `release.sh`) send nothing.

## Project layout

The code is a Cargo workspace under `crates/`. [CLAUDE.md](CLAUDE.md) documents the architecture
of each crate and the project rules; it also serves as the guide for AI coding agents.

## License

Tubruk is licensed under the [Apache License 2.0](LICENSE).

Third-party components keep their own licenses, including:

- [GPUI](https://github.com/zed-industries/zed) (Apache-2.0), used as a dependency
- [Material Icon Theme](crates/ui/assets/icon-themes/material/LICENSE.txt) (MIT)
- Bundled fonts in [crates/ui/assets/fonts](crates/ui/assets/fonts) (SIL OFL 1.1): Anonymous Pro, Cascadia Code, Courier Prime, Fira Code, Geist Mono, IBM Plex Mono, Inconsolata, JetBrains Mono, Maple Mono, Roboto Mono, Source Code Pro, Space Mono, Victor Mono
- Vendored tree-sitter grammars in [crates/grammars/vendor](crates/grammars/vendor) (MIT)
- [ThorVG](https://github.com/thorvg/thorvg) (MIT), compiled into the Lottie player
- [Node.js](https://nodejs.org) (MIT), shipped with release builds for npm language servers
