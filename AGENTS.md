# AGENTS.md

The full guide for this project (build/test commands, per-crate architecture, rules, GPUI notes)
is in **`CLAUDE.md`**. Read that whole file before working on any task in this repo;
all its rules apply to Codex too. This file is deliberately just a pointer so its content is not
duplicated and stale (CLAUDE.md also exceeds the 32 KiB limit that Codex loads automatically).

Summary of the most frequently broken rules:

- Code comments, UI text, and error messages in English.
- `crates/editor` must not depend on GPUI/`ui`. OS-specific code only in
  `crates/platform` (no `cfg(windows)` in other crates).
- Don't copy code from Zed; only `gpui`/`gpui_platform` as dependencies.
- New logic brings at least one unit test. Check with `cargo test --workspace` and
  `cargo clippy --workspace`.
- Don't run `cargo fmt` (hand-written wide-line style) and don't `git stash`
  (the working tree contains uncommitted user changes).
- Commits/PRs without AI attribution.
