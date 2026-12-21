//! Fallback for the `#` picker (workspace symbols) while no language server is ready yet: an index
//! of tree-sitter `tags.scm` symbols of all project files, built in the background when first needed
//! and dropped when project files change.

use std::path::PathBuf;
use std::sync::Arc;

use editor::{Buffer, Editor};
use gpui::Context;

use super::Workspace;
use super::language::{SymbolEntry, outline_entries};

/// Limits on indexed files and their size, so huge repos don't make indexing slow.
// ponytail: files over the limit are skipped, and the index is rebuilt in full whenever a file changes;
// update per file from the file watcher if large repos get slow.
const MAX_FILES: usize = 5000;
const MAX_BYTES: u64 = 512 * 1024;
/// At most this many results are shown.
const MAX_RESULTS: usize = 300;

/// Symbols of all `files` whose language has `tags.scm`.
fn index_files(files: &[PathBuf]) -> Vec<SymbolEntry> {
    files
        .iter()
        .take(MAX_FILES)
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_BYTES))
        .filter_map(|path| {
            let editor = Editor::new(Buffer::from_text(""), Some(path.clone()));
            if !editor.language().is_some_and(|l| l.has_tags()) {
                return None;
            }
            let text = std::fs::read_to_string(path).ok()?;
            Some(outline_entries(&Editor::new(Buffer::from_text(&text), Some(path.clone())), path))
        })
        .flatten()
        .collect()
}

/// Symbols whose name fuzzy-matches `query`, best score first (empty query: index order).
fn search(index: &[SymbolEntry], query: &str) -> Vec<SymbolEntry> {
    let mut scored: Vec<(i64, usize)> =
        index.iter().enumerate().filter_map(|(i, e)| project::fuzzy_score(query, &e.name).map(|s| (s, i))).collect();
    scored.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
    scored.into_iter().take(MAX_RESULTS).map(|(_, i)| index[i].clone()).collect()
}

impl Workspace {
    /// Fills the `#` picker from the tree-sitter index for `query`; the index is built first if missing.
    pub(super) fn tree_sitter_workspace_symbols(&mut self, query: &str, cx: &mut Context<Self>) {
        if let Some(index) = &self.symbol_index {
            let entries = search(index, query);
            return self.set_picker_symbols('#', entries, cx);
        }
        let Some(project) = self.project.clone() else { return };
        if let Some(p) = &mut self.picker {
            p.loading = true;
        }
        if self.symbol_index_task.is_some() {
            return;
        }
        self.symbol_index_task = Some(cx.spawn(async move |this, cx| {
            let index = cx.background_executor().spawn(async move { index_files(&project.files()) }).await;
            this.update(cx, |this, cx| {
                this.symbol_index = Some(Arc::new(index));
                this.symbol_index_task = None;
                // The picker is still waiting for this fallback: show it for the current text.
                let query = this.picker.as_ref().filter(|p| p.mode == Some('#') && p.loading).and_then(|p| p.symbol_query.clone());
                if let Some(query) = query {
                    this.tree_sitter_workspace_symbols(&query, cx);
                }
            })
            .ok();
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_tagged_files_and_searches_fuzzy() {
        let dir = std::env::temp_dir().join(format!("ce-symbol-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rs = dir.join("a.rs");
        std::fs::write(&rs, "struct Shape;\nfn area_of() {}\nfn main() {}\n").unwrap();
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, "fn not_code() {}").unwrap();
        let index = index_files(&[rs.clone(), txt, dir.join("missing.rs")]);
        let _ = std::fs::remove_dir_all(&dir);

        let names: Vec<&str> = index.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Shape", "area_of", "main"], "only files with tags.scm");
        assert!(index.iter().all(|e| e.path == rs));
        let found: Vec<String> = search(&index, "ao").into_iter().map(|e| e.name).collect();
        assert_eq!(found, ["area_of"]);
        assert_eq!(search(&index, "").len(), 3);
    }
}
