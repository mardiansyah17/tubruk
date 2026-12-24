//! Project folder: file list (respecting .gitignore via the `ignore` crate), folder contents for the
//! file explorer, project-wide text search, fuzzy matching for quick open, and
//! file change watching, plus Local History (`history`).

mod history;

pub use history::{HistoryEntry, LocalHistory};

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use editor::Query;
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

pub type Watcher = notify::RecommendedWatcher;

#[derive(Clone)]
pub struct Project {
    pub root: PathBuf,
    /// `files.exclude` globs (relative to the root, gitignore syntax): hidden from the file
    /// list, explorer, and search. Invalid patterns are ignored.
    pub exclude: Vec<String>,
    /// `explorer.excludeGitIgnore`: gitignored entries are hidden from the explorer, not dimmed.
    pub exclude_git_ignore: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DirEntry {
    pub name: String,
    /// Relative to the root.
    pub path: PathBuf,
    pub is_dir: bool,
    /// Matches .gitignore: still shown in the explorer (dimmed, like VS Code), but
    /// not included in the file list and search.
    pub ignored: bool,
}

/// A search match in one line.
#[derive(Clone, Debug, PartialEq)]
pub struct LineMatch {
    /// Line (0-based).
    pub line: usize,
    /// Char columns of the matches in that line (clamped to the end of the line if past it).
    pub cols: Range<usize>,
    /// Line content for display.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileMatches {
    /// Relative to the root.
    pub path: PathBuf,
    pub matches: Vec<LineMatch>,
}

impl Project {
    pub fn open(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), exclude: Vec::new(), exclude_git_ignore: false }
    }

    pub fn name(&self) -> String {
        self.root.file_name().map_or_else(|| self.root.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    /// Shared walker: respects .gitignore even if the folder isn't a git repo, shows
    /// hidden files (like VS Code) but not the contents of `.git`.
    fn walker(&self, dir: &Path) -> WalkBuilder {
        let mut walk = WalkBuilder::new(dir);
        walk.require_git(false).hidden(false).filter_entry(|e| e.file_name() != ".git");
        let mut overrides = OverrideBuilder::new(&self.root);
        for glob in &self.exclude {
            let _ = overrides.add(&format!("!{glob}"));
        }
        if let Ok(overrides) = overrides.build() {
            walk.overrides(overrides);
        }
        walk
    }

    /// All files (not folders), relative to the root, sorted.
    pub fn files(&self) -> Vec<PathBuf> {
        // Folders are read on several threads; the order comes from the sort.
        let found = Mutex::new(Vec::new());
        self.walker(&self.root).build_parallel().run(|| {
            Box::new(|entry| {
                if let Ok(e) = entry
                    && e.file_type().is_some_and(|t| t.is_file())
                    && let Ok(rel) = e.path().strip_prefix(&self.root)
                {
                    found.lock().unwrap().push(rel.to_path_buf());
                }
                ignore::WalkState::Continue
            })
        });
        let mut files = found.into_inner().unwrap();
        files.sort();
        files
    }

    /// The top-level folders holding `paths` (absolute), if every path lies inside a top-level folder
    /// that the root `.gitignore` excludes (`target/`, `node_modules/`): such changes can't alter the
    /// file list or the search. `None` as soon as one path is anywhere else.
    // ponytail: only top-level folders and only the root `.gitignore`: a folder excluded there can't be
    // re-included by any other git ignore file. With a root `.ignore` (which outranks `.gitignore` in the
    // walker) the answer is always `None`; one in a parent folder of the project is not looked at.
    pub fn ignored_top_dirs(&self, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
        if paths.is_empty() || self.root.join(".ignore").exists() {
            return None;
        }
        let mut builder = ignore::gitignore::GitignoreBuilder::new(&self.root);
        if builder.add(self.root.join(".gitignore")).is_some() {
            return None;
        }
        let rules = builder.build().ok()?;
        let mut dirs: Vec<PathBuf> = Vec::new();
        for path in paths {
            let mut parts = path.strip_prefix(&self.root).ok()?.components();
            let top = parts.next()?;
            // A path with nothing below its first part may be a file: not known to be a folder.
            parts.next()?;
            if !rules.matched(Path::new(top.as_os_str()), true).is_ignore() {
                return None;
            }
            let dir = self.root.join(top);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        Some(dirs)
    }

    /// Direct contents of a folder (relative to the root) for the explorer, ordered like VS Code
    /// (`explorer.sortOrder: default`): folders first, then files, names via `compare_file_names`.
    /// `files.exclude` is hidden. Like VS Code's git decorations (`git check-ignore`),
    /// gitignored entries are only marked `ignored` if the folder is inside a git repo, and only
    /// hidden if `exclude_git_ignore`.
    pub fn list_dir(&self, dir: &Path) -> Vec<DirEntry> {
        let children = |walk: &mut WalkBuilder| -> Vec<ignore::DirEntry> {
            walk.max_depth(Some(1)).build().filter_map(Result::ok).filter(|e| e.depth() == 1).collect()
        };
        let mut kept = self.walker(&self.root.join(dir));
        // `require_git(false)` only for the file list/search; the explorer marking follows git.
        kept.require_git(!self.exclude_git_ignore);
        let kept: HashSet<std::ffi::OsString> = children(&mut kept).iter().map(|e| e.file_name().to_os_string()).collect();
        let mut all = self.walker(&self.root.join(dir));
        all.git_ignore(false).git_exclude(false).git_global(false).ignore(false);
        let mut entries: Vec<DirEntry> = children(&mut all)
            .into_iter()
            .map(|e| DirEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                path: dir.join(e.file_name()),
                // Symlinks/junctions to folders show as folders, like VS Code.
                is_dir: e.file_type().is_some_and(|t| t.is_dir()) || (e.path_is_symlink() && e.path().is_dir()),
                ignored: !kept.contains(e.file_name()),
            })
            .filter(|e| !(self.exclude_git_ignore && e.ignored))
            .collect();
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| compare_file_names(&a.name, &b.name)));
        entries
    }

    /// Search for `query` in all text (UTF-8) files of the project, in file order. Stops after `limit`
    /// matches, or early with what it has once `cancel` is set (a newer search replaced this one).
    /// Files with a NUL byte in their first `SNIFF` bytes count as binary and are skipped, like VS Code.
    // ponytail: reads file contents from disk (not unsaved changes); use open buffer contents if needed.
    pub fn search(&self, query: &Query, limit: usize, cancel: &AtomicBool) -> Vec<FileMatches> {
        let files = self.files();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let (mut out, mut total) = (Vec::new(), 0);
        // Files of one batch are read on all cores, then merged in file order: the result is the same
        // as reading them one by one, and a search that fills `limit` early doesn't read the rest.
        for batch in files.chunks(threads * 64) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let found: Vec<Vec<LineMatch>> = std::thread::scope(|s| {
                let workers: Vec<_> = batch
                    .chunks(batch.len().div_ceil(threads))
                    .map(|part| s.spawn(move || part.iter().map(|path| self.search_file(path, query, limit, cancel)).collect::<Vec<_>>()))
                    .collect();
                workers.into_iter().flat_map(|w| w.join().expect("search worker")).collect()
            });
            for (path, mut matches) in batch.iter().zip(found) {
                matches.truncate(limit - total);
                if !matches.is_empty() {
                    total += matches.len();
                    out.push(FileMatches { path: path.clone(), matches });
                    if total >= limit {
                        return out;
                    }
                }
            }
        }
        out
    }

    /// Up to `limit` matches in one file (relative to the root); none if it isn't UTF-8 text.
    fn search_file(&self, path: &Path, query: &Query, limit: usize, cancel: &AtomicBool) -> Vec<LineMatch> {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Some(text) = read_text(&self.root.join(path)) else { return Vec::new() };
        // Match the editor contents: no BOM, lines separated by `\n`.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let text = if text.contains('\r') { Cow::Owned(text.replace("\r\n", "\n")) } else { Cow::Borrowed(text) };
        search_text(query, &text, limit)
    }
}

/// Bytes checked for NUL before the rest of a file is read.
const SNIFF: usize = 8192;

/// Contents of a UTF-8 text file; `None` for binary files (decided from the first `SNIFF` bytes, so a
/// large binary isn't read whole) and unreadable ones.
fn read_text(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref().take(SNIFF as u64).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    file.read_to_end(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

/// Matches per line in `text` (lines separated by `\n`).
pub fn search_text(query: &Query, text: &str, limit: usize) -> Vec<LineMatch> {
    let mut out = Vec::new();
    // The line search position moves forward along with the matches, so the total is O(n).
    let (mut line, mut line_start) = (0, 0);
    for m in query.find(text).take(limit) {
        line += text[line_start..m.start].matches('\n').count();
        line_start = text[..m.start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[m.start..].find('\n').map_or(text.len(), |i| m.start + i);
        let line_text = &text[line_start..line_end];
        let col = |byte: usize| line_text[..byte.min(line_text.len())].chars().count();
        out.push(LineMatch {
            line,
            cols: col(m.start - line_start)..col(m.end - line_start),
            text: line_text.to_string(),
        });
    }
    out
}

/// Quick-open style fuzzy score: all letters of `query` must appear in order in `text`
/// (case-insensitive). Higher is better; `None` if it doesn't match.
/// Bonuses for consecutive letters, word starts, and matches entirely within the file name.
// ponytail: greedy left-to-right, not a best-alignment search; good enough for file lists.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let name_start = text.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let in_name = score(query, &text[name_start..]);
    match in_name {
        Some(s) => Some(s + 1000 - text.len() as i64),
        None => score(query, text).map(|s| s - text.len() as i64),
    }
}

fn score(query: &str, text: &str) -> Option<i64> {
    let mut total = 0;
    let mut prev: Option<char> = None;
    let mut last_match: Option<usize> = None;
    let mut q = query.chars().flat_map(char::to_lowercase).peekable();
    for (i, c) in text.chars().enumerate() {
        let Some(&want) = q.peek() else { break };
        // ASCII (nearly every path) lowercases to one char without going through the Unicode tables.
        let hit = if c.is_ascii() { c.to_ascii_lowercase() == want } else { c.to_lowercase().eq(std::iter::once(want)) };
        if hit {
            total += 1;
            if last_match == Some(i.wrapping_sub(1)) {
                total += 5;
            }
            let boundary = match prev {
                None => true,
                Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()),
            };
            if boundary {
                total += 8;
            }
            last_match = Some(i);
            q.next();
        }
        prev = Some(c);
    }
    q.peek().is_none().then_some(total)
}

/// Paths inside `.git` that signal a git status change (stage, commit, branch switch).
fn is_git_state(path: &Path) -> bool {
    let mut after = path.components().skip_while(|c| c.as_os_str() != ".git").skip(1).map(|c| c.as_os_str());
    match after.next() {
        Some(name) => name == "index" || name == "HEAD" || name == "refs",
        None => false,
    }
}

/// File name order like VS Code's `compareFileNamesDefault` (numeric `Intl.Collator`,
/// root locale): case is folded first, digit runs are compared as numbers
/// (`file2` < `file10`), punctuation before digits and digits before letters. Ties are broken
/// lowercase first, then by code point.
// ponytail: collation weights only for ASCII; other characters are sorted by code point after
// Latin letters (no accents/languages). Upgrade: the `icu_collator` crate if non-Latin names matter.
pub fn compare_file_names(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // Order of ASCII punctuation/symbols in the CLDR root table.
    const PUNCT: &str = "\t\n\r _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    fn weight(c: char) -> (u32, u32) {
        match c {
            _ if c.is_ascii_digit() => (1, c as u32),
            _ if c.is_ascii_alphabetic() => (2, c.to_ascii_lowercase() as u32),
            _ => match PUNCT.find(c) {
                Some(i) => (0, i as u32),
                None => (3, c.to_lowercase().next().unwrap_or(c) as u32),
            },
        }
    }
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    let primary = loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => break Ordering::Equal,
            (None, Some(_)) => break Ordering::Less,
            (Some(_), None) => break Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let run = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        digits.push(c);
                    }
                    digits.trim_start_matches('0').to_string()
                };
                let (m, n) = (run(&mut x), run(&mut y));
                let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                if ord != Ordering::Equal {
                    break ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = weight(c).cmp(&weight(d));
                if ord != Ordering::Equal {
                    break ord;
                }
                x.next();
                y.next();
            }
        }
    };
    // Ties: lowercase before uppercase (ICU tertiary), then code point (VS Code: `one < other`).
    let case = |s: &str| s.chars().map(|c| c.is_uppercase()).collect::<Vec<_>>();
    primary.then_with(|| case(a).cmp(&case(b))).then_with(|| a.cmp(b))
}

/// Paths that appear because of `event`: files/folders created, or rename targets. Files overwritten
/// via rename (atomic writes) also count as created; LSP servers reload both the same way.
fn created_paths(event: &notify::Event) -> Vec<PathBuf> {
    use notify::EventKind;
    use notify::event::{ModifyKind, RenameMode};
    match event.kind {
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => event.paths.clone(),
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => event.paths.get(1).cloned().into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Watch file changes under `root` (recursive). `on_change` is called from the watcher
/// thread with the absolute paths that changed. `.git` contents are ignored, except the index, HEAD, and
/// refs so git status stays fresh when git is run from the terminal.
/// The second argument of `on_change`: the part of those paths that was newly created (including rename targets).
/// Watching stops when the returned watcher is dropped.
pub fn watch(root: &Path, on_change: impl Fn(Vec<PathBuf>, Vec<PathBuf>) + Send + 'static) -> notify::Result<Watcher> {
    use notify::Watcher;
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        let keep = |p: &PathBuf| !p.components().any(|c| c.as_os_str() == ".git") || is_git_state(p);
        let created: Vec<PathBuf> = created_paths(&event).into_iter().filter(keep).collect();
        let paths: Vec<PathBuf> = event.paths.into_iter().filter(keep).collect();
        if !paths.is_empty() {
            on_change(paths, created);
        }
    })?;
    watcher.watch(root, notify::RecursiveMode::Recursive)?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("project-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {\r\n    hello();\r\n}\r\n").unwrap();
        std::fs::write(root.join("target/out.rs"), "hello").unwrap();
        std::fs::write(root.join("README.md"), "\u{feff}hello hello").unwrap();
        root
    }

    #[test]
    fn created_paths_from_event_kind() {
        use notify::event::{CreateKind, DataChange, ModifyKind, RenameMode};
        use notify::{Event, EventKind};
        let (a, b) = (PathBuf::from("a.php"), PathBuf::from("b.php"));
        let event = |kind| Event::new(kind).add_path(a.clone()).add_path(b.clone());
        assert_eq!(created_paths(&event(EventKind::Create(CreateKind::File))), vec![a.clone(), b.clone()]);
        assert_eq!(created_paths(&event(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))), vec![b.clone()]);
        assert!(created_paths(&event(EventKind::Modify(ModifyKind::Data(DataChange::Content)))).is_empty());
        assert!(created_paths(&event(EventKind::Modify(ModifyKind::Name(RenameMode::From)))).is_empty());
    }

    #[test]
    fn file_names_sort_like_vscode() {
        let mut names = vec!["file10.txt", "File2.txt", "file2.txt", "b.md", "_a", ".env", "A.md", "a-b", "a_b", "a.b", "1.txt"];
        names.sort_by(|a, b| compare_file_names(a, b));
        assert_eq!(names, ["_a", ".env", "1.txt", "a_b", "a-b", "a.b", "A.md", "b.md", "file2.txt", "File2.txt", "file10.txt"]);
    }

    #[test]
    fn lists_files_and_dirs_respecting_gitignore() {
        let root = temp_project("list");
        let p = Project::open(&root);
        let files = p.files();
        let top = p.list_dir(Path::new(""));
        let src = p.list_dir(Path::new("src"));
        let hidden = Project { exclude_git_ignore: true, ..p.clone() }.list_dir(Path::new(""));
        // Without a git repo, .gitignore dims nothing (like `git check-ignore`).
        std::fs::remove_dir_all(root.join(".git")).unwrap();
        let no_repo = p.list_dir(Path::new(""));
        std::fs::remove_dir_all(&root).unwrap();

        assert!(hidden.iter().all(|e| e.name != "target"), "explorer.excludeGitIgnore hides them");
        assert!(no_repo.iter().all(|e| !e.ignored), "outside a git repo nothing is dimmed");

        assert_eq!(files, vec![PathBuf::from(".gitignore"), "README.md".into(), PathBuf::from("src").join("main.rs")]);
        let names: Vec<_> = top.iter().map(|e| (e.name.as_str(), e.is_dir, e.ignored)).collect();
        assert_eq!(
            names,
            vec![("src", true, false), ("target", true, true), (".gitignore", false, false), ("README.md", false, false)],
            "gitignored entries are still shown in the explorer, marked"
        );
        assert_eq!(src[0].path, PathBuf::from("src").join("main.rs"));
    }

    #[test]
    fn exclude_globs_hide_files_and_folders() {
        let root = temp_project("exclude");
        let mut p = Project::open(&root);
        p.exclude = vec!["**/*.md".into(), "src".into(), "[".into()];
        let files = p.files();
        let top = p.list_dir(Path::new(""));
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(files, vec![PathBuf::from(".gitignore")], "invalid patterns are ignored");
        let names: Vec<_> = top.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["target", ".gitignore"]);
    }

    #[test]
    fn searches_files_by_line() {
        let root = temp_project("search");
        let p = Project::open(&root);
        let go = AtomicBool::new(false);
        let results = p.search(&Query::new("hello", false, false, false).unwrap(), 100, &go);
        let limited = p.search(&Query::new("hello", false, false, false).unwrap(), 1, &go);
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(results.len(), 2, "target/ is ignored");
        assert_eq!(results[0].path, PathBuf::from("README.md"));
        assert_eq!(results[0].matches.len(), 2);
        assert_eq!(results[0].matches[1].cols, 6..11);
        let main = &results[1].matches[0];
        assert_eq!((main.line, main.cols.clone(), main.text.as_str()), (1, 4..9, "    hello();"));
        assert_eq!(limited.iter().map(|f| f.matches.len()).sum::<usize>(), 1);
    }

    #[test]
    fn search_text_tracks_lines_and_char_columns() {
        let q = Query::new("x", true, false, false).unwrap();
        let m = search_text(&q, "é x\n\nax", 10);
        assert_eq!(m.iter().map(|m| (m.line, m.cols.clone())).collect::<Vec<_>>(), vec![(0, 2..3), (2, 1..2)]);
    }

    #[test]
    fn search_over_many_files_keeps_file_order_and_the_limit() {
        let root = temp_project("many");
        // More files than one batch on any machine, three matches each; binary and non-UTF-8 files are skipped.
        let count = std::thread::available_parallelism().map_or(1, |n| n.get()) * 64 + 40;
        for i in 0..count {
            std::fs::write(root.join(format!("src/f{i:05}.txt")), "needle\r\nneedle needle\r\n").unwrap();
        }
        std::fs::write(root.join("src/binary.bin"), b"needle\0needle").unwrap();
        std::fs::write(root.join("src/latin1.txt"), b"needle \xe9").unwrap();
        let p = Project::open(&root);
        let query = Query::new("needle", true, false, false).unwrap();
        let go = AtomicBool::new(false);
        let all = p.search(&query, usize::MAX, &go);
        let names: Vec<PathBuf> = (0..count).map(|i| Path::new("src").join(format!("f{i:05}.txt"))).collect();
        assert_eq!(all.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), names);
        assert!(all.iter().all(|f| f.matches.iter().map(|m| (m.line, m.cols.clone())).eq([(0, 0..6), (1, 0..6), (1, 7..13)])));
        // The limit cuts inside a file, exactly as a file-by-file search would.
        let limited = p.search(&query, 3 * 10 + 2, &go);
        assert_eq!(limited.len(), 11);
        assert_eq!(limited[..10], all[..10]);
        assert_eq!(limited[10].matches, all[10].matches[..2]);
        // A search that was replaced stops without reading on.
        assert!(p.search(&query, usize::MAX, &AtomicBool::new(true)).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_changes_inside_ignored_top_folders_count_as_ignored() {
        let root = temp_project("ignored");
        std::fs::write(root.join(".gitignore"), "target/\n*.log\n/dist\n!keep/\n").unwrap();
        let p = Project::open(&root);
        let at = |names: &[&str]| names.iter().map(|n| root.join(n)).collect::<Vec<_>>();
        assert_eq!(p.ignored_top_dirs(&at(&["target/debug/a.o", "dist/x.js", "target/b"])), Some(at(&["target", "dist"])));
        // One path elsewhere, a top-level entry that may be a file, a nested folder of the same name, git state.
        assert_eq!(p.ignored_top_dirs(&at(&["target/a.o", "src/main.rs"])), None);
        assert_eq!(p.ignored_top_dirs(&at(&["build.log"])), None);
        assert_eq!(p.ignored_top_dirs(&at(&["target"])), None);
        assert_eq!(p.ignored_top_dirs(&at(&["src/dist/x.js"])), None);
        assert_eq!(p.ignored_top_dirs(&at(&["target/a.o", ".git/index"])), None);
        assert_eq!(p.ignored_top_dirs(&at(&["keep/a"])), None);
        assert_eq!(p.ignored_top_dirs(&[]), None);
        assert_eq!(p.ignored_top_dirs(&[PathBuf::from("/elsewhere/target/a")]), None);
        // What it promises: the file list doesn't contain anything from those folders.
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/x.js"), "").unwrap();
        assert!(p.files().iter().all(|f| !f.starts_with("target") && !f.starts_with("dist")));
        // `.ignore` outranks `.gitignore` in the walker: no promise then.
        std::fs::write(root.join(".ignore"), "!target/\n").unwrap();
        assert_eq!(p.ignored_top_dirs(&at(&["target/a.o"])), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fuzzy_score_folds_case_for_ascii_and_other_letters() {
        assert_eq!(fuzzy_score("MAIN", "src/main.rs"), fuzzy_score("main", "src/Main.rs"));
        assert!(fuzzy_score("éa", "src/École/a.rs").is_some());
        assert!(fuzzy_score("aé", "src/École/a.rs").is_none());
        assert!(fuzzy_score("éc", "src/École.rs").is_some());
        assert!(fuzzy_score("mx", "src/main.rs").is_none());
    }

    #[test]
    fn only_git_state_passes_the_watch_filter() {
        assert!(is_git_state(Path::new("/p/.git/index")));
        assert!(is_git_state(Path::new("/p/.git/refs/heads/main")));
        assert!(!is_git_state(Path::new("/p/.git/index.lock")));
        assert!(!is_git_state(Path::new("/p/.git/objects/ab/cd")));
        assert!(!is_git_state(Path::new("/p/src/index")));
    }

    #[test]
    fn fuzzy_prefers_file_name_and_boundaries() {
        assert!(fuzzy_score("xyz", "src/main.rs").is_none());
        let name = fuzzy_score("main", "src/main.rs").unwrap();
        let path = fuzzy_score("main", "domain/x.rs").unwrap();
        assert!(name > path, "a match in the file name wins");
        let boundary = fuzzy_score("ev", "editor_view.rs").unwrap();
        let inside = fuzzy_score("ev", "develop.rs").unwrap();
        assert!(boundary > inside, "word starts get a bonus");
        assert!(fuzzy_score("EV", "editor_view.rs").is_some(), "case-insensitive");
    }
}
