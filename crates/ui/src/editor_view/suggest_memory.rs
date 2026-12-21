//! Which completion suggestion is highlighted when the list shows (`editor.suggestSelection`): the
//! first, the most recently used, or the most recently used for the same prefix. The memory is
//! shared by all editors (GPUI `Global`), per project folder and language, and stored in
//! `<config>/suggest-memory.json` so it persists across sessions.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{App, Global};

const FILE: &str = "suggest-memory.json";

/// Entry limit per map (all projects); the least recently used ones are dropped.
const MAX: usize = 2000;

/// Delay after a suggestion is accepted before the memory is written to disk (crash-safe, without writing
/// every time Tab is pressed).
const SAVE_DELAY: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct SuggestMemory {
    /// There are changes not yet written to disk.
    dirty: bool,
    /// A delayed write is already scheduled.
    save_pending: bool,
    /// Last-used time (Unix milliseconds, always increasing), so it can be compared with
    /// entries written by other Tubruk processes when merging.
    seq: u64,
    /// `scope/label` → (kind, last-used order).
    recent: HashMap<String, (u64, u64)>,
    /// `scope/typed prefix` → (label, kind, order).
    prefixes: HashMap<String, (String, u64, u64)>,
}

impl Global for SuggestMemory {}

/// Suggestions that passed the filter, sorted by score.
pub(crate) struct Candidate<'a> {
    pub(crate) label: &'a str,
    pub(crate) kind: u64,
    pub(crate) preselect: bool,
    pub(crate) score: i64,
}

/// Memory key: project folder (if any) and language, like VS Code remembering per
/// workspace.
pub(crate) fn scope(project: Option<&Path>, language: &str) -> String {
    match project {
        Some(root) => format!("{}|{language}", root.display()),
        None => language.to_string(),
    }
}

/// Shared memory; read from `<config>` on first use.
pub(crate) fn memory(cx: &mut App) -> &mut SuggestMemory {
    if !cx.has_global::<SuggestMemory>() {
        cx.set_global(platform::config_dir().map(|dir| SuggestMemory::load(&dir)).unwrap_or_default());
    }
    cx.global_mut::<SuggestMemory>()
}

/// Write the memory to `<config>` if it changed (window closed, app exits).
pub(crate) fn save(cx: &mut App) {
    if let Some(dir) = platform::config_dir()
        && cx.has_global::<SuggestMemory>()
    {
        // ponytail: called when the window closes, so a write failure can't be shown;
        // only the suggestion order is lost.
        cx.global_mut::<SuggestMemory>().save(&dir).ok();
    }
}

/// Suggestion `label` accepted after typing `prefix`; written to disk `SAVE_DELAY` later.
pub(crate) fn memorize(cx: &mut App, scope: &str, prefix: &str, label: &str, kind: u64) {
    let memory = memory(cx);
    memory.memorize(scope, prefix, label, kind);
    if !std::mem::replace(&mut memory.save_pending, true) {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            cx.update(|cx| {
                cx.global_mut::<SuggestMemory>().save_pending = false;
                save(cx);
            });
        })
        .detach();
    }
}

impl SuggestMemory {
    /// Contents of `<dir>/suggest-memory.json`; empty if missing or corrupt.
    fn load(dir: &Path) -> Self {
        type Saved = (u64, HashMap<String, (u64, u64)>, HashMap<String, (String, u64, u64)>);
        let saved: Option<Saved> = std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        saved.map(|(seq, recent, prefixes)| Self { seq, recent, prefixes, ..Self::default() }).unwrap_or_default()
    }

    /// Write to `<dir>`, merged first with the current file contents so suggestions accepted in
    /// other Tubruk processes are not overwritten.
    fn save(&mut self, dir: &Path) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        self.merge(Self::load(dir));
        let json = serde_json::to_vec(&(self.seq, &self.recent, &self.prefixes)).map_err(io::Error::other)?;
        std::fs::create_dir_all(dir)?;
        platform::write_atomic(&dir.join(FILE), &json)?;
        self.dirty = false;
        Ok(())
    }

    /// Take the newer entries from `other`; those older than the limit are dropped again.
    fn merge(&mut self, other: Self) {
        fn newer<V>(map: &mut HashMap<String, V>, other: HashMap<String, V>, seq: impl Fn(&V) -> u64) {
            for (key, value) in other {
                match map.entry(key) {
                    Entry::Occupied(mut e) if seq(e.get()) < seq(&value) => _ = e.insert(value),
                    Entry::Occupied(_) => {}
                    Entry::Vacant(e) => _ = e.insert(value),
                }
            }
            trim(map, seq);
        }
        self.seq = self.seq.max(other.seq);
        newer(&mut self.recent, other.recent, |v| v.1);
        newer(&mut self.prefixes, other.prefixes, |v| v.2);
    }

    /// Suggestion `label` accepted after typing `prefix`.
    pub(crate) fn memorize(&mut self, scope: &str, prefix: &str, label: &str, kind: u64) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        self.dirty = true;
        self.seq = (self.seq + 1).max(now);
        self.recent.insert(format!("{scope}/{label}"), (kind, self.seq));
        trim(&mut self.recent, |v| v.1);
        if !prefix.is_empty() {
            self.prefixes.insert(format!("{scope}/{prefix}"), (label.to_string(), kind, self.seq));
            trim(&mut self.prefixes, |v| v.2);
        }
    }

    /// Index in `items` to highlight. `after_space`: nothing typed yet and the cursor is
    /// after a space (or at line start); `recentlyUsed` doesn't apply there, same as VS Code.
    pub(crate) fn select(&self, mode: &str, scope: &str, prefix: &str, after_space: bool, items: &[Candidate]) -> usize {
        let top = items.first().map(|c| c.score);
        let tied = || items.iter().enumerate().take_while(|(_, c)| Some(c.score) == top);
        let preselect = tied().find(|(_, c)| c.preselect).map_or(0, |(i, _)| i);
        match mode {
            "recentlyUsedByPrefix" => {
                // Longest remembered prefix (`fo` also uses the memory of `f`).
                let remembered = prefix
                    .char_indices()
                    .map(|(i, c)| &prefix[..i + c.len_utf8()])
                    .rev()
                    .find_map(|p| self.prefixes.get(&format!("{scope}/{p}")));
                remembered
                    .and_then(|(label, kind, _)| items.iter().position(|c| c.label == label && c.kind == *kind))
                    .unwrap_or(preselect)
            }
            "recentlyUsed" if !after_space => tied()
                .filter_map(|(i, c)| match self.recent.get(&format!("{scope}/{}", c.label)) {
                    Some(&(kind, seq)) if kind == c.kind => Some((seq, i)),
                    _ => None,
                })
                .max()
                .map_or(preselect, |(_, i)| i),
            _ => preselect,
        }
    }
}

fn trim<V>(map: &mut HashMap<String, V>, seq: impl Fn(&V) -> u64) {
    if map.len() > MAX {
        let mut all: Vec<u64> = map.values().map(&seq).collect();
        all.sort_unstable();
        let cut = all[map.len() - MAX];
        map.retain(|_, v| seq(v) >= cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items<'a>(list: &[(&'a str, i64, bool)]) -> Vec<Candidate<'a>> {
        list.iter().map(|&(label, score, preselect)| Candidate { label, kind: 3, preselect, score }).collect()
    }

    #[test]
    fn picks_preselect_recent_and_prefix() {
        let mut m = SuggestMemory::default();
        let list = items(&[("format", 10, false), ("forget", 10, true), ("fold", 5, true)]);
        assert_eq!(m.select("first", "rust", "fo", false, &list), 1, "preselect among the top scores");
        assert_eq!(m.select("first", "rust", "fo", false, &items(&[("a", 10, false), ("b", 5, true)])), 0, "lower-scored preselect is ignored");

        m.memorize("rust", "f", "format", 3);
        assert_eq!(m.select("recentlyUsed", "rust", "fo", false, &list), 0, "most recently used beats preselect");
        assert_eq!(m.select("recentlyUsed", "rust", "", true, &list), 1, "doesn't apply after a space");
        assert_eq!(m.select("recentlyUsed", "python", "fo", false, &list), 1, "per language");

        m.memorize("rust", "fol", "fold", 3);
        assert_eq!(m.select("recentlyUsedByPrefix", "rust", "fo", false, &list), 0, "`fo` uses the memory of `f`");
        assert_eq!(m.select("recentlyUsedByPrefix", "rust", "fold", false, &list), 2, "longest prefix, even outside the top scores");
        assert_eq!(m.select("recentlyUsed", "rust", "fo", false, &list), 0, "`fold` is not a top score");
    }

    #[test]
    fn survives_save_and_load() {
        let dir = std::env::temp_dir().join(format!("ce-suggest-{}", std::process::id()));
        let mut m = SuggestMemory::default();
        m.memorize("rust", "f", "format", 3);
        m.save(&dir).unwrap();
        assert!(!m.dirty, "not rewritten if unchanged");
        let mut loaded = SuggestMemory::load(&dir);
        let list = items(&[("forget", 10, false), ("format", 10, false)]);
        assert_eq!(loaded.select("recentlyUsedByPrefix", "rust", "fo", false, &list), 1);
        assert_eq!(loaded.select("recentlyUsed", "rust", "fo", false, &list), 1);
        loaded.memorize("rust", "fo", "forget", 3);
        assert!(loaded.seq > m.seq, "order continues after loading");
        std::fs::write(dir.join(FILE), b"broken").unwrap();
        assert!(SuggestMemory::load(&dir).recent.is_empty(), "corrupt file: start empty");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn keeps_projects_apart() {
        let (a, b) = (scope(Some(Path::new("/a")), "rust"), scope(Some(Path::new("/b")), "rust"));
        let mut m = SuggestMemory::default();
        m.memorize(&a, "f", "format", 3);
        let list = items(&[("forget", 10, false), ("format", 10, false)]);
        assert_eq!(m.select("recentlyUsedByPrefix", &a, "f", false, &list), 1);
        assert_eq!(m.select("recentlyUsedByPrefix", &b, "f", false, &list), 0, "other project unaffected");
        assert_eq!(m.select("recentlyUsedByPrefix", "rust", "f", false, &list), 0, "without a folder");
    }

    #[test]
    fn merges_with_other_process() {
        let dir = std::env::temp_dir().join(format!("ce-suggest-merge-{}", std::process::id()));
        // Two processes load the same file, then each accepts a suggestion.
        let mut first = SuggestMemory::load(&dir);
        let mut second = SuggestMemory::load(&dir);
        first.memorize("rust", "f", "format", 3);
        first.memorize("rust", "x", "xor", 3);
        second.memorize("rust", "f", "forget", 3);
        second.memorize("rust", "g", "get", 3);
        first.save(&dir).unwrap();
        second.save(&dir).unwrap();
        let merged = SuggestMemory::load(&dir);
        let label = |p: &str| merged.prefixes.get(&format!("rust/{p}")).map(|v| v.0.as_str());
        assert_eq!((label("f"), label("x"), label("g")), (Some("forget"), Some("xor"), Some("get")), "newer wins, the rest merged");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn forgets_oldest_beyond_limit() {
        let mut m = SuggestMemory::default();
        for i in 0..=MAX {
            m.memorize("rust", &format!("p{i}"), &format!("l{i}"), 1);
        }
        assert_eq!((m.recent.len(), m.prefixes.len()), (MAX, MAX));
        assert!(!m.recent.contains_key("rust/l0") && m.recent.contains_key(&format!("rust/l{MAX}")));
    }
}
