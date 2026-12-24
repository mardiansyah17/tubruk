//! Code lens: small commands above definitions (`▶ Run | Debug` for `main` and tests,
//! `N implementations`/`references`). rust-analyzer commands that VS Code runs through
//! its extension are run here: Run in the terminal, Debug via DAP, references via peek.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use editor::Buffer;
use gpui::{Context, Entity, EntityId, Task, Window};
use serde_json::{Map, Value};

use super::Workspace;
use super::language::range;
use crate::editor_view::{CodeLens, EditorView};

/// Code lens of one view: the text version already requested, the raw list from the server for text
/// `base`, lenses being resolved, and their requests.
#[derive(Default)]
pub(super) struct LensState {
    version: Option<u64>,
    task: Option<Task<()>>,
    list: Vec<Value>,
    base: Option<(Buffer, u64)>,
    resolvable: bool,
    resolving: HashSet<usize>,
    resolve_tasks: Vec<Task<()>>,
}

/// A lens that has no `command` yet.
fn unresolved(lens: &Value) -> bool {
    lens.get("command").is_none_or(Value::is_null)
}

/// Indices of unresolved lenses whose line is in `lines` and that aren't being resolved yet.
fn to_resolve(list: &[Value], lines: &Range<usize>, resolving: &HashSet<usize>) -> Vec<usize> {
    (0..list.len())
        .filter(|i| unresolved(&list[*i]) && !resolving.contains(i))
        .filter(|&i| list[i]["range"]["start"]["line"].as_u64().is_some_and(|l| lines.contains(&(l as usize))))
        .collect()
}

pub(super) type LensViews = HashMap<EntityId, LensState>;

/// `CodeLens[]` → lenses per line. Unresolved lenses (`pending`: the server can
/// resolve them later) still reserve their row with an empty title so lines don't jump
/// when the title arrives; otherwise lenses without a `command` are skipped.
fn code_lenses(buffer: &Buffer, list: &[Value], pending: bool) -> Vec<CodeLens> {
    let mut out: Vec<CodeLens> = Vec::new();
    for lens in list {
        let Some(r) = range(buffer, &lens["range"]) else { continue };
        let item = match lens["command"]["title"].as_str() {
            Some(title) => (title.to_string(), lens["command"].clone()),
            None if pending && unresolved(lens) => (String::new(), Value::Null),
            None => continue,
        };
        let offset = buffer.line_start(buffer.char_to_line(r.start));
        match out.iter_mut().find(|l| l.offset == offset) {
            Some(l) => l.items.push(item),
            None => out.push(CodeLens { offset, items: vec![item] }),
        }
    }
    for lens in &mut out {
        if lens.items.iter().any(|(t, _)| !t.is_empty()) {
            lens.items.retain(|(t, _)| !t.is_empty());
        } else {
            lens.items.truncate(1);
        }
    }
    out.sort_by_key(|l| l.offset);
    out
}

/// Program, arguments, and working folder of a rust-analyzer `Runnable` (`kind` `cargo` or `shell`).
fn runnable_command(runnable: &Value) -> Option<(String, Vec<String>, Option<PathBuf>)> {
    let args = &runnable["args"];
    let strings = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|s| s.as_str()).map(str::to_string).collect() };
    let cwd = args["cwd"].as_str().or(args["workspaceRoot"].as_str()).map(PathBuf::from);
    match runnable["kind"].as_str()? {
        "cargo" => {
            let program = args["overrideCargo"].as_str().unwrap_or("cargo").to_string();
            let mut list = strings(&args["cargoArgs"]);
            list.extend(strings(&args["cargoExtraArgs"]));
            let exe = strings(&args["executableArgs"]);
            if !exe.is_empty() {
                list.push("--".into());
                list.extend(exe);
            }
            Some((program, list, cwd))
        }
        "shell" => Some((args["program"].as_str()?.to_string(), strings(&args["args"]), cwd)),
        _ => None,
    }
}

/// One command line to type into a shell: arguments outside the safe characters get double
/// quotes (valid in PowerShell, cmd, and sh). `--` is quoted too because Windows PowerShell
/// drops it when bare.
// ponytail: double quotes inside arguments are not escaped; enough for cargo/test arguments.
fn shell_line(program: &str, args: &[String]) -> String {
    let safe = |a: &str| !a.is_empty() && a != "--" && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:/=@+,".contains(c));
    std::iter::once(program.to_string()).chain(args.iter().map(|a| if safe(a) { a.clone() } else { format!("\"{a}\"") })).collect::<Vec<_>>().join(" ")
}

/// Cargo arguments to build (without running) the `Runnable` target to debug, and
/// its program arguments: `run` becomes `build`, `test` gets `--no-run`.
fn debug_build(runnable: &Value) -> Option<(Vec<String>, Vec<String>)> {
    if runnable["kind"] != "cargo" {
        return None;
    }
    let strings = |v: &Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|s| s.as_str()).map(str::to_string).collect() };
    let mut cargo = strings(&runnable["args"]["cargoArgs"]);
    match cargo.first().map(String::as_str) {
        Some("run") => cargo[0] = "build".into(),
        Some("test" | "bench") => cargo.insert(1, "--no-run".into()),
        _ => return None,
    }
    cargo.extend(strings(&runnable["args"]["cargoExtraArgs"]));
    cargo.push("--message-format=json".into());
    Some((cargo, strings(&runnable["args"]["executableArgs"])))
}

/// The last executable produced by the build (`compiler-artifact` with `executable`) in
/// `cargo --message-format=json` output.
fn built_executable(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact")
        .find_map(|m| m["executable"].as_str().map(str::to_string))
}

impl Workspace {
    /// Displayed editor code lenses, requested 500 ms after the text stops changing. Lenses
    /// without a `command` are resolved (`codeLens/resolve`) when their line is near the
    /// viewport.
    pub(super) fn sync_code_lens(&mut self, cx: &mut Context<Self>) {
        let views = self.shown_views();
        self.lsp.lenses.retain(|id, _| views.iter().any(|v| v.entity_id() == *id));
        for view in views {
            let enabled = view.read(cx).settings().code_lens;
            let Some(server) = self.server_for(&view, Some("codeLensProvider"), cx).filter(|s| s.client.capabilities().is_some()) else { continue };
            if !enabled || !server.client.supports("codeLensProvider") {
                view.update(cx, |v, cx| v.set_code_lenses(Vec::new(), Buffer::from_text(""), 0, cx));
                continue;
            }
            let resolvable = server.client.capabilities().is_some_and(|c| c["codeLensProvider"]["resolveProvider"] == true);
            let id = view.entity_id();
            let (version, visible, lines) = {
                let v = view.read(cx);
                (v.editor.version(), v.visible_lines(cx), v.editor.buffer().len_lines())
            };
            let state = self.lsp.lenses.entry(id).or_default();
            if state.version != Some(version) {
                state.version = Some(version);
                let task = self.request_code_lens(&view, resolvable, cx);
                if let Some(state) = self.lsp.lenses.get_mut(&id) {
                    state.task = Some(task);
                }
                continue;
            }
            // The list already exists for this text: resolve unresolved lenses near the viewport.
            let Some((base, base_version)) = state.base.clone().filter(|_| state.resolvable) else { continue };
            let margin = visible.len();
            let around = visible.start.saturating_sub(margin)..(visible.end + margin).min(lines);
            let pending = to_resolve(&state.list, &around, &state.resolving);
            if pending.is_empty() {
                continue;
            }
            state.resolving.extend(&pending);
            let lenses: Vec<Value> = pending.iter().map(|&i| state.list[i].clone()).collect();
            let Some(server) = self.server_for(&view, Some("codeLensProvider"), cx) else { continue };
            let requests: Vec<_> = lenses.into_iter().map(|lens| server.client.request("codeLens/resolve", lens)).collect();
            let weak = view.downgrade();
            let task = cx.spawn(async move |this, cx| {
                let results = futures::future::join_all(requests).await;
                this.update(cx, |this, cx| {
                    let Some(state) = this.lsp.lenses.get_mut(&id) else { return };
                    // The list was already replaced (text changed): drop the old result.
                    if state.base.as_ref().map(|(_, v)| *v) != Some(base_version) {
                        return;
                    }
                    for (i, result) in pending.into_iter().zip(results) {
                        match result {
                            Ok(lens) if !unresolved(&lens) => state.list[i] = lens,
                            // Failed or still without a command: not requested again for this text.
                            _ => state.list[i]["command"] = serde_json::json!({"title": "", "command": ""}),
                        }
                    }
                    let lenses = code_lenses(&base, &state.list, true);
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |v, cx| v.set_code_lenses(lenses, base, base_version, cx));
                    }
                })
                .ok();
            });
            if let Some(state) = self.lsp.lenses.get_mut(&id) {
                state.resolve_tasks.retain(|t| !t.is_ready());
                state.resolve_tasks.push(task);
            }
        }
    }

    /// `textDocument/codeLens` for `view`; the result becomes a new list in `LensState`.
    fn request_code_lens(&mut self, view: &Entity<EditorView>, resolvable: bool, cx: &mut Context<Self>) -> Task<()> {
        let id = view.entity_id();
        let weak = view.downgrade();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let request = this.update(cx, |this, cx| {
                let view = weak.upgrade()?;
                let (base, version) = (view.read(cx).editor.buffer().clone(), view.read(cx).editor.version());
                Some((this.lsp_request(&view, "textDocument/codeLens", Value::Object(Map::new()), None, cx)?, base, version))
            });
            let Ok(Some((request, base, version))) = request else { return };
            let result = request.await;
            this.update(cx, |this, cx| {
                let Some(state) = this.lsp.lenses.get_mut(&id) else { return };
                let list = match result {
                    Ok(Value::Array(list)) => list,
                    Ok(_) => Vec::new(),
                    Err(e) => {
                        if lsp::ResponseError::is_retryable(&e) {
                            state.version = None;
                            cx.notify();
                        }
                        return;
                    }
                };
                let lenses = code_lenses(&base, &list, resolvable);
                (state.list, state.base, state.resolvable) = (list, Some((base.clone(), version)), resolvable);
                state.resolving.clear();
                state.resolve_tasks.clear();
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |v, cx| v.set_code_lenses(lenses, base, version, cx));
                }
                // The next render resolves lenses near the viewport.
                cx.notify();
            })
            .ok();
        })
    }

    /// `workspace/codeLens/refresh`: request all again.
    pub(super) fn refresh_code_lens(&mut self, cx: &mut Context<Self>) {
        self.lsp.lenses.clear();
        cx.notify();
    }

    /// The lens just clicked in the active editor.
    pub(super) fn run_code_lens(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let Some(command) = view.update(cx, |v, _| v.take_clicked_lens()) else { return };
        let args = &command["arguments"];
        match command["command"].as_str().unwrap_or("") {
            "rust-analyzer.runSingle" => self.run_runnable(&args[0], window, cx),
            "rust-analyzer.debugSingle" => self.debug_runnable(args[0].clone(), window, cx),
            "rust-analyzer.showReferences" | "editor.action.showReferences" => self.show_lens_references(&view, args, window, cx),
            // Ctrl+click on an inlay hint part (`EditorView`): `[uri, range]`.
            "editor.action.goToLocation" => {
                if let Some(path) = args[0].as_str().and_then(lsp::uri_to_path) {
                    self.open_location(path, &args[1], window, cx);
                }
            }
            _ => self.execute_command(&view, &command, window, cx),
        }
    }

    /// `[uri, position, locations[]]`: cursor to the lens position, then its locations in peek.
    fn show_lens_references(&mut self, view: &Entity<EditorView>, args: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let locations: Vec<(PathBuf, Value)> = args[2]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| Some((lsp::uri_to_path(l["uri"].as_str()?)?, l["range"].clone())))
            .collect();
        if locations.is_empty() {
            return self.show_message("No references found".into(), cx);
        }
        view.update(cx, |v, cx| {
            let at = serde_json::json!({"start": &args[1], "end": &args[1]});
            let r = range(&v.editor.buffer(), &at);
            if let Some(r) = r {
                v.select_range(r, cx);
            }
        });
        self.show_peek("References", locations, false, window, cx);
    }

    /// `rust-analyzer.runSingle`: run in a new terminal.
    fn run_runnable(&mut self, runnable: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some((program, args, cwd)) = runnable_command(runnable) else {
            return self.show_message("This runnable is not supported".into(), cx);
        };
        self.run_in_terminal(cwd, shell_line(&program, &args), window, cx);
    }

    /// `rust-analyzer.debugSingle`: build the target via cargo in the background, then debug
    /// its executable with the `lldb` adapter.
    fn debug_runnable(&mut self, runnable: Value, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((build, exe_args)), Some((program, _, cwd))) = (debug_build(&runnable), runnable_command(&runnable)) else {
            return self.show_message("This runnable cannot be debugged".into(), cx);
        };
        let Some(root) = cwd.or_else(|| self.project.as_ref().map(|p| p.root.clone())) else { return };
        let label = runnable["label"].as_str().unwrap_or("Debug").to_string();
        self.show_message(format!("Building {label}…"), cx);
        let dir = root.clone();
        let build_task = cx.background_executor().spawn(async move {
            let out = platform::background_command(&program).args(&build).current_dir(&dir).output();
            out.map_err(|e| e.to_string()).and_then(|o| {
                built_executable(&String::from_utf8_lossy(&o.stdout)).ok_or_else(|| {
                    let err = String::from_utf8_lossy(&o.stderr);
                    err.lines().rev().find(|l| l.contains("error")).unwrap_or("no executable was built").trim().to_string()
                })
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let built = build_task.await;
            this.update_in(cx, |this, window, cx| match built {
                Ok(exe) => {
                    let config = dap::LaunchConfig {
                        name: label,
                        type_: "lldb".into(),
                        request: "launch".into(),
                        program: Some(exe),
                        args: exe_args,
                        cwd: Some(root.to_string_lossy().into_owned()),
                        env: BTreeMap::new(),
                        extra: Map::new(),
                    };
                    this.launch_session(config, root, window, cx);
                }
                Err(e) => this.show_message(format!("Debug build failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn groups_lenses_and_builds_runnable_commands() {
        let buffer = Buffer::from_text("fn main() {}\n\n#[test]\nfn t() {}");
        let at = |line: u64, ch: u64| json!({"start": {"line": line, "character": ch}, "end": {"line": line, "character": ch + 2}});
        let list = [
            json!({"range": at(3, 3), "command": {"title": "▶ Run Test", "command": "rust-analyzer.runSingle"}}),
            json!({"range": at(0, 3), "command": {"title": "▶ Run", "command": "rust-analyzer.runSingle"}}),
            json!({"range": at(0, 3), "command": {"title": "Debug", "command": "rust-analyzer.debugSingle"}}),
            json!({"range": at(0, 0), "data": {}}),
            json!({"range": at(2, 0), "data": {}}),
        ];
        let titles = |pending| {
            code_lenses(&buffer, &list, pending)
                .iter()
                .map(|l| (l.offset, l.items.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>()))
                .collect::<Vec<_>>()
        };
        let run = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(titles(false), [(0, run(&["▶ Run", "Debug"])), (22, run(&["▶ Run Test"]))], "without resolve: empty lenses are dropped");
        assert_eq!(
            titles(true),
            [(0, run(&["▶ Run", "Debug"])), (14, run(&[""])), (22, run(&["▶ Run Test"]))],
            "awaiting resolve: row reserved, except lines that already have a title"
        );
        let resolving = HashSet::from([4]);
        assert_eq!(to_resolve(&list, &(0..3), &HashSet::new()), [3, 4]);
        assert_eq!(to_resolve(&list, &(0..2), &resolving), [3], "outside the viewport and those being requested are skipped");

        let test = json!({"label": "test t", "kind": "cargo", "args": {
            "cwd": "/p", "cargoArgs": ["test", "--package", "demo", "--bin", "demo"], "executableArgs": ["tests::t", "--exact"]
        }});
        let (program, args, cwd) = runnable_command(&test).unwrap();
        assert_eq!(cwd, Some(PathBuf::from("/p")));
        assert_eq!(shell_line(&program, &args), "cargo test --package demo --bin demo \"--\" tests::t --exact");
        assert_eq!(shell_line("x", &["a b".into(), String::new()]), "x \"a b\" \"\"");

        let (build, exe) = debug_build(&test).unwrap();
        assert_eq!(build, ["test", "--no-run", "--package", "demo", "--bin", "demo", "--message-format=json"]);
        assert_eq!(exe, ["tests::t", "--exact"]);
        let run = json!({"kind": "cargo", "args": {"cargoArgs": ["run", "--bin", "demo"]}});
        assert_eq!(debug_build(&run).unwrap().0[0], "build");

        let out = "{\"reason\":\"compiler-artifact\",\"executable\":null}\n{\"reason\":\"compiler-artifact\",\"executable\":\"/t/demo-1\"}\n{\"reason\":\"build-finished\"}";
        assert_eq!(built_executable(out).as_deref(), Some("/t/demo-1"));
    }
}
