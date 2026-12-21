# Findings: what causes Tubruk's bad benchmark numbers

An investigation of the three findings in `BENCHMARK.md`, done 2026-12-14 with the same release build
(`dist/Tubruk.app`, Apple M1, macOS 27.0.1). This document only contains the diagnosis and directions
for fixes; no code has been changed yet.

Summary:

| # | Problem | Cause | Evidence |
|---|---|---|---|
| 1 | 5.4% core CPU while idle | Cursor blinking: ±9 re-renders of the whole window per second | With a steady cursor: 5.8% → 0.16% |
| 2 | TypeScript server 494 MB (VS Code 337 MB) | Tubruk's bundled Node lacks *pointer compression*, plus an intermediary process | All three tsserver processes are 30–50% larger for the same work |
| 3 | Tailwind + ESLint ±320 MB | Extra servers start as soon as a TS file is opened | By design; a clean VS Code simply doesn't run them |

---

## 1. Idle CPU: cursor blinking

### Ablation experiment

Each configuration was run with a temporary HOME and left alone until startup had finished; then the main
process's CPU time was measured for 30 seconds. Context switches come from `top`.

Small folder (one `.txt` file, no language server):

| Setting | CPU | Context switches/s |
|---|---:|---:|
| default | 3.53% | 265 |
| `editor.cursorBlinking: "solid"` | **0.10%** | 19 |
| `tubruk.pets.enabled: false` + `tubruk.media.enabled: false` | 3.53% | 264 |
| all three off | 0.16% | 23 |

Benchmark scenario (`qorra`, `CommandPalette.tsx`, TS server active):

| Setting | Main process CPU | Context switches/s |
|---|---:|---:|
| default | 5.80% | 267 |
| `editor.cursorBlinking: "solid"` | **0.16%** | 23 |

Conclusion: almost all idle CPU (~97%) comes from cursor blinking. Pets and Now Playing have no effect on
macOS, because `overlay`/`media` are still stubs outside Windows and their timers are cheap.

### Why blinking is so expensive

**a. It wakes rendering too often.** See `anim::caret_blink` (`crates/ui/src/anim.rs`).
One cycle takes 1,120 ms: on for 500 ms, fading out for 160 ms in 4 steps, off for 300 ms, then fading
back in for 160 ms in 4 steps. Every step schedules a render (`EditorView::schedule_blink`), which makes
10 wakeups per cycle, or ±9 renders/s.

The default `blink` style rounds the opacity to 0 or 1
(`if alpha >= 0.5 { 1. } else { 0. }` in `EditorElement::paint`). So only 2 of the 10 renders per
cycle actually change the picture; the other 8 are wasted.

**b. Every render rebuilds the whole window.** Blinking notifies `EditorView::pulse`.
GPUI also marks all of its ancestors dirty, so the `EditorView` cache (`Workspace::embed`)
is dropped and the `Workspace` root is re-rendered (title bar, activity bar, tabs, status bar, and
so on).

Result of a 5-second `sample` of the main process in the benchmark scenario:

- `Window::draw`: 87 samples (±1.7% main thread CPU).
- `EditorElement::prepaint`: 41 samples, almost half of `draw`. All spans of the visible lines
  are recomputed every frame:
  - `EditorView::token` ±13 samples: a `HashMap<&str, _>` lookup with SipHash per span.
  - `Rope::line` ±12 samples.
  - `DisplayLine::with_inlays` and `LineShape::new`.
- Painting `Workspace` divs: ±24 samples.
- `Workspace::render` itself: only 3 samples, so it is cheap.

The rest of the CPU outside `draw` (5.8% − 1.7%) is the per-frame cost on other threads. GPUI
wakes `CADisplayLink` (`gpui_apple/src/display_link.rs`), which only stops after one
tick without a frame. So every blink step causes ±2 callbacks, plus the Metal submit,
CoreAnimation FramePacing, and the executor timer. This shows in the 267 vs 23 context switches/s.

Estimated cost: ±6.5 ms of CPU per blink step × ±9/s.

### Directions for fixes (ordered by impact/effort)

1. **The `blink` style only needs to wake when it switches on/off** (2× per cycle, not 10×).
   `caret_blink` needs a mode without fade steps for `blink`.
   - Estimate: ±5× fewer renders, idle CPU ±1%.
   - The change is small, and tests in `anim.rs` are easy to add.
2. **Reduce the fade steps for `smooth`/`phase`/`expand`**, or consider whether 4 steps
   are really needed. This only matters if the user picks one of those styles.
3. **Consider stopping the blink after a long idle period** (e.g. 10–30 s without input, cursor
   stays on). Idle CPU could drop to ±0.1%. This is a UX decision, because VS Code doesn't
   do it; it needs the owner's approval.
4. **Make `EditorElement::prepaint` cheap for frames that only change the cursor.** Cache the results
   per visible line (color spans, shape), keyed by (document version, line, width,
   theme), and drop them when any of these changes. `EditorView::token` should use interned
   scopes/IDs or a fast hasher (FxHash) instead of SipHash over the scope string.
   This also helps while typing and scrolling.
5. (Larger) Reduce what gets re-rendered when a small view is notified, e.g. by splitting the
   title bar/status bar/activity bar into their own cached views. The impact on blinking is small
   (`Workspace::render` is only 3/87 samples), so this isn't a priority.

How to measure again after a fix: run the same ablation experiment (default vs `solid`).
Target: a difference of < 0.5% between the two.

---

## 2. The TypeScript server uses more memory

### Comparison per process

Same project and file, same TypeScript (6.0.3, bundled with both Tubruk and VS Code), measured after
±40 s.

| Process | Tubruk (footprint) | VS Code (footprint) |
|---|---:|---:|
| `typescript-language-server` (LSP ↔ tsserver intermediary) | 26 MB | — |
| syntax tsserver (`--serverMode partialSemantic`) | 124 MB | 83 MB |
| semantic tsserver | 293 MB | 218 MB |
| `typingsInstaller.js` | 50 MB | 35 MB |
| **Total** | **493 MB** | **336 MB** |

(The intermediary's RSS is indeed ±66 MB, but its footprint is only 26 MB, not the ~60 MB assumed
in `BENCHMARK.md`.)

### Main cause: a Node runtime without pointer compression

```
Tubruk  : node v26.15.0                      v8_enable_pointer_compression = 0
VS Code : Code Helper (Plugin), Node v24.22.1 v8_enable_pointer_compression = 1 (Electron 43.8.9)
```

VS Code runs tsserver in Electron's Node, which is built with pointer compression
(32-bit V8 heap pointers). Tubruk uses the official Node (`node/` in the bundle), which lacks it.
The difference is a consistent 30–50% in all three processes, including `typingsInstaller`, which does
almost no work. So it comes from the runtime, not from Tubruk asking for more work.

### Directions for fixes

1. **Run npm servers with a Node that has pointer compression.** This has the largest impact
   (an estimated −130 MB in this project, and it applies to other npm servers too).
   - Official Node doesn't release such builds for macOS/Windows; it takes our own build
     (`./configure --experimental-enable-pointer-compression`) or a third-party source of builds.
   - The limit: at most 4 GB of heap per isolate. VS Code lives with the same limit
     (`--max-old-space-size=3072`).
   - Native addon compatibility needs checking (Tailwind/ESLint use pure JS modules and should be
     safe).
2. **Remove the intermediary process** (−26 MB, slightly faster startup). There are two ways:
   - Talk to tsserver directly (the tsserver protocol, like VS Code). This is a lot of work.
   - Use the native TypeScript 7 LSP once it is ready. The `ponytail:` comment in
     `crates/lsp/src/install.rs` already names this as the upgrade path.
3. **tsserver's startup CPU time is longer** (8.3 vs 6.6 s). Assumption: there is no code cache
   for `tsserver.js` (±9 MB of JS), and Node 26 runs without pointer compression. Worth trying:
   `NODE_COMPILE_CACHE=<config>/node-cache` in the environment of npm servers (Node ≥ 22.1).
   **Not measured yet.**

### Note: "1.8% server CPU while idle" is mostly an artifact of when it was measured

CPU per server in Tubruk:

| Process | seconds 30 to 60 | seconds 60 to 120 |
|---|---:|---:|
| semantic tsserver | 2.10% | 0.15% |
| syntax tsserver | 0.80% | 0.00% |
| Tailwind | 0.30% | 0.25% |
| ESLint, intermediary, typingsInstaller | 0.2–0.3% | ±0% |

So the benchmark's "idle" phase (seconds 25–85) still catches tsserver before it has finished analyzing
the project. Only Tailwind really keeps using CPU (±0.25%; assumption: its own
watcher/polling, not investigated yet).

An assumption to check: whether Tubruk sends more initial requests than VS Code
(semantic tokens, inlay hints `editor.inlayHints.enabled: "on"`, code lens `editor.codeLens: true`),
keeping tsserver busy for longer. How to check: compare the LSP trace in the Output panel with VS Code's
tsserver log (`typescript.tsserver.log`).

Suggestion for the benchmark script: a longer `--settle` (e.g. 60 s), so the idle phase is really idle.

---

## 3. Tailwind and ESLint start automatically

With the project folder open, both start as soon as a `.tsx` file is opened:

- `tailwindcss` (`ADDITIONAL` in `crates/settings/src/lib.rs`):
  - Active because `package.json` uses `tailwindcss`.
  - Also registered for `ts`/`tsx`, because Tailwind classes appear in JSX.
  - Footprint 283 MB, startup CPU time ±3.5 s.
- `eslint`: active because there is an `eslint.config.mjs`. Footprint 37 MB, cheap.

Tailwind is taken from `PATH` (`/usr/local/bin/tailwindcss-language-server`, shebang
`#!/usr/bin/env node`, so it runs on the system's Node v24). The reason is that `start_server`
(`crates/ui/src/workspace/language.rs`) deliberately prefers programs on PATH over the downloaded
version. This is by design ("the user's choice"), but it means Tailwind doesn't benefit from the bundled
Node fix in finding 2.

This isn't a bug: VS Code with the Tailwind extension also starts its server as soon as the workspace uses
Tailwind. In the benchmark, the clean VS Code doesn't have that extension, so the comparison isn't
equal. The options:

1. **Delay starting extra servers** until the main server has finished starting, or until a few seconds
   after the file is opened. Memory ends up the same, but startup doesn't compete with tsserver for CPU.
2. **Start on demand:** run Tailwind only when a CSS file is opened, or on the first completion/
   hover inside a `className`/`class` attribute.
   - The cost: Tailwind's class colors and diagnostics only appear after that.
   - This is a UX decision; it needs the owner's approval.
3. For the benchmark: use "core + TS" as the main comparison (already done), or
   add the Tailwind + ESLint extensions to the VS Code profile for a "feature parity" variant.

---

## Notes on the method

- **Ablation** uses a temporary HOME with a `settings.json` containing the one changed setting.
  The binary is `dist/Tubruk.app`, with its window active. Blinking only runs while
  the window is active and the editor is focused.
- **Launching:** Tubruk must be given a **folder + file** as arguments, like the benchmark script does. With
  only a file, the server root falls back to that file's folder (`server_root`), so the activation
  conditions of Tailwind/ESLint aren't met.
- **The VS Code side** uses a clean profile (fresh `--user-data-dir`/`--extensions-dir`) and
  the same settings as the script. The `--user-data-dir` path must be short: VS Code's IPC socket
  is limited to 103 characters.
- **CPU profiles** are taken with `sample <pid> 5`. Footprints are taken with `footprint -p ...` for
  all pids at once.
