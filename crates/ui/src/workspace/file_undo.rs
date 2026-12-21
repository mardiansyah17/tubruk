//! Undo/redo of explorer file operations (create, delete, rename/move, copy, overwrite), without GPUI.
//!
//! Each operation is stored as a sequence of move steps `from` → `to`. Whatever "disappears" (deleted,
//! overwritten, or created then undone) is moved to a stash folder in temp, so undo and redo
//! both only move paths: undo runs the reversed steps from the back.
// ponytail: stash in temp; deleting a large folder on another drive copies it first (slow), and the stash
// is left behind if the editor crashes. Switch to the Recycle Bin via `platform` if that gets in the way.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Number of operations that can be undone; older ones are dropped along with their stash contents.
const LIMIT: usize = 50;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Step {
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Default)]
pub(super) struct FileHistory {
    /// Operations already performed: the contents of each step are at `to`.
    undo: Vec<Vec<Step>>,
    /// Operations already undone: the contents of each step are at `from`.
    redo: Vec<Vec<Step>>,
    stash: Option<PathBuf>,
    next: usize,
}

impl FileHistory {
    /// A new unused path in the stash (its folder is created on first use).
    pub fn stash_path(&mut self) -> PathBuf {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = self.stash.get_or_insert_with(|| {
            std::env::temp_dir().join(format!("tubruk-undo-{}-{}", std::process::id(), ID.fetch_add(1, Ordering::Relaxed)))
        });
        let _ = std::fs::create_dir_all(&*dir);
        self.next += 1;
        dir.join(self.next.to_string())
    }

    pub fn in_stash(&self, path: &Path) -> bool {
        self.stash.as_ref().is_some_and(|s| path.starts_with(s))
    }

    /// A new operation was performed: the remaining redo no longer applies.
    pub fn record(&mut self, steps: Vec<Step>) {
        if steps.is_empty() {
            return;
        }
        for op in std::mem::take(&mut self.redo) {
            self.discard(&op, false);
        }
        self.undo.push(steps);
        if self.undo.len() > LIMIT {
            let old = self.undo.remove(0);
            self.discard(&old, true);
        }
    }

    /// Steps to run for undo (already reversed), and move them to redo.
    pub fn undo(&mut self) -> Option<Vec<Step>> {
        let op = self.undo.pop()?;
        let steps = op.iter().rev().map(|s| Step { from: s.to.clone(), to: s.from.clone() }).collect();
        self.redo.push(op);
        Some(steps)
    }

    pub fn redo(&mut self) -> Option<Vec<Step>> {
        let op = self.redo.pop()?;
        self.undo.push(op.clone());
        Some(op)
    }

    /// An operation whose steps failed to run: dropped from the history.
    pub fn forget_last(&mut self, undone: bool) {
        let op = if undone { self.redo.pop() } else { self.undo.pop() };
        if let Some(op) = op {
            self.discard(&op, !undone);
        }
    }

    /// Delete the stash contents of a dropped operation (`done`: contents at `to`, otherwise at `from`).
    fn discard(&self, op: &[Step], done: bool) {
        for s in op {
            let held = if done { &s.to } else { &s.from };
            if self.in_stash(held) {
                remove(held);
            }
        }
    }
}

impl Drop for FileHistory {
    fn drop(&mut self) {
        if let Some(dir) = &self.stash {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn remove(path: &Path) {
    let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
}

/// Move a file/folder; across drives (temp on C:, project on D:) it is copied then deleted.
pub(super) fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    super::sidebar::copy_all(from, to)?;
    match from.is_dir() {
        true => std::fs::remove_dir_all(from),
        false => std::fs::remove_file(from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_and_replace_roundtrip_through_stash() {
        let root = std::env::temp_dir().join(format!("tubruk-file-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        std::fs::write(&a, "old").unwrap();
        std::fs::write(&b, "from outside").unwrap();
        let run = |steps: Vec<Step>| steps.iter().for_each(|s| move_path(&s.from, &s.to).unwrap());

        let mut h = FileHistory::default();
        // Overwrite a.txt with a copy of b.txt: old a goes to the stash, the copy goes in.
        let old = h.stash_path();
        move_path(&a, &old).unwrap();
        std::fs::copy(&b, &a).unwrap();
        let copy = h.stash_path();
        h.record(vec![Step { from: a.clone(), to: old.clone() }, Step { from: copy.clone(), to: a.clone() }]);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "from outside");

        run(h.undo().unwrap());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "old", "undo restores the overwritten file");
        assert!(copy.exists(), "copy is kept for redo");
        run(h.redo().unwrap());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "from outside");

        // A new operation after undo drops redo along with its stash contents.
        run(h.undo().unwrap());
        h.record(vec![Step { from: b.clone(), to: root.join("c.txt") }]);
        assert!(!copy.exists());
        assert!(h.redo().is_none());

        let stash = h.stash.clone().unwrap();
        drop(h);
        assert!(!stash.exists(), "stash is deleted when the history is dropped");
        let _ = std::fs::remove_dir_all(&root);
    }
}
