//! Language server edits that can touch many files (`WorkspaceEdit`): text edits and file
//! operations (create, rename, delete), a preview in DiffView before applying, symbol rename (F2, with
//! `prepareRename`), file rename from the explorer (`willRenameFiles` updates imports), and honest
//! `workspace/applyEdit` answers (sent after the edit has actually been applied).

use std::path::{Path, PathBuf};
use std::time::Duration;

use editor::Editor;
use gpui::{AppContext, Context, Entity, Window};
use serde_json::{Value, json};

use super::language::{range, text_edits};
use super::{Item, Workspace};
use crate::EditorView;
use crate::diff_view::{CloseDiff, DiffDecision, DiffView, PreviewFile};

/// How long to wait for `workspace/willRenameFiles` before the file is renamed anyway without import edits.
const WILL_RENAME_TIMEOUT: Duration = Duration::from_secs(5);

/// One `WorkspaceEdit` operation, in the same order as in `documentChanges`.
#[derive(Debug, PartialEq)]
pub(super) enum EditOp {
    /// Raw `TextEdit[]` for one file.
    Text(PathBuf, Value),
    Create { path: PathBuf, overwrite: bool, ignore: bool },
    Rename { from: PathBuf, to: PathBuf, overwrite: bool, ignore: bool },
    Delete { path: PathBuf, recursive: bool, ignore: bool },
}

impl EditOp {
    fn path(&self) -> &Path {
        match self {
            EditOp::Text(path, _) | EditOp::Create { path, .. } | EditOp::Delete { path, .. } => path,
            EditOp::Rename { to, .. } => to,
        }
    }
}

/// `WorkspaceEdit` → ordered operations: `documentChanges` if present (its order matters),
/// otherwise `changes` (sorted by path).
pub(super) fn workspace_ops(edit: &Value) -> Vec<EditOp> {
    let uri = |v: &Value| v.as_str().and_then(lsp::uri_to_path);
    let flag = |c: &Value, key: &str| c["options"][key].as_bool().unwrap_or(false);
    if let Some(changes) = edit["documentChanges"].as_array() {
        return changes
            .iter()
            .filter_map(|c| match c["kind"].as_str() {
                Some("create") => Some(EditOp::Create { path: uri(&c["uri"])?, overwrite: flag(c, "overwrite"), ignore: flag(c, "ignoreIfExists") }),
                Some("rename") => Some(EditOp::Rename {
                    from: uri(&c["oldUri"])?,
                    to: uri(&c["newUri"])?,
                    overwrite: flag(c, "overwrite"),
                    ignore: flag(c, "ignoreIfExists"),
                }),
                Some("delete") => Some(EditOp::Delete { path: uri(&c["uri"])?, recursive: flag(c, "recursive"), ignore: flag(c, "ignoreIfNotExists") }),
                _ => Some(EditOp::Text(uri(&c["textDocument"]["uri"])?, c.get("edits")?.clone())),
            })
            .collect();
    }
    let mut ops: Vec<EditOp> = edit["changes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(u, edits)| Some(EditOp::Text(lsp::uri_to_path(u)?, edits.clone())))
        .collect();
    ops.sort_by(|a, b| a.path().cmp(b.path()));
    ops
}

/// Needs review first: touches more than one file, or changes files on disk.
fn needs_preview(ops: &[EditOp]) -> bool {
    let mut paths: Vec<&Path> = ops.iter().map(EditOp::path).collect();
    paths.dedup();
    paths.len() > 1 || ops.iter().any(|op| !matches!(op, EditOp::Text(..)))
}

/// Text `before` after LSP `TextEdit[]` are applied.
fn apply_text(before: &str, edits: &Value, path: &Path) -> String {
    let mut editor = Editor::new(editor::Buffer::from_text(before), Some(path.to_path_buf()));
    let edits = text_edits(&editor.buffer(), edits);
    editor.apply_edits(edits);
    editor.buffer().to_text()
}

/// The server registers `op` (`willRename`, `didRename`) for this path via
/// `workspace.fileOperations.<op>.filters`.
fn file_operation_matches(capabilities: &Value, op: &str, path: &Path, is_dir: bool) -> bool {
    let filters = capabilities["workspace"]["fileOperations"][op]["filters"].as_array().map(Vec::as_slice).unwrap_or_default();
    let path = path.to_string_lossy().replace('\\', "/");
    filters.iter().any(|f| {
        let pattern = &f["pattern"];
        let kind_ok = match pattern["matches"].as_str() {
            Some("file") => !is_dir,
            Some("folder") => is_dir,
            _ => true,
        };
        let ignore_case = pattern["options"]["ignoreCase"].as_bool().unwrap_or(false);
        let glob = pattern["glob"].as_str().and_then(|g| globset::GlobBuilder::new(g).case_insensitive(ignore_case).build().ok());
        f["scheme"].as_str().is_none_or(|s| s == "file") && kind_ok && glob.is_some_and(|g| g.compile_matcher().is_match(&path))
    })
}

/// New path for `path` located inside (or equal to) `from` that is moved to `to`.
/// `to` is already used by another file/folder. A rename that only changes case
/// (`foo.rs` → `Foo.rs`) on a case-insensitive filesystem (Windows) points to the same
/// file, so it's not a conflict.
fn occupied(from: &Path, to: &Path) -> bool {
    to.exists() && std::fs::canonicalize(from).ok() != std::fs::canonicalize(to).ok()
}

pub(super) fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
}

impl Workspace {
    /// Current file text: from the tab that has it open, otherwise from disk.
    fn current_text(&self, path: &Path, cx: &Context<Self>) -> Option<String> {
        match self.views().into_iter().find(|v| v.read(cx).editor.path().as_deref() == Some(path)) {
            Some(view) => Some(view.read(cx).editor.buffer().to_text()),
            None => std::fs::read_to_string(path).ok(),
        }
    }

    /// Apply a `WorkspaceEdit` right now. Files not yet open are opened as tabs
    /// (changes unsaved, one undo step per file); the previously active tab stays
    /// active. Stops at the first failing operation.
    pub(super) fn apply_workspace_edit(&mut self, edit: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let active = self.active_view();
        let result = workspace_ops(edit).into_iter().try_for_each(|op| self.apply_op(op, window, cx));
        if let Some(view) = active {
            self.reveal(&view, window, cx);
        }
        result
    }

    pub(super) fn apply_op(&mut self, op: EditOp, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let shown = |p: &Path| p.display().to_string();
        let parent = |p: &Path| p.parent().map_or(Ok(()), std::fs::create_dir_all).map_err(|e| format!("{}: {e}", shown(p)));
        match op {
            EditOp::Text(path, edits) => {
                let shows_path = |v: &Entity<EditorView>| v.read(cx).editor.path().as_deref() == Some(&path);
                let found = self.active_view().filter(shows_path).or_else(|| self.views().into_iter().find(shows_path));
                let target = found.or_else(|| {
                    self.open_path(path.clone(), window, cx);
                    self.active_view().filter(|v| v.read(cx).editor.path().as_deref() == Some(&path))
                });
                let Some(target) = target else { return Err(format!("could not open {}", shown(&path))) };
                target.update(cx, |v, cx| {
                    let edits = text_edits(&v.editor.buffer(), &edits);
                    v.apply_lsp_edits(edits, cx);
                });
            }
            EditOp::Create { path, overwrite, ignore } => {
                if path.exists() && !overwrite {
                    return if ignore { Ok(()) } else { Err(format!("{} already exists", shown(&path))) };
                }
                parent(&path)?;
                std::fs::write(&path, "").map_err(|e| format!("{}: {e}", shown(&path)))?;
            }
            EditOp::Rename { from, to, overwrite, ignore } => {
                if occupied(&from, &to) && !overwrite {
                    return if ignore { Ok(()) } else { Err(format!("{} already exists", shown(&to))) };
                }
                parent(&to)?;
                std::fs::rename(&from, &to).map_err(|e| format!("{}: {e}", shown(&from)))?;
                for view in self.views() {
                    let new = view.read(cx).editor.path().and_then(|p| moved(&p, &from, &to));
                    if let Some(new) = new {
                        view.update(cx, |v, cx| {
                            v.editor.set_path(new);
                            cx.notify();
                        });
                    }
                }
            }
            EditOp::Delete { path, recursive, ignore } => {
                if !path.exists() {
                    return if ignore { Ok(()) } else { Err(format!("{} does not exist", shown(&path))) };
                }
                self.close_tabs_under(&path, window, cx);
                let removed = match (path.is_dir(), recursive) {
                    (true, true) => std::fs::remove_dir_all(&path),
                    (true, false) => std::fs::remove_dir(&path),
                    (false, _) => std::fs::remove_file(&path),
                };
                removed.map_err(|e| format!("{}: {e}", shown(&path)))?;
            }
        }
        Ok(())
    }

    /// Close editor tabs whose file is `path` or inside folder `path`.
    pub(super) fn close_tabs_under(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let tabs: Vec<(usize, Item)> = self
            .panes
            .iter()
            .flat_map(|p| p.items.iter().map(move |item| (p.id, item.clone())))
            .filter(|(_, item)| matches!(item, Item::Editor(v) if v.read(cx).editor.path().is_some_and(|p| p.starts_with(path))))
            .collect();
        for (pane, item) in tabs {
            self.remove_item(pane, &item, window, cx);
        }
    }

    /// `workspace/applyEdit` from a server: apply, then answer whether it succeeded.
    pub(super) fn answer_apply_edit(&mut self, server: &str, params: Value, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.apply_workspace_edit(&params["edit"], window, cx);
        let answer = match &result {
            Ok(()) => json!({"applied": true}),
            Err(e) => json!({"applied": false, "failureReason": e}),
        };
        if let Err(e) = result {
            self.show_message(format!("Could not apply the language server's edit: {e}"), cx);
        }
        if let Some(s) = self.lsp.servers.get(server) {
            s.client.respond(params[lsp::REQUEST_ID].clone(), answer);
        }
    }

    /// Edit from a rename or code action: a single file is applied directly; more than one file
    /// or file operations are shown first in a preview tab (Apply/Discard).
    pub(super) fn apply_or_preview(&mut self, title: String, edit: Value, window: &mut Window, cx: &mut Context<Self>) {
        let ops = workspace_ops(&edit);
        if ops.is_empty() {
            return;
        }
        if !needs_preview(&ops) {
            if let Err(e) = self.apply_workspace_edit(&edit, window, cx) {
                self.show_message(format!("{title} failed: {e}"), cx);
            }
            return;
        }
        // Text before/after per file; the before content is recorded to detect changes after
        // the preview was created.
        let mut files: Vec<PreviewFile> = Vec::new();
        for op in &ops {
            let (path, after, note) = match op {
                EditOp::Text(path, edits) => {
                    let before = files.iter().rev().find(|f| f.path == *path).map(|f| f.after.clone());
                    let before = before.or_else(|| self.current_text(path, cx)).unwrap_or_default();
                    (path.clone(), apply_text(&before, edits, path), None)
                }
                EditOp::Create { path, .. } => (path.clone(), String::new(), Some("new file".to_string())),
                EditOp::Rename { from, to, .. } => {
                    let name = from.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    let text = self.current_text(from, cx).unwrap_or_default();
                    (to.clone(), text, Some(format!("renamed from {name}")))
                }
                EditOp::Delete { path, .. } => (path.clone(), String::new(), Some("deleted".to_string())),
            };
            match files.iter_mut().find(|f| f.path == path) {
                Some(f) => {
                    f.after = after;
                    f.note = note.or(f.note.take());
                }
                None => {
                    let before = match op {
                        EditOp::Create { .. } => String::new(),
                        EditOp::Rename { from, .. } => self.current_text(from, cx).unwrap_or_default(),
                        _ => self.current_text(&path, cx).unwrap_or_default(),
                    };
                    files.push(PreviewFile { path, before, after, note });
                }
            }
        }
        let snapshot: Vec<(PathBuf, Option<String>)> = ops
            .iter()
            .filter_map(|op| match op {
                EditOp::Text(p, _) | EditOp::Delete { path: p, .. } | EditOp::Rename { from: p, .. } => Some(p.clone()),
                EditOp::Create { .. } => None,
            })
            .map(|p| {
                let text = self.current_text(&p, cx);
                (p, text)
            })
            .collect();
        let root = self.project.as_ref().map(|p| p.root.clone());
        let view = cx.new(|cx| DiffView::preview("refactor".into(), &title, files, root, &self.settings, &self.theme, cx));
        cx.subscribe_in(&view, window, move |this, view, decision: &DiffDecision, window, cx| {
            let item = Item::Diff(view.clone());
            if let Some(pane) = this.panes.iter().find(|p| p.items.contains(&item)).map(|p| p.id) {
                this.remove_item(pane, &item, window, cx);
            }
            if !decision.0 {
                return;
            }
            // File contents changed since the preview was created: the server's edits may hit the wrong spot.
            if snapshot.iter().any(|(p, text)| this.current_text(p, cx) != *text) {
                return this.show_message("Files changed after the preview was created; run the refactoring again.".into(), cx);
            }
            if let Err(e) = this.apply_workspace_edit(&edit, window, cx) {
                this.show_message(format!("{} failed: {e}", title), cx);
            }
        })
        .detach();
        cx.subscribe_in(&view, window, |this, view, _: &CloseDiff, window, cx| {
            let item = Item::Diff(view.clone());
            if let Some(pane) = this.panes.iter().find(|p| p.items.contains(&item)).map(|p| p.id) {
                this.remove_item(pane, &item, window, cx);
            }
        })
        .detach();
        self.add_item(Item::Diff(view), window, cx);
    }

    /// F2: first ask the server (`prepareRename`) whether the symbol at the cursor can be renamed and what
    /// its initial name is, then open the new name input.
    pub(super) fn rename_prompt(&mut self, _: &crate::editor_view::RenameSymbol, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let (offset, word) = {
            let v = view.read(cx);
            let head = v.editor.primary().head;
            let r = v.word_range(head);
            (head, v.editor.buffer().slice(r.start, r.end))
        };
        self.sync_lsp(cx);
        let prepare = self
            .server_for(&view, Some("renameProvider"), cx)
            .is_some_and(|s| s.client.capabilities().is_some_and(|c| c["renameProvider"]["prepareProvider"] == true));
        let request = prepare.then(|| self.lsp_request(&view, "textDocument/prepareRename", json!({}), Some(offset), cx)).flatten();
        let Some(request) = request else {
            if word.is_empty() {
                return self.show_message("Place the cursor on the symbol to rename".into(), cx);
            }
            return self.show_rename_input(view, offset, word, window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                let name = match &result {
                    Ok(Value::Null) => return this.show_message("This element can't be renamed".into(), cx),
                    Err(e) => return this.show_message(format!("Rename: {e}"), cx),
                    Ok(r) => match r["placeholder"].as_str() {
                        Some(p) => p.to_string(),
                        // `Range` or `{range, placeholder}` without a placeholder: the text of the range;
                        // `{defaultBehavior: true}`: the word at the cursor.
                        None => {
                            let v = view.read(cx);
                            let buffer = v.editor.buffer();
                            let r = range(&buffer, r.get("range").unwrap_or(r)).filter(|r| !r.is_empty());
                            r.map_or_else(|| word.clone(), |r| buffer.slice(r.start, r.end))
                        }
                    },
                };
                this.show_rename_input(view, offset, name, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Rename the symbol at `offset` in document `view` to `new_name` across all files.
    pub(super) fn rename_symbol(&mut self, view: Entity<EditorView>, offset: usize, new_name: String, window: &mut Window, cx: &mut Context<Self>) {
        if new_name.trim().is_empty() {
            return;
        }
        let old = {
            let v = view.read(cx);
            let r = v.word_range(offset);
            v.editor.buffer().slice(r.start, r.end)
        };
        let Some(request) = self.lsp_request(&view, "textDocument/rename", json!({"newName": new_name}), Some(offset), cx) else {
            return self.no_server(cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(edit) if !edit.is_null() => this.apply_or_preview(format!("Rename '{old}' to '{new_name}'"), edit, window, cx),
                Ok(_) => this.show_message("This symbol cannot be renamed".into(), cx),
                Err(e) => this.show_message(format!("Rename failed: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Rename a file/folder from the explorer. Servers that registered `willRename` for this path
    /// are asked for their edits first (e.g. imports and `mod`s pointing to that file), the edits are applied, then
    /// the file is moved and the servers are notified (`didRenameFiles`).
    pub(super) fn rename_path(&mut self, from: PathBuf, to: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if from == to {
            return;
        }
        if occupied(&from, &to) {
            let name = to.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            return self.show_message(format!("A file or folder named {name} already exists"), cx);
        }
        let is_dir = from.is_dir();
        let files = json!({"files": [{"oldUri": lsp::path_to_uri(&from), "newUri": lsp::path_to_uri(&to)}]});
        self.sync_lsp(cx);
        let requests: Vec<_> = self
            .lsp
            .servers
            .values()
            .filter(|s| s.client.capabilities().is_some_and(|c| file_operation_matches(c, "willRename", &from, is_dir)))
            .map(|s| s.client.request("workspace/willRenameFiles", files.clone()))
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let timer = cx.background_executor().timer(WILL_RENAME_TIMEOUT);
            let edits = futures::future::select(Box::pin(futures::future::join_all(requests)), Box::pin(timer)).await;
            let edits = match edits {
                futures::future::Either::Left((results, _)) => results.into_iter().filter_map(Result::ok).collect(),
                futures::future::Either::Right(_) => Vec::new(),
            };
            this.update_in(cx, |this, window, cx| {
                for edit in edits.iter().filter(|e| !e.is_null()) {
                    if let Err(e) = this.apply_workspace_edit(edit, window, cx) {
                        this.show_message(format!("Could not update references: {e}"), cx);
                    }
                }
                let op = EditOp::Rename { from: from.clone(), to: to.clone(), overwrite: false, ignore: false };
                if let Err(e) = this.apply_op(op, window, cx) {
                    return this.show_message(format!("Rename failed: {e}"), cx);
                }
                this.explorer.history.record(vec![super::file_undo::Step::Rename { from: from.clone(), to: to.clone() }]);
                for s in this.lsp.servers.values() {
                    if s.client.capabilities().is_some_and(|c| file_operation_matches(c, "didRename", &from, is_dir)) {
                        s.client.notify("workspace/didRenameFiles", files.clone());
                    }
                }
                this.sync_lsp(cx);
                if let Some(project) = this.project.clone() {
                    if let (Ok(f), Ok(t)) = (from.strip_prefix(&project.root), to.strip_prefix(&project.root)) {
                        this.explorer.moved(f, t);
                    }
                    this.explorer.refresh(&project);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_only_rename_is_not_a_conflict() {
        let dir = std::env::temp_dir().join(format!("tubruk-occupied-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "").unwrap();
        std::fs::write(dir.join("b.txt"), "").unwrap();
        assert!(!occupied(&dir.join("a.txt"), &dir.join("A.txt")), "case only");
        assert!(occupied(&dir.join("a.txt"), &dir.join("b.txt")));
        assert!(!occupied(&dir.join("a.txt"), &dir.join("c.txt")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_workspace_edit_operations() {
        let r = json!({"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}});
        let edit = json!({"changes": {"file:///tmp/b.rs": [], "file:///tmp/a.rs": [{"range": r, "newText": "baz"}]}});
        let ops = workspace_ops(&edit);
        assert_eq!(ops.iter().map(EditOp::path).collect::<Vec<_>>(), [Path::new("/tmp/a.rs"), Path::new("/tmp/b.rs")]);
        assert!(needs_preview(&ops), "two files");
        assert!(!needs_preview(&ops[..1]));
        assert_eq!(apply_text("fn foo() {}\r\n", &json!([{"range": r, "newText": "baz"}]), Path::new("a.rs")), "fn baz() {}\r\n", "CRLF preserved");
        let before = "a\r\nfn foo() {}\r\nc\r\n";
        let line1 = json!({"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 6}});
        let after = apply_text(before, &json!([{"range": line1, "newText": "baz"}]), Path::new("a.rs"));
        assert_eq!(git::side_by_side(before, &after).iter().filter(|r| r.changed).count(), 1, "{after:?}");

        let edit = json!({"documentChanges": [
            {"kind": "create", "uri": "file:///tmp/c.rs", "options": {"ignoreIfExists": true}},
            {"textDocument": {"uri": "file:///tmp/c.rs", "version": null}, "edits": []},
            {"kind": "rename", "oldUri": "file:///tmp/a.rs", "newUri": "file:///tmp/d.rs"},
            {"kind": "delete", "uri": "file:///tmp/old", "options": {"recursive": true}},
        ]});
        let ops = workspace_ops(&edit);
        assert_eq!(ops[0], EditOp::Create { path: "/tmp/c.rs".into(), overwrite: false, ignore: true });
        assert!(matches!(&ops[1], EditOp::Text(p, _) if p == Path::new("/tmp/c.rs")));
        assert_eq!(ops[2], EditOp::Rename { from: "/tmp/a.rs".into(), to: "/tmp/d.rs".into(), overwrite: false, ignore: false });
        assert_eq!(ops[3], EditOp::Delete { path: "/tmp/old".into(), recursive: true, ignore: false });
        assert!(needs_preview(&ops[..2]), "file operations are always reviewed");
    }

    #[test]
    fn matches_file_operation_filters_and_moves_paths() {
        let caps = json!({"workspace": {"fileOperations": {"willRename": {"filters": [
            {"scheme": "file", "pattern": {"glob": "**/*.rs", "matches": "file"}},
            {"scheme": "file", "pattern": {"glob": "**", "matches": "folder"}},
        ]}}}});
        assert!(file_operation_matches(&caps, "willRename", Path::new("/p/src/a.rs"), false));
        assert!(!file_operation_matches(&caps, "willRename", Path::new("/p/src/a.txt"), false));
        assert!(file_operation_matches(&caps, "willRename", Path::new("/p/src"), true));
        assert!(!file_operation_matches(&caps, "didRename", Path::new("/p/src/a.rs"), false), "not registered");

        assert_eq!(moved(Path::new("/p/a.rs"), Path::new("/p/a.rs"), Path::new("/p/b.rs")), Some("/p/b.rs".into()));
        assert_eq!(moved(Path::new("/p/src/x.rs"), Path::new("/p/src"), Path::new("/p/lib")), Some("/p/lib/x.rs".into()));
        assert_eq!(moved(Path::new("/p/srcx/x.rs"), Path::new("/p/src"), Path::new("/p/lib")), None);
    }
}
