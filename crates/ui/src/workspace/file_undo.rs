//! Undo/redo of explorer file operations (create, delete, rename/move, copy, overwrite), without GPUI.
//!
//! Whatever "disappears" (deleted, overwritten, or created then undone) goes to the Recycle Bin and is renamed back
//! from there. Drives without a bin use a stash folder in temp instead, which copies; that's why everything here
//! except a rename runs on the background executor.
// ponytail: the stash is left behind if the editor crashes.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Number of operations that can be undone; older ones are dropped along with their stash contents.
const LIMIT: usize = 50;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Step {
    Rename { from: PathBuf, to: PathBuf },
    /// `path` was put away; `held` is where it lies now (`None` while it is in place, or if the OS didn't tell).
    Delete { path: PathBuf, held: Option<PathBuf> },
    /// `path` was created or copied; `held` is set while that is undone.
    Create { path: PathBuf, held: Option<PathBuf> },
}

/// Holding place in temp for drives without a Recycle Bin. Shared with running operations, so it outlives them.
pub(super) struct Stash {
    dir: OnceLock<PathBuf>,
    next: AtomicUsize,
    bin: fn(&Path) -> io::Result<Option<PathBuf>>,
}

impl Default for Stash {
    fn default() -> Self {
        Self::with_bin(platform::trash::put)
    }
}

impl Stash {
    fn with_bin(bin: fn(&Path) -> io::Result<Option<PathBuf>>) -> Self {
        Self { dir: OnceLock::new(), next: AtomicUsize::new(0), bin }
    }

    /// A new unused path in the stash (its folder is created on first use).
    pub fn path(&self) -> PathBuf {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = self.dir.get_or_init(|| std::env::temp_dir().join(format!("tubruk-undo-{}-{}", std::process::id(), ID.fetch_add(1, Ordering::Relaxed))));
        let _ = std::fs::create_dir_all(dir);
        dir.join(self.next.fetch_add(1, Ordering::Relaxed).to_string())
    }

    fn contains(&self, path: &Path) -> bool {
        self.dir.get().is_some_and(|dir| path.starts_with(dir))
    }

    /// Take `path` away so that it can come back: to the Recycle Bin, or the stash if there is none.
    pub fn put_away(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        match (self.bin)(path) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                let held = self.path();
                move_path(path, &held)?;
                Ok(Some(held))
            }
            result => result,
        }
    }

    /// Bring back what [`Self::put_away`] took from `path`.
    pub fn bring_back(&self, held: &Path, path: &Path) -> io::Result<()> {
        match self.contains(held) {
            true => move_path(held, path),
            false => platform::trash::restore(held, path),
        }
    }

    /// Undo (or redo) an operation, from the last step to the first (or the other way around). `Rename` steps are the
    /// workspace's job, because open tabs follow them.
    pub fn run(&self, op: &mut [Step], undo: bool) -> io::Result<()> {
        let steps: Vec<&mut Step> = if undo { op.iter_mut().rev().collect() } else { op.iter_mut().collect() };
        for step in steps {
            let (path, held, vanish) = match step {
                Step::Rename { .. } => continue,
                Step::Delete { path, held } => (path, held, !undo),
                Step::Create { path, held } => (path, held, undo),
            };
            if vanish {
                *held = self.put_away(path)?;
            } else {
                let item = held.as_deref().ok_or_else(|| io::Error::other(format!("restore {} from the {}", path.display(), platform::trash::NAME)))?;
                self.bring_back(item, path)?;
                *held = None;
            }
        }
        Ok(())
    }
}

impl Drop for Stash {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.get() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[derive(Default)]
pub(super) struct FileHistory {
    undo: Vec<Vec<Step>>,
    redo: Vec<Vec<Step>>,
    pub stash: Arc<Stash>,
}

impl FileHistory {
    /// A new operation was performed: the remaining redo no longer applies.
    pub fn record(&mut self, steps: Vec<Step>) {
        if steps.is_empty() {
            return;
        }
        for op in std::mem::take(&mut self.redo) {
            self.discard(&op);
        }
        self.done(steps, false);
    }

    /// The operation to undo (or redo). Hand it back through [`Self::done`] once that succeeded.
    pub fn take(&mut self, undo: bool) -> Option<Vec<Step>> {
        if undo { self.undo.pop() } else { self.redo.pop() }
    }

    /// `op` was undone (or done again).
    pub fn done(&mut self, op: Vec<Step>, undone: bool) {
        if undone {
            return self.redo.push(op);
        }
        self.undo.push(op);
        if self.undo.len() > LIMIT {
            let old = self.undo.remove(0);
            self.discard(&old);
        }
    }

    /// Delete the stash contents of a dropped operation; the Recycle Bin is the user's to empty.
    fn discard(&self, op: &[Step]) {
        for step in op {
            if let Step::Delete { held: Some(held), .. } | Step::Create { held: Some(held), .. } = step
                && self.stash.contains(held)
            {
                let _ = remove(held);
            }
        }
    }
}

/// Delete a file, or a folder with its contents, for good.
pub(super) fn remove(path: &Path) -> io::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// Move a file/folder to an unused path; across drives (temp on C:, project on D:) it is copied then deleted.
fn move_path(from: &Path, to: &Path) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} already exists", to.display())));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_new(from, to)?;
    remove(from)
}

/// Copy to an unused path; a copy that failed halfway is removed again.
pub(super) fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    super::sidebar::copy_all(from, to).inspect_err(|_| {
        let _ = remove(to);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No Recycle Bin: tests must not leave anything in the user's.
    fn history() -> FileHistory {
        FileHistory { stash: Arc::new(Stash::with_bin(|_| Err(io::ErrorKind::Unsupported.into()))), ..Default::default() }
    }

    fn step(h: &mut FileHistory, undo: bool) -> io::Result<()> {
        let mut op = h.take(undo).unwrap();
        h.stash.run(&mut op, undo)?;
        h.done(op, undo);
        Ok(())
    }

    #[test]
    fn delete_and_replace_roundtrip_through_stash() {
        let root = std::env::temp_dir().join(format!("tubruk-file-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        std::fs::write(&a, "old").unwrap();
        std::fs::write(&b, "from outside").unwrap();
        let read = || std::fs::read_to_string(&a).unwrap();

        let mut h = history();
        // Overwrite a.txt with a copy of b.txt.
        let held = h.stash.put_away(&a).unwrap();
        copy_new(&b, &a).unwrap();
        h.record(vec![Step::Delete { path: a.clone(), held }, Step::Create { path: a.clone(), held: None }]);
        assert_eq!(read(), "from outside");
        step(&mut h, true).unwrap();
        assert_eq!(read(), "old", "undo restores the overwritten file");
        step(&mut h, false).unwrap();
        assert_eq!(read(), "from outside");

        // A new operation after undo drops redo along with its stash contents.
        step(&mut h, true).unwrap();
        let dir = h.stash.dir.get().unwrap().clone();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "the copy is kept for redo");
        h.record(vec![Step::Rename { from: b.clone(), to: root.join("c.txt") }]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(h.take(false).is_none());

        drop(h);
        assert!(!dir.exists(), "stash is deleted when the history is dropped");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_never_overwrites_a_newer_file() {
        let root = std::env::temp_dir().join(format!("tubruk-file-undo-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        std::fs::write(&a, "deleted").unwrap();
        let mut h = history();
        let held = h.stash.put_away(&a).unwrap();
        h.record(vec![Step::Delete { path: a.clone(), held }]);
        std::fs::write(&a, "newer").unwrap();
        assert_eq!(step(&mut h, true).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "newer");
        // A deletion whose place in the bin is unknown can't be undone, but says so.
        h.record(vec![Step::Delete { path: a.clone(), held: None }]);
        assert!(step(&mut h, true).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failing_bin_does_not_fall_back_to_copying() {
        let stash = Stash::with_bin(|_| Err(io::Error::other("in use")));
        assert!(stash.put_away(Path::new("x")).is_err());
        assert!(stash.dir.get().is_none(), "only a missing bin uses the stash");
    }
}
