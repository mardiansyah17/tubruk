//! Git integration via the `git` CLI: file status, index version contents (gutter diff base),
//! stage/unstage, commit, and per-line blame; plus line diff for the gutter.
//!
//! All paths here are relative to the repo root unless stated otherwise.

// ponytail: one `git` process per operation (git must be on PATH), not `gix`. Fast enough
// for ordinary repos; consider `gix` if status in giant repos feels slow.

use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use similar::DiffOp;

pub mod askpass;
pub mod hosting;

#[derive(Clone, Debug, PartialEq)]
pub struct Repo {
    /// Repo working folder, built from the folder used to find it (same path style,
    /// so it can be compared with other paths from that folder).
    pub root: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Change {
    Conflict,
    Deleted,
    Modified,
    Renamed,
    Added,
    Untracked,
}

impl Change {
    /// VS Code-style marker letter.
    pub fn letter(self) -> &'static str {
        match self {
            Change::Modified => "M",
            Change::Added => "A",
            Change::Deleted => "D",
            Change::Renamed => "R",
            Change::Untracked => "U",
            Change::Conflict => "!",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    /// Old path if renamed/copied in the index.
    pub orig: Option<PathBuf>,
    /// Staged changes (index vs HEAD).
    pub staged: Option<Change>,
    /// Working tree changes (file vs index); new files and conflicts go here.
    pub unstaged: Option<Change>,
}

impl Entry {
    /// The most important change to display (conflict > delete > modify > ...).
    pub fn change(&self) -> Option<Change> {
        self.staged.into_iter().chain(self.unstaged).min()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Branch name; `HEAD` if detached.
    pub branch: Option<String>,
    /// Upstream branch (`origin/main`); `None` if not published yet or its upstream is gone.
    pub upstream: Option<String>,
    /// Number of local commits not yet pushed and upstream commits not yet pulled.
    pub ahead: usize,
    pub behind: usize,
    /// Branch has no commits at all.
    pub unborn: bool,
    /// Merge/rebase/... in progress, and the commit message git prepared for it.
    pub operation: Option<Operation>,
    pub merge_message: Option<String>,
    pub entries: Vec<Entry>,
}

/// Blame info for one line.
#[derive(Clone, Debug, PartialEq)]
pub struct Blame {
    pub hash: String,
    pub author: String,
    pub email: String,
    /// Commit time (Unix seconds).
    pub time: i64,
    pub summary: String,
    /// `false` for lines not committed yet.
    pub committed: bool,
}

impl Blame {
    /// Fill a VS Code blame template (`git.blame.*.template`): `${subject}`, `${authorName}`,
    /// `${authorEmail}`, `${authorDate}`, `${authorDateAgo}`, `${hash}`, `${hashShort}`. Lines
    /// not committed yet → `Not Committed Yet`.
    pub fn format(&self, template: &str, now: i64) -> String {
        if !self.committed {
            return "Not Committed Yet".into();
        }
        let short = &self.hash[..self.hash.len().min(7)];
        [
            ("${subject}", self.summary.as_str()),
            ("${authorName}", &self.author),
            ("${authorEmail}", &self.email),
            ("${authorDate}", &date(self.time)),
            ("${authorDateAgo}", &relative_time(now - self.time)),
            ("${hashShort}", short),
            ("${hash}", &self.hash),
        ]
        .iter()
        .fold(template.to_string(), |text, (key, value)| text.replace(key, value))
    }
}

/// Unix seconds → `2024-03-05` (UTC).
pub fn date(secs: i64) -> String {
    // Howard Hinnant's civil-days algorithm.
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    /// The active branch (`HEAD -> x`) or detached HEAD.
    Head,
    Branch,
    Remote,
    Tag,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub kind: RefKind,
    pub name: String,
}

/// A git operation that can stop because of conflicts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl Operation {
    /// Its git subcommand (`merge --abort`, ...).
    pub fn command(self) -> &'static str {
        match self {
            Operation::Merge => "merge",
            Operation::Rebase => "rebase",
            Operation::CherryPick => "cherry-pick",
            Operation::Revert => "revert",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Operation::Merge => "Merge",
            Operation::Rebase => "Rebase",
            Operation::CherryPick => "Cherry-pick",
            Operation::Revert => "Revert",
        }
    }
}

/// `git commit` options (Commit menu in Source Control).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CommitOptions {
    /// Replace the last commit.
    pub amend: bool,
    /// Add a `Signed-off-by` line.
    pub signoff: bool,
    /// Skip the pre-commit and commit-msg hooks.
    pub no_verify: bool,
    /// Allow without changes.
    pub empty: bool,
}

/// One `git stash list` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Stash {
    /// Number in `stash@{n}` (0 = newest).
    pub index: usize,
    /// `On main: message` / `WIP on main: abc123 subject`.
    pub message: String,
}

impl Stash {
    pub fn rev(&self) -> String {
        format!("stash@{{{}}}", self.index)
    }
}

/// A file changed by a commit.
#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub change: Change,
    pub path: PathBuf,
    /// Old path if renamed.
    pub orig: Option<PathBuf>,
}

/// Local or remote branch, for the checkout picker.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    /// `main` for local, `origin/main` for remote.
    pub name: String,
    pub remote: bool,
    /// The active branch.
    pub head: bool,
    /// Short hash and subject of its tip commit.
    pub hash: String,
    pub subject: String,
}

/// One commit in history (for the graph).
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    /// Unix seconds.
    pub time: i64,
    pub subject: String,
    pub refs: Vec<Ref>,
}

/// Git command log for Output ("Git: Show Output"), fetched by the UI via [`take_log`].
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Limit on log lines not fetched yet.
const LOG_CAP: usize = 2000;
/// Read commands run on every refresh/click: not logged (some are tried first and then
/// fail, e.g. `log @{upstream}` on a branch without upstream; meaningful failures reach the UI
/// through their return value).
const QUIET: &[&str] = &["status", "show", "show-ref", "log", "blame", "rev-parse", "for-each-ref", "ls-files", "diff-tree", "remote"];

/// Take (and clear) the git command log since the last call: `> git commit ... [12ms]`
/// followed by its stderr output (hook messages, errors).
pub fn take_log() -> Vec<String> {
    LOG.lock().map(|mut log| std::mem::take(&mut *log)).unwrap_or_default()
}

fn record(args: &[&str], elapsed: Duration, stderr: &str) {
    // A leading `-c key=value` is not the subcommand.
    let mut command = args;
    while let ["-c", _, rest @ ..] = command {
        command = rest;
    }
    if command.first().is_some_and(|a| QUIET.contains(a)) || command.starts_with(&["stash", "list"]) || command.starts_with(&["worktree", "list"]) {
        return;
    }
    let Ok(mut log) = LOG.lock() else { return };
    log.push(format!("> git {} [{}ms]", args.join(" "), elapsed.as_millis()));
    log.extend(stderr.lines().filter(|l| !l.trim().is_empty()).map(|l| format!("  {l}")));
    let excess = log.len().saturating_sub(LOG_CAP);
    log.drain(..excess);
}

/// `git` in folder `dir`. Failure → git's stderr message.
fn git(dir: &Path, args: &[&str], stdin: Option<&str>) -> Result<String, String> {
    git_with(dir, args, stdin, None)
}

/// [`git`] with an extra HTTP header (`auth`, e.g. a GitHub/GitLab account token) for this
/// command only. Passed via `GIT_CONFIG_*` in the environment: not written to `.git/config`
/// and not visible in the process arguments.
fn git_with(dir: &Path, args: &[&str], stdin: Option<&str>, auth: Option<&str>) -> Result<String, String> {
    let start = Instant::now();
    let mut command = platform::background_command("git");
    command
        .current_dir(dir)
        // Paths are always literal (no glob), and status does not lock the index so it does not
        // clash with git run by the user in a terminal. Except stash: no paths from the
        // user, and `stash -u` needs its internal `:/` pathspec to clean up new files.
        .args((args.first() != Some(&"stash")).then_some("--literal-pathspecs"))
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        // No terminal: username/password and SSH passphrase are asked via the editor's askpass
        // (`askpass`); without an askpass server, git needing an answer fails instead of waiting
        // forever. Git Credential Manager still shows up with its own window.
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    askpass::configure(&mut command);
    if let Some(header) = auth {
        command.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", "http.extraHeader").env("GIT_CONFIG_VALUE_0", header);
    }
    let mut child = command.spawn().map_err(|e| format!("git could not be run: {e}"))?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(input.as_bytes()).map_err(|e| format!("failed to write to git: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("git failed: {e}"))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    record(args, start.elapsed(), &stderr);
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        false => Err(stderr.trim().to_string()),
    }
}

/// `a/b.rs` (git separator) → path with OS separator.
fn rel_path(s: &str) -> PathBuf {
    s.split('/').collect()
}

fn arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Repo {
    /// The repo containing folder `dir`, if any.
    pub fn discover(dir: &Path) -> Option<Repo> {
        // `--show-cdup` (e.g. `../../`) is used, not `--show-toplevel`, so the root keeps
        // the same style as `dir` (drive letter, separator) and can be compared directly.
        let cdup = git(dir, &["rev-parse", "--show-cdup"], None).ok()?;
        let mut root = dir.to_path_buf();
        for _ in cdup.trim().split('/').filter(|s| *s == "..") {
            root.pop();
        }
        Some(Repo { root })
    }

    /// All repos for folder `dir`: the repo containing `dir` (if any) first, then repos in
    /// subfolders up to depth `depth` (like VS Code's `git.repositoryScanMaxDepth`),
    /// sorted by path. Hidden folders and `node_modules` are skipped.
    pub fn discover_all(dir: &Path, depth: usize) -> Vec<Repo> {
        fn scan(dir: &Path, depth: usize, found: &mut Vec<Repo>) {
            if depth == 0 {
                return;
            }
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter(|e| e.file_name().to_str().is_some_and(|n| !n.starts_with('.') && n != "node_modules"))
                .map(|e| e.path())
                .collect();
            dirs.sort();
            for sub in dirs {
                // `.git` is a folder (ordinary repo) or a file (submodule/worktree).
                if sub.join(".git").exists() && let Some(repo) = Repo::discover(&sub).filter(|r| r.root == sub) {
                    found.push(repo);
                }
                scan(&sub, depth - 1, found);
            }
        }
        let mut found: Vec<Repo> = Repo::discover(dir).into_iter().collect();
        scan(dir, depth, &mut found);
        found
    }

    /// Absolute path → relative to root (`None` if outside the repo).
    pub fn relative(&self, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(&self.root).ok().map(Path::to_path_buf)
    }

    pub fn status(&self) -> Result<Status, String> {
        let mut status = git(&self.root, &["status", "--porcelain=v1", "-z", "-b", "-uall"], None).map(|out| parse_status(&out))?;
        status.operation = self.operation();
        status.merge_message = status.operation.and_then(|_| self.merge_message());
        Ok(status)
    }

    /// File contents in the index (staged version), with lines separated by `\n` and no BOM
    /// like editor contents. `None` if the file is not in the index.
    pub fn index_text(&self, path: &Path) -> Option<String> {
        self.show("", path)
    }

    /// File contents at the HEAD commit, like [`Repo::index_text`].
    pub fn head_text(&self, path: &Path) -> Option<String> {
        self.show("HEAD", path)
    }

    fn show(&self, rev: &str, path: &Path) -> Option<String> {
        let rel = arg(path).replace('\\', "/");
        let text = git(&self.root, &["show", &format!("{rev}:{rel}")], None).ok()?;
        Some(text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n"))
    }

    pub fn stage(&self, paths: &[PathBuf]) -> Result<(), String> {
        // `add -A` without paths stages the whole repo; `.` for that must be explicit.
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["add".to_string(), "-A".into(), "--".into()];
        args.extend(paths.iter().map(|p| arg(p)));
        git(&self.root, &args.iter().map(String::as_str).collect::<Vec<_>>(), None).map(drop)
    }

    pub fn unstage(&self, paths: &[PathBuf]) -> Result<(), String> {
        // A repo without commits has no HEAD to restore: just remove it from the index.
        let has_head = git(&self.root, &["rev-parse", "--verify", "-q", "HEAD"], None).is_ok();
        let base: &[&str] = if has_head { &["restore", "--staged", "--"] } else { &["rm", "--cached", "-r", "-q", "--"] };
        let mut args: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        args.extend(paths.iter().map(|p| arg(p)));
        git(&self.root, &args.iter().map(String::as_str).collect::<Vec<_>>(), None).map(drop)
    }

    /// Commit staged changes. Amend with an empty message keeps the old commit message.
    pub fn commit(&self, message: &str, opts: CommitOptions) -> Result<(), String> {
        let keep = opts.amend && message.trim().is_empty();
        let mut args = if keep { vec!["commit", "-q", "--no-edit"] } else { vec!["commit", "-q", "-F", "-"] };
        for (on, flag) in [(opts.amend, "--amend"), (opts.signoff, "--signoff"), (opts.no_verify, "--no-verify"), (opts.empty, "--allow-empty")] {
            if on {
                args.push(flag);
            }
        }
        git(&self.root, &args, (!keep).then_some(message)).map(drop)
    }

    /// Discard working tree changes: tracked files go back to the index version, untracked
    /// files are deleted. Cannot be undone.
    pub fn discard(&self, tracked: &[PathBuf], untracked: &[PathBuf]) -> Result<(), String> {
        for (base, paths) in [(&["restore", "--worktree", "--"][..], tracked), (&["clean", "-f", "-q", "--"][..], untracked)] {
            if !paths.is_empty() {
                let mut args: Vec<String> = base.iter().map(|s| s.to_string()).collect();
                args.extend(paths.iter().map(|p| arg(p)));
                git(&self.root, &args.iter().map(String::as_str).collect::<Vec<_>>(), None)?;
            }
        }
        Ok(())
    }

    /// Commit history (newest first, topological order) from HEAD and its upstream, like
    /// VS Code's "Auto" graph; `all` = all local branches, remotes, and tags. Repo without commits →
    /// empty.
    pub fn log(&self, limit: usize, all: bool) -> Result<Vec<Commit>, String> {
        let format = "--format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s";
        let limit = format!("-n{limit}");
        let base = ["log", "--topo-order", "--decorate=full", format, &limit];
        let refs: &[&str] = if all { &["HEAD", "--branches", "--remotes", "--tags", "--"] } else { &["HEAD", "@{upstream}", "--"] };
        let with_upstream: Vec<&str> = base.iter().copied().chain(refs.iter().copied()).collect();
        let out = match git(&self.root, &with_upstream, None) {
            Ok(out) => out,
            Err(_) => match git(&self.root, &base.iter().copied().chain(["HEAD", "--"]).collect::<Vec<_>>(), None) {
                Ok(out) => out,
                // No commits at all yet.
                Err(_) if git(&self.root, &["rev-parse", "--verify", "-q", "HEAD"], None).is_err() => String::new(),
                Err(e) => return Err(e),
            },
        };
        Ok(out.lines().filter_map(parse_commit).collect())
    }

    fn run(&self, args: &[&str]) -> Result<(), String> {
        git(&self.root, args, None).map(drop)
    }

    /// Write `contents` (on-disk file format: line endings and BOM as is) to the index as the
    /// contents of `path`, through the same filters as `git add` (e.g. `core.autocrlf`). Used to
    /// stage a single hunk.
    pub fn stage_text(&self, path: &Path, contents: &str) -> Result<(), String> {
        let rel = arg(path).replace('\\', "/");
        let hash = git(&self.root, &["hash-object", "-w", "--stdin", "--path", &rel], Some(contents))?;
        // The old file mode (e.g. executable) is kept.
        let staged = git(&self.root, &["ls-files", "-s", "--", &rel], None)?;
        let mode = staged.split_whitespace().next().unwrap_or("100644");
        self.run(&["update-index", "--add", "--cacheinfo", &format!("{mode},{},{rel}", hash.trim())])
    }

    /// The repo's `.git` folder (also for worktrees/submodules whose `.git` is a `gitdir:` file).
    fn git_dir(&self) -> Option<PathBuf> {
        let dot = self.root.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        let text = std::fs::read_to_string(&dot).ok()?;
        Some(self.root.join(text.strip_prefix("gitdir:")?.trim()))
    }

    /// The operation currently stopped waiting for conflicts to be resolved.
    pub fn operation(&self) -> Option<Operation> {
        let dir = self.git_dir()?;
        [
            ("rebase-merge", Operation::Rebase),
            ("rebase-apply", Operation::Rebase),
            ("MERGE_HEAD", Operation::Merge),
            ("CHERRY_PICK_HEAD", Operation::CherryPick),
            ("REVERT_HEAD", Operation::Revert),
        ]
        .into_iter()
        .find(|(name, _)| dir.join(name).exists())
        .map(|(_, op)| op)
    }

    /// Commit message git prepared for merge/cherry-pick/revert (`MERGE_MSG`), without
    /// comment lines.
    pub fn merge_message(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.git_dir()?.join("MERGE_MSG")).ok()?;
        let message = text.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join("\n");
        Some(message.trim().to_string()).filter(|m| !m.is_empty())
    }

    /// Abort `op` and return the repo to its previous state.
    pub fn abort(&self, op: Operation) -> Result<(), String> {
        self.run(&[op.command(), "--abort"])
    }

    /// Continue `op` after the conflicts are staged, without an editor. Non-empty `message` = message of the commit
    /// being made (original author kept), otherwise the message git prepared.
    pub fn continue_operation(&self, op: Operation, message: &str) -> Result<(), String> {
        if !message.trim().is_empty()
            && let Some(dir) = self.git_dir()
        {
            // Rebase (merge backend) reads its message from `rebase-merge/message`, the others from
            // `MERGE_MSG`.
            // ponytail: rebase `--apply` (rebase-apply/) still uses the patch's original message.
            let file = match op {
                Operation::Rebase => Some(dir.join("rebase-merge").join("message")).filter(|f| f.exists()),
                _ => Some(dir.join("MERGE_MSG")),
            };
            if let Some(file) = file {
                std::fs::write(&file, format!("{}\n", message.trim_end())).map_err(|e| format!("could not write the commit message: {e}"))?;
            }
        }
        self.run(&["-c", "core.editor=true", op.command(), "--continue"])
    }

    /// Fetch new commits from all remotes.
    pub fn fetch(&self) -> Result<(), String> {
        self.run(&["fetch", "--all", "-q"])
    }

    /// Pull from upstream (merge/rebase strategy follows the user's git config).
    pub fn pull(&self) -> Result<(), String> {
        self.run(&["pull", "-q"])
    }

    /// Push to upstream.
    pub fn push(&self) -> Result<(), String> {
        self.run(&["push", "-q"])
    }

    /// Push `branch` to `remote` and make it the upstream at the same time.
    pub fn publish(&self, remote: &str, branch: &str) -> Result<(), String> {
        self.run(&["push", "-q", "-u", remote, branch])
    }

    /// [`Repo::publish`] with HTTP header `auth` (account token, see `hosting::Account::git_auth_header`).
    pub fn publish_with(&self, remote: &str, branch: &str, auth: &str) -> Result<(), String> {
        git_with(&self.root, &["push", "-q", "-u", remote, branch], None, Some(auth)).map(drop)
    }

    pub fn remotes(&self) -> Result<Vec<String>, String> {
        git(&self.root, &["remote"], None).map(|out| out.lines().map(String::from).collect())
    }

    /// Local branches then remote, each with the most recently committed first.
    pub fn branches(&self) -> Result<Vec<Branch>, String> {
        let format = "--format=%(HEAD)%1f%(refname)%1f%(objectname:short)%1f%(contents:subject)";
        let out = git(&self.root, &["for-each-ref", "--sort=-committerdate", format, "refs/heads", "refs/remotes"], None)?;
        Ok(parse_branches(&out))
    }

    /// Switch to local branch `name`.
    pub fn checkout(&self, name: &str) -> Result<(), String> {
        self.run(&["checkout", "-q", name, "--"])
    }

    /// Create a local branch tracking remote branch `remote` (`origin/x`) and switch to it.
    pub fn checkout_tracking(&self, remote: &str) -> Result<(), String> {
        self.run(&["checkout", "-q", "--track", remote])
    }

    /// Create branch `name` from `from` (hash; `None` = HEAD) and switch to it.
    pub fn create_branch(&self, name: &str, from: Option<&str>) -> Result<(), String> {
        let mut args = vec!["checkout", "-q", "-b", name];
        args.extend(from);
        self.run(&args)
    }

    /// Switch to commit `hash` without a branch (detached HEAD).
    pub fn checkout_detached(&self, hash: &str) -> Result<(), String> {
        self.run(&["checkout", "-q", "--detach", hash])
    }

    /// Apply commit `hash` on top of HEAD; conflicts stop it as [`Operation::CherryPick`].
    pub fn cherry_pick(&self, hash: &str) -> Result<(), String> {
        self.run(&["cherry-pick", hash])
    }

    /// Undo the last commit; its changes go back to staged. Result: that commit's message.
    pub fn undo_last_commit(&self) -> Result<String, String> {
        let message = git(&self.root, &["log", "-1", "--format=%B"], None)?;
        match git(&self.root, &["rev-parse", "--verify", "-q", "HEAD~1"], None) {
            Ok(_) => self.run(&["reset", "--soft", "HEAD~1"])?,
            // First commit: the branch becomes empty again, the index stays.
            Err(_) => self.run(&["update-ref", "-d", "HEAD"])?,
        }
        Ok(message.trim().to_string())
    }

    /// Contents of `path` at revision `rev` (hash, `stash@{0}`, `abc^1`), like [`Repo::index_text`].
    pub fn file_at(&self, rev: &str, path: &Path) -> Option<String> {
        self.show(rev, path)
    }

    /// Files changed by `rev` compared to `parent` (`None` = first commit, compared to the empty tree).
    pub fn commit_files(&self, rev: &str, parent: Option<&str>) -> Result<Vec<FileChange>, String> {
        let mut args = vec!["diff-tree", "-r", "-M", "--name-status", "-z", "--no-commit-id"];
        match parent {
            Some(p) => args.extend([p, rev]),
            None => args.extend(["--root", rev]),
        }
        git(&self.root, &args, None).map(|out| parse_name_status(&out))
    }

    pub fn stashes(&self) -> Result<Vec<Stash>, String> {
        let out = git(&self.root, &["stash", "list", "--format=%gs"], None)?;
        Ok(out.lines().enumerate().map(|(index, m)| Stash { index, message: m.to_string() }).collect())
    }

    /// Save changes to a new stash: `untracked` includes untracked files, `staged` only
    /// the staged ones.
    pub fn stash(&self, message: &str, untracked: bool, staged: bool) -> Result<(), String> {
        let mut args = vec!["stash", "push", "-q"];
        if untracked {
            args.push("-u");
        }
        if staged {
            args.push("--staged");
        }
        if !message.trim().is_empty() {
            args.extend(["-m", message.trim()]);
        }
        self.run(&args)
    }

    /// Apply a stash; `pop` also deletes it (unless it fails due to conflicts).
    pub fn stash_apply(&self, stash: &Stash, pop: bool) -> Result<(), String> {
        self.run(&["stash", if pop { "pop" } else { "apply" }, "-q", &stash.rev()])
    }

    pub fn stash_drop(&self, stash: &Stash) -> Result<(), String> {
        self.run(&["stash", "drop", "-q", &stash.rev()])
    }

    /// Create a new repo in folder `dir`.
    pub fn init(dir: &Path) -> Result<Repo, String> {
        git(dir, &["init", "-q"], None)?;
        Ok(Repo { root: dir.to_path_buf() })
    }

    /// Clone `url` into a new subfolder in `parent` (name from the URL). Result: the new repo folder.
    pub fn clone(url: &str, parent: &Path) -> Result<PathBuf, String> {
        Self::clone_with(url, parent, None)
    }

    /// [`Repo::clone`] with HTTP header `auth` (private repo in a connected account).
    pub fn clone_with(url: &str, parent: &Path, auth: Option<&str>) -> Result<PathBuf, String> {
        let name = clone_name(url).ok_or("Enter a valid repository URL")?;
        let target = parent.join(&name);
        if target.exists() {
            return Err(format!("{} already exists", target.display()));
        }
        git_with(parent, &["clone", "-q", url, &name], None, auth)?;
        Ok(target)
    }

    /// Commits that changed `path` (newest first, following renames), with the file's path in
    /// each commit.
    pub fn file_history(&self, path: &Path, limit: usize) -> Result<Vec<(Commit, PathBuf)>, String> {
        let limit = format!("-n{limit}");
        let args = ["-c", "core.quotePath=false", "log", "--follow", &limit, "--name-only", "--format=%x1e%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s", "--", &arg(path)];
        let out = git(&self.root, &args, None)?;
        Ok(out
            .split('\x1e')
            .filter_map(|record| {
                let mut lines = record.lines().filter(|l| !l.is_empty());
                let commit = parse_commit(lines.next()?)?;
                Some((commit, rel_path(lines.next()?)))
            })
            .collect())
    }

    /// One commit `rev` (parents, author, subject).
    pub fn commit_info(&self, rev: &str) -> Result<Commit, String> {
        let out = git(&self.root, &["log", "-1", "--format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s", rev, "--"], None)?;
        out.lines().next().and_then(parse_commit).ok_or_else(|| "unrecognized log output".into())
    }

    /// Signature of all refs + HEAD (`show-ref --head`): equal = history/graph unchanged.
    pub fn refs_signature(&self) -> String {
        git(&self.root, &["show-ref", "--head"], None).unwrap_or_default()
    }

    /// Whether the index holds any file inside `dir` (relative to the repo): changes in an ignored
    /// folder only show up in the status if something in it is tracked anyway.
    pub fn tracks_any(&self, dir: &Path) -> Result<bool, String> {
        git(&self.root, &["ls-files", "--", &arg(dir)], None).map(|out| !out.trim().is_empty())
    }

    /// Index blob ids for `paths` (those not in the index are not listed): a file's index
    /// contents only need re-reading if its id changed.
    pub fn index_ids(&self, paths: &[PathBuf]) -> Result<Vec<(PathBuf, String)>, String> {
        let mut args = vec!["ls-files".to_string(), "-s".into(), "-z".into(), "--".into()];
        args.extend(paths.iter().map(|p| arg(p)));
        let out = git(&self.root, &args.iter().map(String::as_str).collect::<Vec<_>>(), None)?;
        // `100644 <id> <stage>\t<path>`; conflicted files appear per stage, the first one is used.
        let mut ids: Vec<(PathBuf, String)> = Vec::new();
        for entry in out.split('\0').filter(|e| !e.is_empty()) {
            let Some((meta, path)) = entry.split_once('\t') else { continue };
            let (path, id) = (rel_path(path), meta.split(' ').nth(1).unwrap_or_default().to_string());
            if !ids.iter().any(|(p, _)| *p == path) {
                ids.push((path, id));
            }
        }
        Ok(ids)
    }

    /// Tags, newest first: (name, commit subject/tag message).
    pub fn tags(&self) -> Result<Vec<(String, String)>, String> {
        let out = git(&self.root, &["for-each-ref", "--sort=-creatordate", "--format=%(refname:short)%1f%(subject)", "refs/tags"], None)?;
        Ok(out.lines().filter_map(|l| l.split_once('\x1f')).map(|(n, s)| (n.to_string(), s.to_string())).collect())
    }

    /// Tag `name` at `rev`: annotated if `message` is not empty, otherwise a lightweight tag.
    pub fn create_tag(&self, name: &str, rev: &str, message: &str) -> Result<(), String> {
        match message.trim() {
            "" => self.run(&["tag", name, rev]),
            m => self.run(&["tag", "-a", name, "-m", m, rev]),
        }
    }

    pub fn delete_tag(&self, name: &str) -> Result<(), String> {
        self.run(&["tag", "-d", name])
    }

    /// Push all tags to the upstream remote (or `origin`).
    pub fn push_tags(&self) -> Result<(), String> {
        self.run(&["push", "-q", "--tags"])
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<(), String> {
        self.run(&["remote", "add", name, url])
    }

    pub fn remove_remote(&self, name: &str) -> Result<(), String> {
        self.run(&["remote", "remove", name])
    }

    /// Worktrees of this repo, the main one first.
    pub fn worktrees(&self) -> Result<Vec<Worktree>, String> {
        git(&self.root, &["worktree", "list", "--porcelain"], None).map(|out| parse_worktrees(&out))
    }

    /// New worktree at `path` for `branch` (created from HEAD if it doesn't exist yet).
    pub fn add_worktree(&self, path: &Path, branch: &str, create: bool) -> Result<(), String> {
        let path = arg(path);
        match create {
            true => self.run(&["worktree", "add", "-q", "-b", branch, &path]),
            false => self.run(&["worktree", "add", "-q", &path, branch]),
        }
    }

    /// Remove the worktree at `path`; without `force` git refuses worktrees with changes.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<(), String> {
        let path = arg(path);
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&path);
        self.run(&args)
    }

    /// Add `paths` to `.gitignore` at the repo root (already listed ones are skipped).
    pub fn ignore(&self, paths: &[PathBuf]) -> Result<(), String> {
        let file = self.root.join(".gitignore");
        let old = std::fs::read_to_string(&file).unwrap_or_default();
        std::fs::write(&file, gitignore_with(&old, paths)).map_err(|e| format!("could not write .gitignore: {e}"))
    }

    /// Delete a local branch; without `force` git refuses branches not merged yet.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<(), String> {
        self.run(&["branch", if force { "-D" } else { "-d" }, name])
    }

    /// Rename the active branch.
    pub fn rename_branch(&self, name: &str) -> Result<(), String> {
        self.run(&["branch", "-m", name])
    }

    /// Blame line `line` (0-based) of `contents` (editor contents, may be unsaved).
    pub fn blame_line(&self, path: &Path, line: usize, contents: &str) -> Result<Blame, String> {
        let range = format!("{},{}", line + 1, line + 1);
        let out = git(&self.root, &["blame", "--porcelain", "-L", &range, "--contents", "-", "--", &arg(path)], Some(contents))?;
        parse_blame(&out).ok_or_else(|| "unrecognized blame output".into())
    }
}

/// Output of `git status --porcelain=v1 -z -b`.
pub fn parse_status(out: &str) -> Status {
    let code = |c: u8| match c {
        b'M' | b'T' => Some(Change::Modified),
        b'A' => Some(Change::Added),
        b'D' => Some(Change::Deleted),
        b'R' | b'C' => Some(Change::Renamed),
        _ => None,
    };
    let mut status = Status::default();
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        if let Some(head) = field.strip_prefix("## ") {
            // `main...origin/main [ahead 1, behind 2]`, `HEAD (no branch)`, `No commits yet on x`.
            let name = head.strip_prefix("No commits yet on ");
            status.unborn = name.is_some();
            let (names, track) = name.unwrap_or(head).split_once(" [").unwrap_or((name.unwrap_or(head), ""));
            let (branch, upstream) = names.split_once("...").map_or((names, None), |(b, u)| (b, Some(u)));
            status.branch = branch.split(' ').next().map(String::from);
            status.upstream = upstream.map(String::from);
            for part in track.trim_end_matches(']').split(", ") {
                match part.split_once(' ') {
                    Some(("ahead", n)) => status.ahead = n.parse().unwrap_or(0),
                    Some(("behind", n)) => status.behind = n.parse().unwrap_or(0),
                    _ if part == "gone" => status.upstream = None,
                    _ => {}
                }
            }
            continue;
        }
        let bytes = field.as_bytes();
        if bytes.len() < 4 {
            continue;
        }
        let (x, y) = (bytes[0], bytes[1]);
        // Rename/copy: the next field is its old path. Can also be on the working tree side (` R`,
        // `git add -N` files), not only in the index.
        let orig = if [x, y].iter().any(|c| matches!(c, b'R' | b'C')) { fields.next().map(rel_path) } else { None };
        let (staged, unstaged) = match (x, y) {
            (b'!', _) => continue,
            (b'?', _) => (None, Some(Change::Untracked)),
            (b'D', b'D') | (b'A', b'A') | (b'U', _) | (_, b'U') => (None, Some(Change::Conflict)),
            _ => (code(x), code(y)),
        };
        status.entries.push(Entry { path: rel_path(&field[3..]), orig, staged, unstaged });
    }
    status
}

/// One worktree (`git worktree list`).
#[derive(Clone, Debug, PartialEq)]
pub struct Worktree {
    /// Absolute path as written by git (`/` separator).
    pub path: PathBuf,
    /// Checked-out branch (`None` = detached/bare).
    pub branch: Option<String>,
    /// Main worktree (the original repo).
    pub main: bool,
}

fn parse_worktrees(out: &str) -> Vec<Worktree> {
    out.split("\n\n")
        .filter_map(|block| {
            let path = block.lines().find_map(|l| l.strip_prefix("worktree "))?;
            let branch = block.lines().find_map(|l| l.strip_prefix("branch ")).map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            Some(Worktree { path: PathBuf::from(path), branch, main: false })
        })
        .enumerate()
        .map(|(i, w)| Worktree { main: i == 0, ..w })
        .collect()
}

/// Clone folder name from a URL: `https://x/a/repo.git` → `repo`, `git@h:u/r` → `r`.
fn clone_name(url: &str) -> Option<String> {
    let last = url.trim().trim_end_matches(['/', '\\']).rsplit(['/', '\\', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty() && !url.trim().starts_with('-')).then(|| name.to_string())
}

/// Output of `diff-tree --name-status -z`: `M\0path\0`, `R100\0old\0new\0`.
fn parse_name_status(out: &str) -> Vec<FileChange> {
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let Some(code) = fields.next() {
        let change = match code.as_bytes()[0] {
            b'A' => Change::Added,
            b'D' => Change::Deleted,
            b'R' | b'C' => Change::Renamed,
            _ => Change::Modified,
        };
        let Some(first) = fields.next() else { break };
        let (orig, path) = match change {
            Change::Renamed => (Some(rel_path(first)), fields.next().map_or_else(|| rel_path(first), rel_path)),
            _ => (None, rel_path(first)),
        };
        files.push(FileChange { change, path, orig });
    }
    files
}

/// Old `.gitignore` plus one `/path` line per file not listed yet.
fn gitignore_with(old: &str, paths: &[PathBuf]) -> String {
    let mut text = old.to_string();
    for p in paths {
        // Glob characters are escaped so only that file matches.
        let mut line = String::from("/");
        for c in p.to_string_lossy().replace('\\', "/").chars() {
            if matches!(c, '*' | '?' | '[') {
                line.push('\\');
            }
            line.push(c);
        }
        if text.lines().any(|l| l.trim() == line) {
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// Output of `for-each-ref` in [`Repo::branches`]; the `origin/HEAD` pointer is skipped.
fn parse_branches(out: &str) -> Vec<Branch> {
    out.lines()
        .filter_map(|line| {
            let mut f = line.splitn(4, '\x1f');
            let head = f.next()? == "*";
            let refname = f.next()?;
            let (name, remote) = match refname.strip_prefix("refs/heads/") {
                Some(name) => (name, false),
                None => (refname.strip_prefix("refs/remotes/")?, true),
            };
            if remote && name.ends_with("/HEAD") {
                return None;
            }
            Some(Branch { name: name.into(), remote, head, hash: f.next()?.into(), subject: f.next().unwrap_or("").into() })
        })
        .collect()
}

fn parse_commit(line: &str) -> Option<Commit> {
    let mut f = line.splitn(6, '\x1f');
    let hash = f.next()?.to_string();
    let parents = f.next()?.split_whitespace().map(String::from).collect();
    let author = f.next()?.to_string();
    let time = f.next()?.parse().unwrap_or(0);
    let refs = f.next()?.split(", ").filter(|r| !r.is_empty()).filter_map(parse_ref).collect();
    Some(Commit { hash, parents, author, time, subject: f.next()?.to_string(), refs })
}

/// One ref from `%D` with `--decorate=full`.
fn parse_ref(r: &str) -> Option<Ref> {
    let (kind, name) = if let Some(head) = r.strip_prefix("HEAD -> ") {
        (RefKind::Head, head.strip_prefix("refs/heads/").unwrap_or(head))
    } else if r == "HEAD" {
        (RefKind::Head, "HEAD")
    } else if let Some(tag) = r.strip_prefix("tag: ") {
        (RefKind::Tag, tag.strip_prefix("refs/tags/").unwrap_or(tag))
    } else if let Some(b) = r.strip_prefix("refs/heads/") {
        (RefKind::Branch, b)
    } else if let Some(remote) = r.strip_prefix("refs/remotes/") {
        // `origin/HEAD` is only a pointer to another remote branch.
        if remote.ends_with("/HEAD") {
            return None;
        }
        (RefKind::Remote, remote)
    } else {
        (RefKind::Branch, r)
    };
    Some(Ref { kind, name: name.to_string() })
}

/// One graph row: its commit's lane and the lines passing through. Top lines connect lanes at the
/// top edge of the row to lanes at the row's middle, bottom lines from the middle to the bottom edge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphRow {
    pub lane: usize,
    pub top: Vec<(usize, usize)>,
    pub bottom: Vec<(usize, usize)>,
}

impl GraphRow {
    /// Number of lanes used by this row.
    pub fn width(&self) -> usize {
        self.top.iter().chain(&self.bottom).flat_map(|&(a, b)| [a, b]).chain([self.lane]).max().unwrap_or(0) + 1
    }
}

/// Lay out graph lanes for `commits` (topological order, children before parents).
pub fn graph(commits: &[Commit]) -> Vec<GraphRow> {
    // Each lane waits for a commit with a specific hash.
    let mut lanes: Vec<Option<&str>> = Vec::new();
    let free = |lanes: &mut Vec<Option<&str>>| {
        lanes.iter().position(Option::is_none).unwrap_or_else(|| {
            lanes.push(None);
            lanes.len() - 1
        })
    };
    let mut rows = Vec::with_capacity(commits.len());
    for c in commits {
        let lane = match lanes.iter().position(|l| *l == Some(c.hash.as_str())) {
            Some(i) => i,
            None => free(&mut lanes),
        };
        let mut row = GraphRow { lane, ..Default::default() };
        for (i, l) in lanes.iter_mut().enumerate() {
            match *l {
                Some(h) if h == c.hash => {
                    row.top.push((i, lane));
                    *l = None;
                }
                Some(_) => row.top.push((i, i)),
                None => {}
            }
        }
        let mut created = Vec::new();
        for (k, p) in c.parents.iter().enumerate() {
            let target = match lanes.iter().position(|l| *l == Some(p.as_str())) {
                // The first parent awaited by a lane to the right is pulled into this lane, so the
                // main line stays on the left (the right lane bends in).
                Some(j) if k == 0 && j > lane => {
                    lanes[j] = None;
                    lanes[lane] = Some(p.as_str());
                    created.push(lane);
                    row.bottom.push((j, lane));
                    lane
                }
                // Parent already awaited by another lane: the line merges into it.
                Some(j) => j,
                None => {
                    let j = if k == 0 { lane } else { free(&mut lanes) };
                    lanes[j] = Some(p.as_str());
                    created.push(j);
                    j
                }
            };
            row.bottom.push((lane, target));
        }
        for (i, l) in lanes.iter().enumerate() {
            if l.is_some() && !created.contains(&i) {
                row.bottom.push((i, i));
            }
        }
        while lanes.last() == Some(&None) {
            lanes.pop();
        }
        rows.push(row);
    }
    rows
}

fn parse_blame(out: &str) -> Option<Blame> {
    let mut lines = out.lines();
    let sha = lines.next()?.split(' ').next()?;
    let mut blame =
        Blame { hash: sha.to_string(), author: String::new(), email: String::new(), time: 0, summary: String::new(), committed: sha.bytes().any(|b| b != b'0') };
    for line in lines {
        if let Some(v) = line.strip_prefix("author ") {
            blame.author = v.to_string();
        } else if let Some(v) = line.strip_prefix("author-mail ") {
            blame.email = v.trim_matches(['<', '>']).to_string();
        } else if let Some(v) = line.strip_prefix("author-time ") {
            blame.time = v.parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("summary ") {
            blame.summary = v.to_string();
        }
    }
    Some(blame)
}

/// Time difference in seconds → `3 days ago`.
pub fn relative_time(secs: i64) -> String {
    const MIN: i64 = 60;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    let (n, unit) = match secs.max(0) {
        s if s < MIN => return "just now".into(),
        s if s < HOUR => (s / MIN, "minute"),
        s if s < DAY => (s / HOUR, "hour"),
        s if s < 7 * DAY => (s / DAY, "day"),
        s if s < 30 * DAY => (s / (7 * DAY), "week"),
        s if s < 365 * DAY => (s / (30 * DAY), "month"),
        s => (s / (365 * DAY), "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Added,
    Modified,
    Deleted,
}

/// Line change compared to the base version, in line numbers of the current text (0-based).
/// `Deleted` is an empty range: lines deleted right before `lines.start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineChange {
    pub kind: LineKind,
    pub lines: Range<usize>,
    /// Replaced lines in the base text (empty for `Added`).
    pub base: Range<usize>,
}

/// Line diff `base` → `current` (both separated by `\n`) for gutter markers.
pub fn line_changes(base: &str, current: &str) -> Vec<LineChange> {
    // The last line with/without `\n` is treated as equal.
    // Copied only if a `\n` needs adding: called on every keystroke for the whole document.
    fn terminated(s: &str) -> std::borrow::Cow<'_, str> {
        if s.is_empty() || s.ends_with('\n') { s.into() } else { format!("{s}\n").into() }
    }
    let (base, current) = (terminated(base), terminated(current));
    // Equal leading and trailing lines are trimmed first (memcmp), only the middle part is
    // diffed: typing in a 50k-line file 11 ms → <1 ms. The result is the same because Myers also
    // trims equal start/end; the expensive part is splitting and hashing all lines.
    let (a, b) = (base.as_bytes(), current.as_bytes());
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let head = a[..head].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(x, y)| x == y).count();
    // The equal tail must start at a line start in both texts; if not, start after its
    // first `\n` (contents equal, so positions line up; both end with `\n`).
    let line_start = |t: &[u8]| t.len() - tail == head || t[t.len() - tail - 1] == b'\n';
    let tail = match line_start(a) && line_start(b) {
        true => tail,
        false => a[a.len() - tail..].iter().position(|&c| c == b'\n').map_or(0, |i| tail - i - 1),
    };
    let skip = a[..head].iter().filter(|&&c| c == b'\n').count();
    let (base, current) = (&base[head..base.len() - tail], &current[head..current.len() - tail]);
    let diff = similar::TextDiff::configure().timeout(Duration::from_millis(100)).diff_lines(base, current);
    let mut out: Vec<LineChange> = Vec::new();
    for op in diff.ops() {
        let (kind, lines, old) = match *op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Insert { old_index, new_index, new_len } => (LineKind::Added, new_index..new_index + new_len, old_index..old_index),
            DiffOp::Delete { old_index, old_len, new_index } => (LineKind::Deleted, new_index..new_index, old_index..old_index + old_len),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                (LineKind::Modified, new_index..new_index + new_len, old_index..old_index + old_len)
            }
        };
        let (lines, old) = (lines.start + skip..lines.end + skip, old.start + skip..old.end + skip);
        // Adjacent delete + insert means modified lines.
        match out.last_mut() {
            Some(last)
                if last.lines.end == lines.start
                    && matches!((last.kind, kind), (LineKind::Deleted, LineKind::Added) | (LineKind::Added, LineKind::Deleted)) =>
            {
                last.kind = LineKind::Modified;
                last.lines.end = last.lines.end.max(lines.end);
                last.base.end = last.base.end.max(old.end);
            }
            _ => out.push(LineChange { kind, lines, base: old }),
        }
    }
    out
}

/// Byte range of lines `lines` in `text` (with their `\n`), clipped at the end of the text.
fn line_span(text: &str, lines: &Range<usize>) -> Range<usize> {
    let start_of = |line: usize| match line {
        0 => 0,
        n => text.match_indices('\n').nth(n - 1).map_or(text.len(), |(i, _)| i + 1),
    };
    let start = start_of(lines.start);
    start..start_of(lines.end).max(start)
}

/// Replace lines `into_lines` in `into` with lines `from_lines` from `from`. Used for a single
/// [`LineChange`] hunk: stage (`from` = current text, `into` = index, `lines` → `base`) or
/// revert (the other way around). Result: the byte range in `into` and its replacement text.
pub fn splice_lines(from: &str, from_lines: &Range<usize>, into: &str, into_lines: &Range<usize>) -> (Range<usize>, String) {
    let range = line_span(into, into_lines);
    let mut text = from[line_span(from, from_lines)].to_string();
    // Inserted at the end of a text not ending in `\n`: its last line needs closing first.
    if !text.is_empty() && range.start == into.len() && !into.is_empty() && !into.ends_with('\n') {
        text.insert(0, '\n');
    }
    (range, text)
}

/// One row of the side-by-side diff view. `old`/`new` = line number (0-based) in the old/new text,
/// `None` = filler row so both sides stay aligned. `*_marks` = byte ranges in that line
/// that changed (per-character highlight for lines that changed only a little).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffRow {
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub changed: bool,
    pub old_marks: Vec<Range<usize>>,
    pub new_marks: Vec<Range<usize>>,
}

/// Diff `old` → `new` as side-by-side rows. Deleted and inserted lines in one hunk
/// are paired in order; the rest face filler rows.
pub fn side_by_side(old: &str, new: &str) -> Vec<DiffRow> {
    let diff = similar::TextDiff::configure().timeout(Duration::from_millis(200)).diff_lines(old, new);
    let (old_lines, new_lines): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let mut rows = Vec::new();
    let mut hunk: Option<(Range<usize>, Range<usize>)> = None;
    let flush = |hunk: &mut Option<(Range<usize>, Range<usize>)>, rows: &mut Vec<DiffRow>| {
        let Some((o, n)) = hunk.take() else { return };
        for i in 0..o.len().max(n.len()) {
            let (old, new) = ((i < o.len()).then_some(o.start + i), (i < n.len()).then_some(n.start + i));
            let (old_marks, new_marks) = match (old, new) {
                (Some(a), Some(b)) => inline_marks(old_lines.get(a).unwrap_or(&""), new_lines.get(b).unwrap_or(&"")),
                _ => Default::default(),
            };
            rows.push(DiffRow { old, new, changed: true, old_marks, new_marks });
        }
    };
    for op in diff.ops() {
        match *op {
            DiffOp::Equal { old_index, new_index, len } => {
                flush(&mut hunk, &mut rows);
                rows.extend((0..len).map(|i| DiffRow { old: Some(old_index + i), new: Some(new_index + i), ..Default::default() }));
            }
            _ => {
                let (o, n) = (op.old_range(), op.new_range());
                hunk = Some(match hunk.take() {
                    Some((ho, hn)) => (ho.start..o.end.max(ho.end), hn.start..n.end.max(hn.end)),
                    None => (o, n),
                });
            }
        }
    }
    flush(&mut hunk, &mut rows);
    rows
}

/// Byte ranges that changed in the line pair `old`/`new`. Lines that are mostly different
/// get no highlight (the whole line is already colored).
fn inline_marks(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let diff = similar::TextDiff::configure().timeout(Duration::from_millis(20)).diff_chars(old, new);
    if diff.ratio() < 0.5 {
        return Default::default();
    }
    // Character index → byte.
    let bytes = |s: &str| s.char_indices().map(|(i, _)| i).chain([s.len()]).collect::<Vec<_>>();
    let (ob, nb) = (bytes(old), bytes(new));
    let (mut om, mut nm): (Vec<Range<usize>>, Vec<Range<usize>>) = Default::default();
    let push = |marks: &mut Vec<Range<usize>>, r: Range<usize>| match marks.last_mut() {
        Some(last) if last.end == r.start => last.end = r.end,
        _ if r.is_empty() => {}
        _ => marks.push(r),
    };
    for op in diff.ops().iter().filter(|op| !matches!(op, DiffOp::Equal { .. })) {
        let (o, n) = (op.old_range(), op.new_range());
        push(&mut om, ob[o.start]..ob[o.end]);
        push(&mut nm, nb[n.start]..nb[n.end]);
    }
    (om, nm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_by_side_pairs_and_pads() {
        let rows = side_by_side("a\nfoo(1)\nb\nc\n", "a\nfoo(2)\nnew\nb\n");
        let pairs: Vec<_> = rows.iter().map(|r| (r.old, r.new, r.changed)).collect();
        assert_eq!(
            pairs,
            vec![
                (Some(0), Some(0), false),
                (Some(1), Some(1), true),
                (None, Some(2), true),
                (Some(2), Some(3), false),
                (Some(3), None, true),
            ]
        );
        // `foo(1)` → `foo(2)`: only the number is highlighted.
        assert_eq!((rows[1].old_marks.clone(), rows[1].new_marks.clone()), (vec![4..5], vec![4..5]));
        assert!(rows[2].new_marks.is_empty());
        assert!(side_by_side("", "x").iter().all(|r| r.old.is_none() && r.changed));
        // Multi-byte characters: ranges stay at character boundaries.
        let r = &side_by_side("héllo wörld\n", "héllo wórld\n")[0];
        assert_eq!(&"héllo wórld"[r.new_marks[0].clone()], "ó");
    }

    #[test]
    fn parses_porcelain_status() {
        let out = "## main...origin/main [ahead 1]\0M  a.rs\0 M src/b.rs\0RM new.rs\0old.rs\0?? x y.txt\0UU c.rs\0!! target/\0";
        let s = parse_status(out);
        assert_eq!(s.branch.as_deref(), Some("main"));
        let e = &s.entries;
        assert_eq!(e.len(), 5, "ignored files are skipped");
        assert_eq!((e[0].staged, e[0].unstaged), (Some(Change::Modified), None));
        assert_eq!(e[1].path, PathBuf::from("src").join("b.rs"));
        assert_eq!((e[1].staged, e[1].unstaged), (None, Some(Change::Modified)));
        assert_eq!(e[2].orig, Some(PathBuf::from("old.rs")));
        assert_eq!((e[2].staged, e[2].unstaged), (Some(Change::Renamed), Some(Change::Modified)));
        assert_eq!(e[2].change(), Some(Change::Modified));
        assert_eq!((e[3].path.to_str(), e[3].unstaged), (Some("x y.txt"), Some(Change::Untracked)));
        assert_eq!(e[4].change(), Some(Change::Conflict));
        // Rename in the working tree (`git add -N`): the old path does not become a ghost entry.
        let wt = parse_status("## main\0 R new.txt\0old.txt\0 M z.rs\0");
        let e: Vec<_> = wt.entries.iter().map(|e| (e.path.clone(), e.orig.clone(), e.unstaged)).collect();
        assert_eq!(e, [("new.txt".into(), Some("old.txt".into()), Some(Change::Renamed)), ("z.rs".into(), None, Some(Change::Modified))]);

        assert_eq!((s.upstream.as_deref(), s.ahead, s.behind, s.unborn), (Some("origin/main"), 1, 0, false));
        let s = parse_status("## dev...up/dev [ahead 2, behind 13]\0");
        assert_eq!((s.branch.as_deref(), s.upstream.as_deref(), s.ahead, s.behind), (Some("dev"), Some("up/dev"), 2, 13));
        assert_eq!(parse_status("## dev...origin/dev [gone]\0").upstream, None);
        let s = parse_status("## No commits yet on master\0A  f\0");
        assert_eq!((s.branch.as_deref(), s.unborn, s.upstream), (Some("master"), true, None));
        assert_eq!(parse_status("## dev\0").branch.as_deref(), Some("dev"));
        assert_eq!(parse_status("## HEAD (no branch)\0").branch.as_deref(), Some("HEAD"));
    }

    /// Stage each hunk into the index, then revert each hunk in the current text: the results are the current text
    /// and the base text.
    #[test]
    fn splice_stages_and_reverts_hunks() {
        let cases = [
            ("a\nb\nc\nd\ne\n", "a\nX\nc\nnew\nd\n"),
            ("a\nb", "a\nb\nc"),
            ("a\nb\nc", "a\nb"),
            ("", "x\ny\n"),
            ("x\n", ""),
            ("a\nb\nc\n", "a\nB"),
        ];
        for (base, current) in cases {
            let changes = line_changes(base, current);
            assert!(!changes.is_empty());
            // One at a time from the back so earlier hunks' line numbers stay valid.
            let mut index = base.to_string();
            for c in changes.iter().rev() {
                let (range, text) = splice_lines(current, &c.lines, &index, &c.base);
                index.replace_range(range, &text);
            }
            assert!(line_changes(&index, current).is_empty(), "stage {base:?} → {current:?}: {index:?}");
            let mut reverted = current.to_string();
            for c in changes.iter().rev() {
                let (range, text) = splice_lines(base, &c.base, &reverted, &c.lines);
                reverted.replace_range(range, &text);
            }
            assert!(line_changes(base, &reverted).is_empty(), "revert {base:?} ← {current:?}: {reverted:?}");
        }
    }

    #[test]
    fn parses_branches() {
        let out = "*\x1frefs/heads/main\x1fabc1234\x1fFix it\n \x1frefs/heads/dev\x1fdef5678\x1f\n \x1frefs/remotes/origin/HEAD\x1fabc1234\x1fFix it\n \x1frefs/remotes/origin/feat/x\x1f0123456\x1fAdd x\n";
        let b = parse_branches(out);
        assert_eq!(b.len(), 3, "origin/HEAD skipped");
        assert_eq!((b[0].name.as_str(), b[0].head, b[0].remote, b[0].subject.as_str()), ("main", true, false, "Fix it"));
        assert_eq!((b[1].name.as_str(), b[1].head, b[1].subject.as_str()), ("dev", false, ""));
        assert_eq!((b[2].name.as_str(), b[2].remote, b[2].hash.as_str()), ("origin/feat/x", true, "0123456"));
    }

    #[test]
    fn parses_blame() {
        let out = "abc1234567 3 3 1\nauthor Budi\nauthor-mail <b@x.id>\nauthor-time 1000\nsummary Fix parser\nfilename a.rs\n\tbody\n";
        let b = parse_blame(out).unwrap();
        assert!(b.committed);
        assert_eq!(b.format("${subject}, ${authorName} (${authorDateAgo})", 1000 + 3 * 86400), "Fix parser, Budi (3 days ago)");
        assert_eq!(b.format("${hashShort} ${hash} <${authorEmail}> ${authorDate}", 0), "abc1234 abc1234567 <b@x.id> 1970-01-01");
        let uncommitted = parse_blame("0000000000 2 2 1\nauthor External file (--contents)\n").unwrap();
        assert_eq!(uncommitted.format("${authorName}", 0), "Not Committed Yet");
        assert_eq!((date(951_782_400), date(1_709_596_800)), ("2000-02-29".into(), "2024-03-05".into()));
    }

    #[test]
    fn parses_log_lines() {
        let line = "c1\x1fp1 p2\x1fBudi\x1f1000\x1fHEAD -> refs/heads/main, refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1\x1fMerge: a\x1fb";
        let c = parse_commit(line).unwrap();
        assert_eq!(c.parents, ["p1", "p2"]);
        assert_eq!(c.subject, "Merge: a\x1fb", "subject may contain anything");
        let refs: Vec<_> = c.refs.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(refs, [(RefKind::Head, "main"), (RefKind::Remote, "origin/main"), (RefKind::Tag, "v1")]);
        assert!(parse_commit("c\x1f\x1fA\x1f0\x1f\x1froot").unwrap().refs.is_empty());
    }

    #[test]
    fn graph_lanes_follow_branches_and_merges() {
        let c = |hash: &str, parents: &[&str]| Commit {
            hash: hash.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            author: String::new(),
            time: 0,
            subject: String::new(),
            refs: Vec::new(),
        };
        // m merges a (lane 0) and b (lane 1); both have parent r.
        let rows = graph(&[c("m", &["a", "b"]), c("a", &["r"]), c("b", &["r"]), c("r", &[])]);
        assert_eq!(rows[0], GraphRow { lane: 0, top: vec![], bottom: vec![(0, 0), (0, 1)] });
        assert_eq!(rows[1], GraphRow { lane: 0, top: vec![(0, 0), (1, 1)], bottom: vec![(0, 0), (1, 1)] });
        assert_eq!(rows[2], GraphRow { lane: 1, top: vec![(0, 0), (1, 1)], bottom: vec![(1, 0), (0, 0)] }, "b merges into lane r");
        assert_eq!(rows[3], GraphRow { lane: 0, top: vec![(0, 0)], bottom: vec![] });
        assert_eq!(rows[0].width(), 2);
        assert_eq!(rows[3].width(), 1);

        // History like `main` merged from `fitur`: the common parent stays in lane 0.
        let rows = graph(&[c("m", &["r", "f2"]), c("f2", &["f1"]), c("f1", &["b"]), c("r", &["b"]), c("b", &[])]);
        assert_eq!(rows[3], GraphRow { lane: 0, top: vec![(0, 0), (1, 1)], bottom: vec![(1, 0), (0, 0)] });
        assert_eq!(rows[4].lane, 0);
    }

    #[test]
    fn relative_times() {
        assert_eq!(relative_time(-5), "just now");
        assert_eq!(relative_time(59), "just now");
        assert_eq!(relative_time(60), "1 minute ago");
        assert_eq!(relative_time(120), "2 minutes ago");
        assert_eq!(relative_time(3 * 3600), "3 hours ago");
        assert_eq!(relative_time(14 * 86400), "2 weeks ago");
        assert_eq!(relative_time(60 * 86400), "2 months ago");
        assert_eq!(relative_time(800 * 86400), "2 years ago");
    }

    #[test]
    fn line_changes_classify_hunks() {
        let base = "a\nb\nc\nd\ne\n";
        let kinds = |a: &str, b: &str| line_changes(a, b).into_iter().map(|c| (c.kind, c.lines)).collect::<Vec<_>>();
        assert_eq!(kinds(base, base), vec![]);
        assert_eq!(kinds(base, "a\nb\nc\nd\ne"), vec![], "newline at end of file is ignored");
        assert_eq!(kinds(base, "a\nX\nc\nd\ne\n"), vec![(LineKind::Modified, 1..2)]);
        assert_eq!(kinds(base, "a\nb\nnew\nc\nd\ne\n"), vec![(LineKind::Added, 2..3)]);
        assert_eq!(kinds(base, "a\nd\ne\n"), vec![(LineKind::Deleted, 1..1)]);
        assert_eq!(
            kinds(base, "a\nb\nc\nd\ne\nf\n"),
            vec![(LineKind::Added, 5..6)],
            "new line at the end"
        );
        assert_eq!(kinds("", "x\ny\n"), vec![(LineKind::Added, 0..2)]);
        assert_eq!(kinds("x\n", ""), vec![(LineKind::Deleted, 0..0)]);
        let base_of = |a: &str, b: &str| line_changes(a, b).into_iter().map(|c| c.base).collect::<Vec<_>>();
        assert_eq!(base_of(base, "a\nX\nY\nd\ne\n"), vec![1..3]);
        assert_eq!(base_of(base, "a\nd\ne\n"), vec![1..3]);
        assert_eq!(base_of(base, "a\nb\nnew\nc\nd\ne\n"), vec![2..2]);
        // Equal ends but not at a line start in one of the texts (start/end trimming).
        assert_eq!(kinds("x\nb\ny\n", "x\nab\ny\n"), vec![(LineKind::Modified, 1..2)]);
        assert_eq!(kinds("x\nab\ny\n", "x\nb\ny\n"), vec![(LineKind::Modified, 1..2)]);
        assert_eq!(kinds("x\nab", "x\nb"), vec![(LineKind::Modified, 1..2)]);
        let big = "line\n".repeat(1000);
        let mut edited = big.clone();
        edited.insert(2502, 'Z');
        assert_eq!(kinds(&big, &edited), vec![(LineKind::Modified, 500..501)], "indices shifted by the number of trimmed lines");
    }

    /// Real flow in a temporary repo: status, index, stage/unstage, commit, blame.
    #[test]
    fn real_repo_round_trip() {
        let dir = std::env::temp_dir().join(format!("git-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        if git(&dir, &["init", "-q"], None).is_err() {
            eprintln!("git not available, test skipped");
            return;
        }
        for (k, v) in [("user.name", "Tester"), ("user.email", "t@example.com"), ("core.autocrlf", "false")] {
            git(&dir, &["config", k, v], None).unwrap();
        }
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        let repo = Repo::discover(&dir.join("sub")).expect("repo from subfolder");
        assert_eq!(repo.root, dir);

        let s = repo.status().unwrap();
        assert!(s.branch.is_some());
        assert_eq!(s.entries[0].unstaged, Some(Change::Untracked));
        assert_eq!(repo.index_text(Path::new("a.txt")), None);
        assert_eq!(repo.log(10, false), Ok(Vec::new()), "repo without commits");

        let a = vec![PathBuf::from("a.txt")];
        repo.stage(&a).unwrap();
        assert_eq!(repo.status().unwrap().entries[0].staged, Some(Change::Added));
        repo.unstage(&a).unwrap();
        assert_eq!(repo.status().unwrap().entries[0].unstaged, Some(Change::Untracked), "unstage without HEAD");
        repo.stage(&a).unwrap();
        repo.commit("First commit", CommitOptions::default()).unwrap();
        assert!(repo.status().unwrap().entries.is_empty());
        assert_eq!(repo.index_text(Path::new("a.txt")).as_deref(), Some("one\ntwo\n"));

        let log = repo.log(10, false).unwrap();
        assert_eq!((log.len(), log[0].subject.as_str(), log[0].refs[0].kind), (1, "First commit", RefKind::Head));

        let blame = repo.blame_line(Path::new("a.txt"), 1, "one\ntwo\n").unwrap();
        assert_eq!((blame.author.as_str(), blame.summary.as_str(), blame.committed), ("Tester", "First commit", true));
        let edited = repo.blame_line(Path::new("a.txt"), 1, "one\nTWO\n").unwrap();
        assert!(!edited.committed, "line changed in the editor is not committed yet");

        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        repo.discard(&a, &[PathBuf::from("new.txt")]).unwrap();
        assert!(repo.status().unwrap().entries.is_empty(), "discard restores and deletes");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\n");

        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        repo.stage(&a).unwrap();
        assert_eq!(repo.index_text(Path::new("a.txt")).as_deref(), Some("one\n"));
        assert_eq!(repo.head_text(Path::new("a.txt")).as_deref(), Some("one\ntwo\n"), "HEAD has not changed yet");
        repo.unstage(&a).unwrap();
        assert_eq!(repo.status().unwrap().entries[0].unstaged, Some(Change::Modified), "unstage with HEAD");
        assert!(repo.commit("empty", CommitOptions::default()).is_err(), "nothing staged");
        repo.stage(&a).unwrap();
        repo.commit("Change again", CommitOptions { amend: true, ..Default::default() }).unwrap();
        assert_eq!(repo.log(10, false).unwrap().len(), 1, "amend does not add a commit");
        repo.commit("", CommitOptions { amend: true, ..Default::default() }).unwrap();
        assert_eq!(repo.log(1, false).unwrap()[0].subject, "Change again", "amend without a message keeps the old message");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_name_status_and_gitignore() {
        let files = parse_name_status("M\0src/a.rs\0R087\0old.rs\0new.rs\0A\0b.txt\0D\0c\0");
        assert_eq!(files.len(), 4);
        assert_eq!((files[0].change, files[0].path.clone()), (Change::Modified, PathBuf::from("src").join("a.rs")));
        assert_eq!((files[1].change, files[1].orig.clone(), files[1].path.clone()), (Change::Renamed, Some("old.rs".into()), "new.rs".into()));
        assert_eq!((files[2].change, files[3].change), (Change::Added, Change::Deleted));

        let paths = [PathBuf::from("out").join("a b.log"), PathBuf::from("x*.txt")];
        assert_eq!(gitignore_with("", &paths), "/out/a b.log\n/x\\*.txt\n");
        assert_eq!(gitignore_with("target", &paths[..1]), "target\n/out/a b.log\n", "last line without newline is closed first");
        assert_eq!(gitignore_with("/out/a b.log\n", &paths[..1]), "/out/a b.log\n", "already listed entries are not repeated");
    }

    /// Stash, files per commit, commit options, undo commit, tag, cherry-pick, .gitignore, log.
    #[test]
    fn stash_and_history_round_trip() {
        let dir = std::env::temp_dir().join(format!("git-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        if git(&dir, &["init", "-q", "-b", "main"], None).is_err() {
            eprintln!("git not available, test skipped");
            return;
        }
        for (k, v) in [("user.name", "Tester"), ("user.email", "t@example.com"), ("core.autocrlf", "false")] {
            git(&dir, &["config", k, v], None).unwrap();
        }
        let repo = Repo { root: dir.clone() };
        let commit = |file: &str, text: &str, message: &str| {
            std::fs::write(dir.join(file), text).unwrap();
            repo.stage(&[PathBuf::from(file)]).unwrap();
            repo.commit(message, CommitOptions::default()).unwrap();
        };
        commit("a.txt", "1\n", "first");
        let first = repo.log(1, false).unwrap()[0].hash.clone();
        let files = repo.commit_files(&first, None).unwrap();
        assert_eq!((files.len(), files[0].change), (1, Change::Added), "first commit compared to the empty tree");
        commit("a.txt", "2\n", "second");
        let second = repo.log(1, false).unwrap()[0].hash.clone();
        assert_eq!(repo.commit_files(&second, Some(&first)).unwrap()[0].change, Change::Modified);
        assert_eq!(repo.file_at(&first, Path::new("a.txt")).as_deref(), Some("1\n"));

        // Stash: save, view its contents, pop.
        let _ = take_log();
        std::fs::write(dir.join("a.txt"), "draft\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x\n").unwrap();
        repo.stash("attempt", true, false).unwrap();
        let log = take_log();
        assert!(log.iter().any(|l| l.starts_with("> git stash push -q -u -m attempt [")), "mutating command logged");
        assert!(!log.iter().any(|l| l.starts_with("> git status")), "routine read commands not logged");
        repo.refs_signature();
        repo.file_history(Path::new("a.txt"), 1).unwrap();
        let log = take_log();
        assert!(!log.iter().any(|l| l.starts_with("> git show-ref") || l.starts_with("> git -c")), "ref signature (every refresh) and file history not logged: {log:?}");
        assert!(repo.status().unwrap().entries.is_empty(), "-u also saves new files");
        let stashes = repo.stashes().unwrap();
        assert_eq!((stashes.len(), stashes[0].message.as_str()), (1, "On main: attempt"));
        let rev = stashes[0].rev();
        assert_eq!(repo.commit_files(&rev, Some(&format!("{rev}^1"))).unwrap()[0].path, PathBuf::from("a.txt"));
        repo.stash_apply(&stashes[0], false).unwrap();
        assert_eq!(repo.stashes().unwrap().len(), 1, "apply does not delete");
        repo.discard(&[PathBuf::from("a.txt")], &[PathBuf::from("new.txt")]).unwrap();
        repo.stash_apply(&stashes[0], true).unwrap();
        assert!(repo.stashes().unwrap().is_empty(), "pop deletes");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "draft\n");
        repo.stash("", false, false).unwrap();
        repo.stash_drop(&repo.stashes().unwrap()[0]).unwrap();
        assert!(repo.stashes().unwrap().is_empty());
        assert!(repo.status().unwrap().entries.iter().all(|e| e.path == Path::new("new.txt")), "without -u new files stay behind");

        // .gitignore hides the new file.
        repo.ignore(&[PathBuf::from("new.txt")]).unwrap();
        let entries = repo.status().unwrap().entries;
        assert_eq!((entries.len(), entries[0].path.clone()), (1, PathBuf::from(".gitignore")));
        std::fs::remove_file(dir.join(".gitignore")).unwrap();
        std::fs::remove_file(dir.join("new.txt")).unwrap();

        // Commit options, undo, tag, detached checkout, cherry-pick.
        repo.commit("empty", CommitOptions { empty: true, signoff: true, no_verify: true, ..Default::default() }).unwrap();
        assert_eq!(repo.undo_last_commit().unwrap(), "empty\n\nSigned-off-by: Tester <t@example.com>");
        assert_eq!(repo.log(10, false).unwrap().len(), 2);
        repo.create_tag("v1", &first, "").unwrap();
        assert!(repo.log(10, false).unwrap()[1].refs.iter().any(|r| r.kind == RefKind::Tag && r.name == "v1"));
        repo.create_branch("from-first", Some(&first)).unwrap();
        assert_eq!(repo.file_at("HEAD", Path::new("a.txt")).as_deref(), Some("1\n"));
        commit("b.txt", "b\n", "on branch");
        let picked = repo.log(1, false).unwrap()[0].hash.clone();
        repo.checkout("main").unwrap();
        let has = |all: bool| repo.log(10, all).unwrap().iter().any(|c| c.hash == picked);
        assert!(!has(false) && has(true), "commit of another branch only shows in the all-branches graph");
        repo.cherry_pick(&picked).unwrap();
        assert_eq!(repo.log(1, false).unwrap()[0].subject, "on branch");
        repo.checkout_detached(&first).unwrap();
        assert_eq!(repo.status().unwrap().branch.as_deref(), Some("HEAD"));
        // The first commit can be undone too: the branch becomes empty again.
        repo.checkout("main").unwrap();
        git(&dir, &["checkout", "-q", "--orphan", "empty"], None).unwrap();
        repo.commit("initial", CommitOptions::default()).unwrap();
        assert_eq!(repo.undo_last_commit().unwrap(), "initial");
        assert!(repo.status().unwrap().unborn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_worktrees_and_clone_names() {
        let out = "worktree C:/r/app\nHEAD abc\nbranch refs/heads/main\n\nworktree C:/r/app.worktrees/fix\nHEAD def\ndetached\n";
        let w = parse_worktrees(out);
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].branch.as_deref(), w[0].main), (Some("main"), true));
        assert_eq!((w[1].path.clone(), w[1].branch.clone(), w[1].main), (PathBuf::from("C:/r/app.worktrees/fix"), None, false));
        assert_eq!(clone_name("https://github.com/u/repo.git/").as_deref(), Some("repo"));
        assert_eq!(clone_name("git@github.com:u/my-app").as_deref(), Some("my-app"));
        assert_eq!(clone_name("C:\\src\\lib"), Some("lib".into()));
        assert_eq!((clone_name(""), clone_name("--upload-pack=x")), (None, None));
    }

    /// Init/clone, file history (following renames), tag, remote, worktree, ref signature, index id.
    #[test]
    fn repo_management_round_trip() {
        let base = std::env::temp_dir().join(format!("git-manage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("source");
        std::fs::create_dir_all(&dir).unwrap();
        let Ok(repo) = Repo::init(&dir) else {
            eprintln!("git not available, test skipped");
            return;
        };
        for (k, v) in [("user.name", "Tester"), ("user.email", "t@example.com"), ("core.autocrlf", "false")] {
            git(&dir, &["config", k, v], None).unwrap();
        }
        let commit = |message: &str| {
            repo.stage(&[PathBuf::from(".")]).unwrap();
            repo.commit(message, CommitOptions::default()).unwrap();
        };
        std::fs::write(dir.join("a.txt"), "1\n2\n3\n4\n").unwrap();
        commit("create a");
        let signature = repo.refs_signature();
        std::fs::rename(dir.join("a.txt"), dir.join("b.txt")).unwrap();
        commit("rename");
        assert_ne!(repo.refs_signature(), signature, "new commit changes the signature");
        std::fs::write(dir.join("b.txt"), "1\n2\n3\n4\n5\n").unwrap();
        commit("change b");
        let history = repo.file_history(Path::new("b.txt"), 10).unwrap();
        let subjects: Vec<_> = history.iter().map(|(c, p)| (c.subject.as_str(), p.to_string_lossy().into_owned())).collect();
        assert_eq!(subjects, [("change b", "b.txt".into()), ("rename", "b.txt".into()), ("create a", "a.txt".into())]);
        let first = repo.commit_info(&history[2].0.hash).unwrap();
        assert_eq!((first.subject.as_str(), first.parents.len()), ("create a", 0));
        assert_eq!(repo.commit_info("HEAD").unwrap().parents, [history[1].0.hash.clone()]);

        let ids = repo.index_ids(&[PathBuf::from("b.txt"), PathBuf::from("missing")]).unwrap();
        assert_eq!((ids.len(), ids[0].0.clone(), ids[0].1.len()), (1, PathBuf::from("b.txt"), 40));
        std::fs::write(dir.join("b.txt"), "x\n").unwrap();
        repo.stage(&[PathBuf::from("b.txt")]).unwrap();
        assert_ne!(repo.index_ids(&[PathBuf::from("b.txt")]).unwrap()[0].1, ids[0].1, "stage changes the id");

        assert!(repo.tracks_any(Path::new(".")).unwrap());
        assert!(!repo.tracks_any(Path::new("target")).unwrap());

        repo.create_tag("v1", "HEAD", "").unwrap();
        repo.create_tag("v2", "HEAD", "Release two").unwrap();
        let tags = repo.tags().unwrap();
        assert!(tags.contains(&("v2".into(), "Release two".into())) && tags.iter().any(|(n, _)| n == "v1"));
        repo.delete_tag("v1").unwrap();
        assert_eq!(repo.tags().unwrap().len(), 1);

        repo.add_remote("backup", "https://example.com/x.git").unwrap();
        assert_eq!(repo.remotes().unwrap(), ["backup"]);
        repo.remove_remote("backup").unwrap();
        assert!(repo.remotes().unwrap().is_empty());

        let tree = base.join("source.worktrees").join("feature");
        repo.add_worktree(&tree, "feature", true).unwrap();
        let worktrees = repo.worktrees().unwrap();
        assert_eq!((worktrees.len(), worktrees[1].branch.as_deref(), worktrees[0].main), (2, Some("feature"), true));
        assert!(tree.join("b.txt").exists());
        repo.remove_worktree(&tree, false).unwrap();
        assert_eq!(repo.worktrees().unwrap().len(), 1);

        let cloned = Repo::clone(&dir.to_string_lossy(), &base).unwrap_err();
        assert!(cloned.contains("already exists"), "target folder already exists: {cloned}");
        let copy = base.join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        let cloned = Repo::clone(&dir.to_string_lossy(), &copy).unwrap();
        assert!(cloned.join("b.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Stage one hunk via `stage_text`, then a conflicting merge: detect, abort, continue.
    #[test]
    fn hunk_and_conflict_round_trip() {
        let dir = std::env::temp_dir().join(format!("git-conflict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        if git(&dir, &["init", "-q", "-b", "main"], None).is_err() {
            eprintln!("git not available, test skipped");
            return;
        }
        for (k, v) in [("user.name", "Tester"), ("user.email", "t@example.com"), ("core.autocrlf", "false")] {
            git(&dir, &["config", k, v], None).unwrap();
        }
        let repo = Repo { root: dir.clone() };
        let a = Path::new("a.txt");
        let commit = |text: &str, message: &str| {
            std::fs::write(dir.join(a), text).unwrap();
            repo.stage(&[a.to_path_buf()]).unwrap();
            repo.commit(message, CommitOptions::default()).unwrap();
        };
        commit("1\n2\n3\n", "initial");

        let current = "X\n2\nY\n";
        std::fs::write(dir.join(a), current).unwrap();
        let index = repo.index_text(a).unwrap();
        let changes = line_changes(&index, current);
        assert_eq!(changes.len(), 2);
        let (range, text) = splice_lines(current, &changes[0].lines, &index, &changes[0].base);
        let mut staged = index.clone();
        staged.replace_range(range, &text);
        repo.stage_text(a, &staged).unwrap();
        assert_eq!(repo.index_text(a).as_deref(), Some("X\n2\n3\n"), "only the first hunk is staged");
        let e = &repo.status().unwrap().entries[0];
        assert_eq!((e.staged, e.unstaged), (Some(Change::Modified), Some(Change::Modified)));
        repo.unstage(&[a.to_path_buf()]).unwrap();
        repo.discard(&[a.to_path_buf()], &[]).unwrap();

        repo.create_branch("other", None).unwrap();
        commit("1\nother\n3\n", "from other");
        repo.checkout("main").unwrap();
        commit("1\nmain\n3\n", "from main");
        assert_eq!(repo.status().unwrap().operation, None);
        assert!(git(&dir, &["merge", "other"], None).is_err(), "merge must conflict");
        let s = repo.status().unwrap();
        assert_eq!((s.operation, s.entries[0].unstaged), (Some(Operation::Merge), Some(Change::Conflict)));
        assert!(s.merge_message.unwrap().starts_with("Merge branch 'other'"));
        repo.abort(Operation::Merge).unwrap();
        assert_eq!(repo.status().unwrap().operation, None);
        assert_eq!(std::fs::read_to_string(dir.join(a)).unwrap(), "1\nmain\n3\n");

        assert!(git(&dir, &["merge", "other"], None).is_err());
        std::fs::write(dir.join(a), "1\nboth\n3\n").unwrap();
        repo.stage(&[a.to_path_buf()]).unwrap();
        repo.continue_operation(Operation::Merge, "Manual merge").unwrap();
        assert_eq!(repo.status().unwrap().operation, None);
        let merge = &repo.log(1, false).unwrap()[0];
        assert_eq!((merge.parents.len(), merge.subject.as_str()), (2, "Manual merge"), "merge commit with message from input");

        // Conflicting rebase: the message from input is used, the original commit author stays.
        repo.create_branch("rebase-this", Some("main~1")).unwrap();
        std::fs::write(dir.join(a), "1\nclash\n3\n").unwrap();
        git(&dir, &["-c", "user.name=Original", "commit", "-q", "-am", "original message"], None).unwrap();
        assert!(git(&dir, &["rebase", "main"], None).is_err(), "rebase must conflict");
        assert_eq!(repo.status().unwrap().operation, Some(Operation::Rebase));
        std::fs::write(dir.join(a), "1\nrebase\n3\n").unwrap();
        repo.stage(&[a.to_path_buf()]).unwrap();
        repo.continue_operation(Operation::Rebase, "New message\n\nbody").unwrap();
        assert_eq!(repo.status().unwrap().operation, None);
        let top = git(&dir, &["log", "-1", "--format=%an|%B"], None).unwrap();
        assert_eq!(top.trim(), "Original|New message\n\nbody");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two clones of one bare remote: publish, ahead/behind, pull/push, and branches.
    #[test]
    fn remote_and_branches_round_trip() {
        let dir = std::env::temp_dir().join(format!("git-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        if git(&dir, &["init", "-q", "--bare", "-b", "main", "origin.git"], None).is_err() {
            eprintln!("git not available, test skipped");
            return;
        }
        let init = |path: &Path| {
            for (k, v) in [("user.name", "Tester"), ("user.email", "t@example.com"), ("core.autocrlf", "false"), ("pull.rebase", "false")] {
                git(path, &["config", k, v], None).unwrap();
            }
            Repo { root: path.to_path_buf() }
        };
        let commit = |repo: &Repo, file: &str| {
            std::fs::write(repo.root.join(file), file).unwrap();
            repo.stage(&[PathBuf::from(file)]).unwrap();
            repo.commit(file, CommitOptions::default()).unwrap();
        };
        git(&dir.join("a"), &["init", "-q", "-b", "main"], None).unwrap();
        let a = init(&dir.join("a"));
        git(&a.root, &["remote", "add", "origin", "../origin.git"], None).unwrap();
        assert!(a.status().unwrap().unborn);
        commit(&a, "1.txt");
        let s = a.status().unwrap();
        assert_eq!((s.branch.as_deref(), s.upstream.as_deref(), s.unborn), (Some("main"), None, false));
        assert_eq!(a.remotes().unwrap(), vec!["origin".to_string()]);
        a.publish("origin", "main").unwrap();
        assert_eq!(a.status().unwrap().upstream.as_deref(), Some("origin/main"));

        git(&dir, &["clone", "-q", "origin.git", "b"], None).unwrap();
        let b = init(&dir.join("b"));
        commit(&a, "2.txt");
        commit(&a, "3.txt");
        assert_eq!(a.status().unwrap().ahead, 2);
        a.push().unwrap();
        b.fetch().unwrap();
        assert_eq!(b.status().unwrap().behind, 2);
        b.pull().unwrap();
        let s = b.status().unwrap();
        assert_eq!((s.ahead, s.behind), (0, 0));
        assert!(b.root.join("3.txt").exists());

        b.create_branch("feature", None).unwrap();
        assert_eq!(b.status().unwrap().branch.as_deref(), Some("feature"));
        b.rename_branch("feature-2").unwrap();
        commit(&b, "4.txt");
        b.checkout("main").unwrap();
        let names: Vec<(String, bool, bool)> = b.branches().unwrap().into_iter().map(|x| (x.name, x.remote, x.head)).collect();
        assert!(names.contains(&("feature-2".into(), false, false)) && names.contains(&("main".into(), false, true)), "{names:?}");
        assert!(names.contains(&("origin/main".into(), true, false)), "{names:?}");
        assert!(b.delete_branch("feature-2", false).unwrap_err().contains("not fully merged"));
        b.delete_branch("feature-2", true).unwrap();

        // Branch that exists only on the remote: checkout creates a local branch tracking it.
        a.create_branch("from-a", None).unwrap();
        a.publish("origin", "from-a").unwrap();
        b.fetch().unwrap();
        b.checkout_tracking("origin/from-a").unwrap();
        let s = b.status().unwrap();
        assert_eq!((s.branch.as_deref(), s.upstream.as_deref()), (Some("from-a"), Some("origin/from-a")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Folder with several repos: parent + direct child, grandchild only with depth 2.
    #[test]
    fn discover_all_finds_nested_repos() {
        let dir = std::env::temp_dir().join(format!("git-multi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["a", "b/c", "node_modules/x", "plain"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        if git(&dir.join("a"), &["init", "-q"], None).is_err() {
            eprintln!("git not available, test skipped");
            return;
        }
        for sub in ["b/c", "node_modules/x"] {
            git(&dir.join(sub), &["init", "-q"], None).unwrap();
        }
        let roots = |depth| Repo::discover_all(&dir, depth).into_iter().map(|r| r.root).collect::<Vec<_>>();
        assert_eq!(roots(1), vec![dir.join("a")]);
        assert_eq!(roots(2), vec![dir.join("a"), dir.join("b").join("c")]);
        assert_eq!(roots(0), Vec::<PathBuf>::new());
        // Folder inside a repo: its parent repo is included, first.
        git(&dir, &["init", "-q"], None).unwrap();
        assert_eq!(Repo::discover_all(&dir.join("plain"), 1)[0].root, dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
