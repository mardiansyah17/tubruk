//! Local History: copies of file contents each time it's saved, independent of git, so old versions
//! can be compared and restored. One folder per file (name = hash of its path) containing one
//! file per snapshot named after the save time in milliseconds since the epoch, plus `path` holding
//! the original path. Snapshots from auto save get the `-auto` suffix.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Files larger than this are not recorded.
const MAX_BYTES: usize = 1024 * 1024;
/// Successive auto saves within this window (counted from the start of the last auto snapshot) overwrite
/// that snapshot, so `afterDelay` doesn't use up the snapshot quota within a few minutes.
const AUTO_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct LocalHistory {
    root: PathBuf,
}

/// One snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub time: SystemTime,
    pub file: PathBuf,
    /// From auto save, not a manual save.
    pub auto: bool,
}

impl HistoryEntry {
    pub fn read(&self) -> io::Result<String> {
        std::fs::read_to_string(&self.file)
    }
}

/// FNV-1a 64-bit: stable across Rust versions (unlike `DefaultHasher`), so folder names stay the same.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl LocalHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn dir(&self, path: &Path) -> PathBuf {
        self.root.join(format!("{:016x}", fnv(&path.to_string_lossy())))
    }

    /// Snapshots of `path`, newest first.
    pub fn entries(&self, path: &Path) -> Vec<HistoryEntry> {
        let Ok(dir) = std::fs::read_dir(self.dir(path)) else { return Vec::new() };
        let mut out: Vec<(u64, HistoryEntry)> = dir
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let (millis, auto) = name.strip_suffix("-auto").map_or((name.as_str(), false), |m| (m, true));
                let t: u64 = millis.parse().ok()?;
                Some((t, HistoryEntry { time: UNIX_EPOCH + Duration::from_millis(t), file: e.path(), auto }))
            })
            .collect();
        out.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        out.into_iter().map(|(_, e)| e).collect()
    }

    /// Record `text` as the newest snapshot of `path` (skipped if equal to the last snapshot
    /// or too large), then drop the oldest until `max` remain and those older
    /// than `max_age`. `auto` = from auto save: overwrites the last auto snapshot if still
    /// within `AUTO_WINDOW`.
    pub fn record(&self, path: &Path, text: &str, max: usize, max_age: Option<Duration>, auto: bool) -> io::Result<()> {
        self.record_at(path, text, max, max_age, auto, SystemTime::now())
    }

    fn record_at(&self, path: &Path, text: &str, max: usize, max_age: Option<Duration>, auto: bool, now: SystemTime) -> io::Result<()> {
        if max == 0 || text.len() > MAX_BYTES {
            return Ok(());
        }
        let entries = self.entries(path);
        let latest = entries.first();
        if latest.and_then(|e| e.read().ok()).as_deref() == Some(text) {
            return Ok(());
        }
        let dir = self.dir(path);
        std::fs::create_dir_all(&dir)?;
        if entries.is_empty() {
            std::fs::write(dir.join("path"), path.to_string_lossy().as_bytes())?;
        }
        // ponytail: an overwritten snapshot keeps the window-start name, so the time shown can be
        // up to `AUTO_WINDOW` earlier; store the end time separately if that becomes a problem.
        let (file, older) = match latest {
            Some(e) if auto && e.auto && now.duration_since(e.time).is_ok_and(|d| d < AUTO_WINDOW) => (e.file.clone(), &entries[1..]),
            _ => {
                // Two saves in the same millisecond still get different names and the correct order.
                let time = millis(now).max(latest.map_or(0, |e| millis(e.time) + 1));
                (dir.join(format!("{time}{}", if auto { "-auto" } else { "" })), &entries[..])
            }
        };
        std::fs::write(&file, text)?;
        let cutoff = max_age.and_then(|age| now.checked_sub(age));
        for (i, old) in older.iter().enumerate() {
            if i + 1 >= max || cutoff.is_some_and(|c| old.time < c) {
                let _ = std::fs::remove_file(&old.file);
            }
        }
        Ok(())
    }

    /// Before the first recorded save: the content of `path` on disk becomes the initial snapshot, so the version
    /// before it was edited here can be restored too.
    pub fn seed(&self, path: &Path, max: usize, max_age: Option<Duration>) -> io::Result<()> {
        if !self.entries(path).is_empty() {
            return Ok(());
        }
        match std::fs::read_to_string(path) {
            Ok(text) => self.record(path, &text, max, max_age, false),
            Err(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_dedupes_and_prunes() {
        let root = std::env::temp_dir().join(format!("ce-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let file = root.join("a.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&file, "initial").unwrap();
        let history = LocalHistory::new(root.join("history"));

        history.seed(&file, 3, None).unwrap();
        history.seed(&file, 3, None).unwrap();
        for text in ["one", "one", "two", "three"] {
            history.record(&file, text, 3, None, false).unwrap();
        }
        let texts: Vec<String> = history.entries(&file).iter().map(|e| e.read().unwrap()).collect();
        let other = history.entries(&root.join("b.txt"));
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(texts, ["three", "two", "one"], "newest first, duplicates skipped, oldest dropped");
        assert!(other.is_empty());
    }

    #[test]
    fn merges_auto_saves_and_drops_old_entries() {
        let root = std::env::temp_dir().join(format!("ce-history-auto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let file = root.join("a.txt");
        let history = LocalHistory::new(root.join("history"));
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let day = Duration::from_secs(86400);
        let texts = |h: &LocalHistory| -> Vec<String> { h.entries(&file).iter().map(|e| e.read().unwrap()).collect() };

        let steps = [("initial", false, 0), ("a", true, 1), ("ab", true, 30), ("abc", true, 90), ("abcd", false, 100), ("abcde", true, 101)];
        for (text, auto, secs) in steps {
            history.record_at(&file, text, 50, None, auto, at(secs)).unwrap();
        }
        let merged = texts(&history);
        let autos: Vec<bool> = history.entries(&file).iter().map(|e| e.auto).collect();
        history.record_at(&file, "new", 50, Some(7 * day), false, t0 + 10 * day).unwrap();
        let aged = texts(&history);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(merged, ["abcde", "abcd", "abc", "ab", "initial"], "auto within 1 minute overwrites; manual is never overwritten");
        assert_eq!(autos, [true, false, true, true, false]);
        assert_eq!(aged, ["new"], "older than 7 days dropped");
    }
}
