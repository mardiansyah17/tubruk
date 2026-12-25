//! Session history: transcripts stored by the CLI in `~/.claude/projects/<cwd>/<id>.jsonl` (or
//! under `CLAUDE_CONFIG_DIR`). The format is internal like the protocol, so reading is tolerant:
//! unknown lines are skipped.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use agent_protocol::{Event, Scope, SessionInfo, format_iso8601, parse_iso8601};
use regex::Regex;
use serde_json::{Value, json};

use crate::parse;

/// The CLI's config folder: `CLAUDE_CONFIG_DIR`, or `~/.claude`.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| std::env::home_dir().map(|h| h.join(".claude")))
}

/// Longest name of a transcript folder; a longer one is cut off here and ends in a hash.
const MAX_FOLDER: usize = 200;

/// Transcript folder for project `cwd`.
pub fn sessions_dir(cwd: &Path) -> Option<PathBuf> {
    Some(config_dir()?.join("projects").join(folder_name(&cwd.to_string_lossy())))
}

/// Every character other than an ASCII letter/digit becomes `-`. Lengths and the hash count UTF-16 units, like the CLI.
fn folder_name(cwd: &str) -> String {
    let name: String = cwd.encode_utf16().map(|c| u8::try_from(c).map(char::from).ok().filter(char::is_ascii_alphanumeric).unwrap_or('-')).collect();
    if name.len() <= MAX_FOLDER {
        return name;
    }
    let mut hash = cwd.encode_utf16().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c.into())).unsigned_abs();
    let mut digits = Vec::new();
    while hash > 0 || digits.is_empty() {
        digits.push(char::from_digit(hash % 36, 36).unwrap_or('0'));
        hash /= 36;
    }
    format!("{}-{}", &name[..MAX_FOLDER], digits.iter().rev().collect::<String>())
}

/// Archive record of a session, in its `<id>/` folder: `{"archived": true, "at": "<ISO 8601>"}`. Shared with the
/// CLI's session picker (Ctrl+E) and the VS Code extension; the transcript stays where it is.
const ARCHIVED: &str = "archived.json";
/// Subfolder where Tubruk up to 0.2.4 moved archived transcripts ([`migrate_archive`]).
const OLD_ARCHIVE: &str = "archived";

/// File in a transcript folder naming other ones, one per line: `/add-dir` writes it to the folder of the added
/// directory, whose session list then includes the sessions of the project it was added to.
const ALIASES: &str = ".session-aliases";

/// All transcript folders.
fn all_dirs() -> Vec<PathBuf> {
    let projects = config_dir().map(|d| d.join("projects"));
    projects.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// Transcript folders to look in for the sessions of project `cwd`: its own first. `worktrees` = all of its repository.
fn session_dirs(cwd: &Path, worktrees: &[PathBuf], scope: Scope) -> Vec<PathBuf> {
    if scope == Scope::All {
        return all_dirs();
    }
    let Some(own) = sessions_dir(cwd) else { return Vec::new() };
    // The CLI has two ways: by folder name if there are several worktrees (the folders inside them come along), or
    // else what `/add-dir` left.
    let others: Vec<PathBuf> = if worktrees.len() > 1 {
        let names: Vec<String> = worktrees.iter().map(|w| folder_name(&w.to_string_lossy()).to_lowercase()).collect();
        let belongs = |name: String| names.iter().any(|w| name.strip_prefix(w.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')));
        all_dirs().into_iter().filter(|d| d.file_name().is_some_and(|n| belongs(n.to_string_lossy().to_lowercase()))).collect()
    } else {
        let aliases = std::fs::read_to_string(own.join(ALIASES)).unwrap_or_default();
        // Only next to it: sessions found through this file can also be renamed and deleted.
        aliases.lines().map(|l| PathBuf::from(l.trim())).filter(|d| d.parent() == own.parent()).collect()
    };
    let mut dirs = vec![own];
    dirs.extend(others.into_iter().filter(|d| !d.as_os_str().eq_ignore_ascii_case(dirs[0].as_os_str())).collect::<Vec<_>>());
    dirs
}

/// The one of `worktrees` that has `path`: the innermost, because one can be inside another.
pub fn worktree_of<'a>(path: &Path, worktrees: &'a [PathBuf]) -> Option<&'a PathBuf> {
    // Written by different programs: `c:\x` and `C:/x` are the same.
    let parts = |p: &Path| p.components().map(|c| c.as_os_str().to_ascii_lowercase()).collect::<Vec<_>>();
    let path = parts(path);
    worktrees.iter().filter(|w| path.starts_with(&parts(w))).max_by_key(|w| w.components().count())
}

/// Folder that has the transcript of session `id`: the one of `cwd`, or else any, like `claude --resume <id>`.
fn session_dir(cwd: &Path, id: &str) -> io::Result<PathBuf> {
    check_id(id)?;
    let has = |d: &PathBuf| d.join(format!("{id}.jsonl")).is_file();
    let found = sessions_dir(cwd).filter(has).or_else(|| all_dirs().into_iter().find(has));
    found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "session transcript not found"))
}

/// Sessions of project `cwd`, latest message first: the ones the CLI's picker (`claude --resume`) lists too, in the
/// same order and under the same title. `worktrees` = all worktrees of the Git repository `cwd` is in.
pub fn list_sessions(cwd: &Path, worktrees: &[PathBuf], scope: Scope) -> Vec<SessionInfo> {
    list_in(cwd, worktrees, scope, false)
}

/// Archived sessions ([`archive_session`]), otherwise like [`list_sessions`].
pub fn list_archived_sessions(cwd: &Path, worktrees: &[PathBuf], scope: Scope) -> Vec<SessionInfo> {
    session_dirs(cwd, worktrees, scope).iter().for_each(|d| migrate_archive(d));
    list_in(cwd, worktrees, scope, true)
}

fn list_in(cwd: &Path, worktrees: &[PathBuf], scope: Scope, archived: bool) -> Vec<SessionInfo> {
    let here = (scope == Scope::Project && worktrees.len() > 1).then(|| worktree_of(cwd, worktrees)).flatten();
    let mut sessions = list_dirs(&session_dirs(cwd, worktrees, scope), archived);
    sessions.retain(|s| match &s.cwd {
        Some(c) if here.is_some() => worktree_of(c, worktrees) == here,
        Some(c) if scope != Scope::All && worktrees.len() < 2 => !is_namesake(c, cwd),
        _ => true,
    });
    sessions
}

/// Archive session `id` (`archive`) or restore it from the archive.
pub fn archive_session(cwd: &Path, id: &str, archive: bool) -> io::Result<()> {
    archive_in(&session_dir(cwd, id)?, id, archive)
}

/// Delete the transcript of session `id` along with its `<id>/` folder.
pub fn delete_session(cwd: &Path, id: &str) -> io::Result<()> {
    delete_in(&session_dir(cwd, id)?, id)
}

/// Name session `id`, like Ctrl+R in the CLI's picker. Not for a session that is running: its process keeps the name
/// too (`rename_session` request).
pub fn rename_session(cwd: &Path, id: &str, name: &str) -> io::Result<()> {
    let name = one_line(name).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the name is empty"))?;
    let mut file = std::fs::File::options().read(true).append(true).open(session_dir(cwd, id)?.join(format!("{id}.jsonl")))?;
    let mut last = *b"\n";
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }
    let row = json!({"type": "custom-title", "customTitle": name, "sessionId": id});
    // A single write: the CLI may be appending too.
    file.write_all(format!("{}{row}\n", if last == *b"\n" { "" } else { "\n" }).as_bytes())
}

/// The id is used as a file name: reject ones that could escape the session folder.
fn check_id(id: &str) -> io::Result<()> {
    match id.is_empty() || id.contains(['/', '\\', '.', ':']) {
        true => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid session id: {id}"))),
        false => Ok(()),
    }
}

fn archive_in(dir: &Path, id: &str, archive: bool) -> io::Result<()> {
    check_id(id)?;
    let record = dir.join(id).join(ARCHIVED);
    if !archive {
        return match std::fs::remove_file(record) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(dir.join(id))?;
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    platform::write_atomic(&record, json!({"archived": true, "at": format_iso8601(now as i64)}).to_string().as_bytes())
}

/// Bring transcripts archived by an older Tubruk back to the project folder, with an archive record instead: in
/// their subfolder neither the CLI nor the extension finds them.
fn migrate_archive(dir: &Path) {
    let old = dir.join(OLD_ARCHIVE);
    let Ok(files) = std::fs::read_dir(&old) else { return };
    for file in files.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "jsonl")) {
        let Some(id) = file.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let to = dir.join(format!("{id}.jsonl"));
        if to.exists() {
            continue;
        }
        if old.join(&id).is_dir() && !dir.join(&id).exists() && std::fs::rename(old.join(&id), dir.join(&id)).is_err() {
            continue;
        }
        // The record first: the session must not show up as active in between.
        if archive_in(dir, &id, true).is_ok() {
            let _ = std::fs::rename(&file, to);
        }
    }
    // Only succeeds once it is empty.
    let _ = std::fs::remove_dir(old);
}

fn delete_in(dir: &Path, id: &str) -> io::Result<()> {
    check_id(id)?;
    std::fs::remove_file(dir.join(format!("{id}.jsonl")))?;
    match dir.join(id).is_dir() {
        true => std::fs::remove_dir_all(dir.join(id)),
        false => Ok(()),
    }
}

/// Sessions in `dirs` that are archived (`archived`) or not.
fn list_dirs(dirs: &[PathBuf], archived: bool) -> Vec<SessionInfo> {
    let files = dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path());
    let mut sessions: Vec<SessionInfo> = files
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .filter_map(|path| {
            let id = path.file_stem()?.to_string_lossy().into_owned();
            let folder = path.with_extension("");
            let record = archived_at(&folder);
            // Saves reading the transcript.
            if archived && record.is_none() {
                return None;
            }
            let (summary, changed) = summary_of(&path)?;
            let continued = || summary.continued_in.as_ref().is_some_and(|id| check_id(id).is_ok() && summary_of(&path.with_file_name(format!("{id}.jsonl"))).is_some_and(|(s, _)| s.started));
            // A prompt sent after archiving brings the session back.
            if summary.hidden || !summary.started || record.is_some_and(|at| at >= summary.prompted) != archived || continued() {
                return None;
            }
            let title = summary.renamed.or_else(|| saved_title(&folder)).or(summary.title).unwrap_or_else(|| "(session)".into());
            // Opening a session writes to its file too, so the file's own time says little.
            let modified = summary.active.map(|t| SystemTime::UNIX_EPOCH + t);
            Some(SessionInfo { cwd: summary.cwd, branch: summary.branch, ..SessionInfo::new(id, title, modified.unwrap_or(changed)) })
        })
        .collect();
    sessions.sort_by_key(|s| std::cmp::Reverse(s.modified));
    sessions
}

/// Whether `other` is another folder than `cwd` with the same transcript folder (`a-b` and `a\b`). One that is gone
/// is taken for `cwd` before it was moved.
fn is_namesake(other: &Path, cwd: &Path) -> bool {
    other != cwd && sessions_dir(other) == sessions_dir(cwd) && other.canonicalize().is_ok_and(|o| cwd.canonicalize().is_ok_and(|c| o != c))
}

/// Summary of the transcript at `path`, and when the file changed last.
fn summary_of(path: &Path) -> Option<(Summary, SystemTime)> {
    let meta = path.metadata().ok()?;
    let changed = meta.modified().ok()?;
    Some((cached_summary(path, (changed, meta.len()), || read_summary(path)), changed))
}

/// When the session with folder `dir` was archived (Unix seconds), if it is.
fn archived_at(dir: &Path) -> Option<i64> {
    let record: Value = serde_json::from_slice(&std::fs::read(dir.join(ARCHIVED)).ok()?).ok()?;
    parse_iso8601(record["at"].as_str()?).filter(|_| record["archived"] == true)
}

/// Name given to the session with folder `dir` that is no longer near the end of its transcript.
fn saved_title(dir: &Path) -> Option<String> {
    let saved: Value = serde_json::from_slice(&std::fs::read(dir.join("custom-title.json")).ok()?).ok()?;
    saved["customTitle"].as_str().and_then(one_line)
}

/// What the session lists need to know about one transcript.
#[derive(Clone, Debug, Default, PartialEq)]
struct Summary {
    /// There are messages, not only titles and the like.
    started: bool,
    /// Left out by the CLI's picker: made by `claude -p`, the SDK, or a background service or an agent
    /// team, or started with `/loop`.
    hidden: bool,
    /// Folder it was started in, or moved to.
    cwd: Option<PathBuf>,
    /// Git branch it was on last.
    branch: Option<String>,
    /// The conversation went on in this session, which is listed instead.
    continued_in: Option<String>,
    /// Name given by the user (`/rename`), near the end of the transcript.
    renamed: Option<String>,
    /// Title if the user gave none.
    title: Option<String>,
    /// Time of the last prompt (Unix seconds).
    prompted: i64,
    /// Time of the last message (since 1970), if it is near the end.
    active: Option<Duration>,
}

/// [`Summary`] of the transcript at `path`, read (`read`) only if the file changed (`stamp`: modification time
/// and size) since it was last asked for: the session lists are reloaded often.
// ponytail: entries of deleted transcripts stay until the editor closes (a path and a title each).
fn cached_summary(path: &Path, stamp: (SystemTime, u64), read: impl FnOnce() -> Summary) -> Summary {
    type Summaries = HashMap<PathBuf, ((SystemTime, u64), Summary)>;
    static SUMMARIES: LazyLock<Mutex<Summaries>> = LazyLock::new(Default::default);
    let lock = || SUMMARIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, summary)) = lock().get(path).filter(|(s, _)| *s == stamp) {
        return summary.clone();
    }
    // Not locked while reading: lists of several projects load at the same time.
    let summary = read();
    lock().insert(path.to_path_buf(), (stamp, summary.clone()));
    summary
}

/// A saved conversation.
#[derive(Debug, Default, PartialEq)]
pub struct Conversation {
    /// Its contents, ready to display like an ongoing conversation, and the permission mode it was in.
    pub events: Vec<Event>,
    /// Model that answered last; the CLI continues on it unless told otherwise.
    pub model: Option<String>,
}

/// Contents of session `id`.
pub fn load_session(cwd: &Path, id: &str) -> io::Result<Conversation> {
    let dir = session_dir(cwd, id)?;
    let mut conversation = transcript(&std::fs::read_to_string(dir.join(format!("{id}.jsonl")))?);
    conversation.events.extend(workflow_runs(&dir.join(id).join("workflows")));
    Ok(conversation)
}

/// Agents of the workflows a session ran; the transcript itself does not name them.
fn workflow_runs(dir: &Path) -> Vec<Event> {
    let runs = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
    runs.filter_map(|p| crate::tasks::from_run(&serde_json::from_slice(&std::fs::read(p).ok()?).ok()?)).map(|t| Event::Task(Box::new(t))).collect()
}

/// Conversation of subagent `agent` of session `id` (also while it runs: the CLI appends every step). Workflow
/// agents are one folder deeper. `known` = file size at the last read: `Ok(None)` if nothing was added.
pub fn load_subagent(cwd: &Path, id: &str, agent: &str, known: u64) -> io::Result<Option<(u64, Vec<Event>)>> {
    let dir = session_dir(cwd, id)?;
    check_id(agent)?;
    let path = subagent_file(&dir.join(id).join("subagents"), agent).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "this agent has no transcript"))?;
    if path.metadata()?.len() == known {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)?;
    Ok(Some((text.len() as u64, to_events(rows(&text, true).iter()))))
}

fn subagent_file(dir: &Path, agent: &str) -> Option<PathBuf> {
    let name = format!("agent-{agent}.jsonl");
    let runs = std::fs::read_dir(dir.join("workflows")).into_iter().flatten().flatten().map(|run| run.path());
    std::iter::once(dir.to_path_buf()).chain(runs).map(|d| d.join(&name)).find(|p| p.is_file())
}

/// `parentUuid` of message `uuid` in the transcript of session `id`: the last entry kept if the
/// conversation is rewound to before that message ([`crate::Options::resume_at`]). `Ok(None)` = that message
/// is the first.
pub fn parent_uuid(cwd: &Path, id: &str, uuid: &str) -> io::Result<Option<String>> {
    let dir = session_dir(cwd, id)?;
    parent_in(&std::fs::read_to_string(dir.join(format!("{id}.jsonl")))?, uuid)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "message not found in the session transcript"))
}

fn parent_in(transcript: &str, uuid: &str) -> Option<Option<String>> {
    transcript
        .lines()
        .filter(|l| l.contains(uuid))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|m| m["uuid"] == uuid)
        .map(|m| m["parentUuid"].as_str().map(str::to_string))
}

/// How much of the start and of the end of a transcript is read for its [`Summary`], as much as the CLI and the
/// extension read: a project easily has hundreds of MB of transcripts. The CLI repeats the titles while a session
/// goes on, so the latest ones are near the end.
const PART: u64 = 64 * 1024;

fn read_summary(path: &Path) -> Summary {
    let read = || -> io::Result<(String, Option<String>)> {
        let mut file = std::fs::File::open(path)?;
        let mut part = |from: u64| -> io::Result<String> {
            file.seek(SeekFrom::Start(from))?;
            let mut bytes = Vec::new();
            (&file).take(PART).read_to_end(&mut bytes)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        };
        let len = path.metadata()?.len();
        Ok((part(0)?, (len > PART).then(|| part(len - PART)).transpose()?))
    };
    read().map_or_else(|_| Summary::default(), |(head, tail)| summary(&head, tail.as_deref()))
}

/// Summary of a transcript from its start and its end (`None` = the start is everything). Lines cut off in between
/// don't parse, so they are skipped.
fn summary(head: &str, tail: Option<&str>) -> Summary {
    // Also in a message that is itself cut off (a large pasted image).
    let started = [Some(head), tail].into_iter().flatten().any(|t| t.contains("\"parentUuid\":"));
    let rows = |text: &str| text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).collect::<Vec<_>>();
    let head = rows(head);
    let tail = tail.map(rows);
    let tail = tail.as_ref().unwrap_or(&head);
    let last = |rows: &[Value], kind: &str, key: &str| rows.iter().rev().filter(|m| m["type"] == kind).find_map(|m| m[key].as_str().and_then(one_line));

    let time = |m: &Value| parse_iso8601(m["timestamp"].as_str()?);
    // Several sessions can go on within the same second.
    let precise = |m: &Value| {
        let millis = m["timestamp"].as_str().and_then(|t| t.split_once('.')?.1.get(..3)?.parse().ok()).unwrap_or(0);
        Some(Duration::from_secs(time(m)?.try_into().ok()?) + Duration::from_millis(millis))
    };
    let backwards = || tail.iter().rev().chain(head.iter().rev());
    let entrypoint = head.iter().chain(tail.iter().rev()).find_map(|m| m["entrypoint"].as_str()).unwrap_or_default();
    let first = head.iter().find(|m| m.get("parentUuid").is_some());
    let nested = |m: Option<&Value>| m.is_some_and(|m| m["nestedSession"] == true);
    let hidden = matches!(entrypoint, "sdk-cli" | "sdk-ts" | "sdk-py")
        || first.is_some_and(|m| m["sessionKind"] == "daemon" || m["sessionKind"] == "daemon-worker")
        || (nested(first) && nested(tail.iter().rfind(|m| m.get("parentUuid").is_some())))
        || head.first().is_some_and(|m| m["isSidechain"] == true)
        || head.iter().chain(tail).any(|m| m["teamName"].is_string())
        || head.iter().find(|m| m["type"] == "user" && user_text(m).is_some()).is_some_and(|m| m["message"]["content"].to_string().contains("<command-name>/loop</command-name>"));
    // Only if nothing was said after it.
    let answered = |m: &Value| m["type"] == "assistant" && m["isApiErrorMessage"] != true && m["message"]["stop_reason"].is_string();
    let end = tail.iter().rev().find(|m| m["type"] == "continued-in" || answered(m) || (m["type"] == "user" && user_text(m).is_some()));

    Summary {
        started,
        hidden,
        cwd: backwards().find_map(|m| m["relocatedCwd"].as_str()).or_else(|| head.iter().find_map(|m| m["cwd"].as_str())).map(PathBuf::from),
        branch: backwards().find_map(|m| m["gitBranch"].as_str()).filter(|b| !b.is_empty()).map(str::to_string),
        continued_in: end.and_then(|m| m["continuedInSessionId"].as_str()).map(str::to_string),
        renamed: last(tail, "custom-title", "customTitle"),
        title: last(&head, "custom-title", "customTitle")
            .or_else(|| last(tail, "ai-title", "aiTitle"))
            .or_else(|| last(&head, "ai-title", "aiTitle"))
            .or_else(|| last(tail, "last-prompt", "lastPrompt"))
            .or_else(|| last(tail, "summary", "summary"))
            .or_else(|| first_prompt(&head)),
        prompted: backwards().find(|m| is_prompt(m)).and_then(time).unwrap_or(0),
        active: tail.iter().rev().filter(|m| m["type"] == "user" || m["type"] == "assistant").find_map(precise),
    }
}

/// A `user` line typed by a person: not a tool result, nor a message from another agent or session.
fn is_prompt(m: &Value) -> bool {
    m["type"] == "user" && m["toolUseResult"].is_null() && (m["origin"].is_null() || m["origin"]["kind"] == "human") && user_text(m).is_some()
}

/// Commands of the CLI itself: they say nothing about the conversation, unlike a skill or a command of the user's.
// ponytail: as of CLI 2.1.358, which doesn't say in the transcript what kind of command it was. One that is missing
// only gets its arguments in the title.
const BUILT_IN: &[&str] = &[
    "add-dir", "advisor", "agents", "allowed-tools", "app", "auto-mode-setup", "autocompact", "background", "bashes",
    "branch", "btw", "bug", "cd", "checkpoint", "chrome", "clear", "color", "compact", "config", "context",
    "continue", "copy", "cost", "desktop", "diff", "effort", "exit", "export", "extra-usage", "fast", "feedback",
    "focus", "fork", "goal", "heapdump", "help", "hooks", "ide", "init", "insights", "install-github-app",
    "install-slack-app", "keybindings", "login", "logout", "marketplace", "mcp", "memory", "mobile", "model", "new",
    "output-style", "passes", "permissions", "plan", "plugin", "plugins", "powerup", "privacy-settings", "quit",
    "radio", "rate-limit-options", "rc", "recap", "release-notes", "reload-plugins", "reload-skills",
    "remote-control", "remote-env", "rename", "reset", "resume", "rewind", "sandbox", "scroll-speed",
    "security-review", "settings", "setup-bedrock", "setup-vertex", "skills", "stats", "status", "statusline",
    "stickers", "stop", "tasks", "team-onboarding", "teleport", "terminal-setup", "theme", "tui", "ultrareview",
    "undo", "upgrade", "usage", "usage-credits", "vim", "voice", "web-setup", "workflows",
];

/// First prompt; the name of a slash command that is built in or has no arguments only if there is nothing else.
fn first_prompt(rows: &[Value]) -> Option<String> {
    let mut bare = None;
    for part in rows.iter().filter(|m| m["type"] == "user").flat_map(typed_parts) {
        match command(part) {
            Some((name, args)) if args.is_empty() || BUILT_IN.contains(&name.trim_start_matches('/')) => bare = bare.or(Some(name)),
            None if shell(part).is_none() && (part.starts_with("[Request interrupted by user") || starts_with_tag(part)) => {}
            _ => return one_line(&typed_text(&without_paste_tags(part))),
        }
    }
    bare.and_then(one_line)
}

/// Whether `text` starts with `<tag>`, which is not a title for the CLI even if the user typed it.
fn starts_with_tag(text: &str) -> bool {
    let Some(rest) = text.trim_start().strip_prefix('<') else { return false };
    let name = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    rest.starts_with(|c: char| c.is_ascii_lowercase()) && name.starts_with(|c: char| c == '>' || c.is_whitespace())
}

/// `text` with the contents of `<pasted_content id="1a2b">` blocks in place of the blocks.
fn without_paste_tags(text: &str) -> Cow<'_, str> {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?s)\\n{0,2}<pasted_content id=\"[0-9a-f]{4}\">\\n(.*?)\\n?</pasted_content id=\"[0-9a-f]{4}\">\\n{0,2}").unwrap());
    BLOCK.replace_all(text, "$1")
}

/// `text` as a title: on one line, at most 200 characters.
fn one_line(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = match line.char_indices().nth(200) {
        Some((end, _)) => format!("{}\u{2026}", line[..end].trim_end()),
        None => line,
    };
    (!title.is_empty()).then_some(title)
}

/// Text typed by the user in a `user` line (without CLI/IDE-inserted blocks), or `None`.
pub(crate) fn user_text(m: &Value) -> Option<String> {
    let text = typed_parts(m).into_iter().map(typed_text).collect::<Vec<_>>().join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The parts of a `user` line that the user typed, as stored.
fn typed_parts(m: &Value) -> Vec<&str> {
    if m["isMeta"] == true || m["isSidechain"] == true || m["isCompactSummary"] == true {
        return Vec::new();
    }
    let parts: Vec<&str> = match &m["message"]["content"] {
        Value::String(s) => vec![s.as_str()],
        Value::Array(blocks) => blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect(),
        _ => vec![],
    };
    parts.into_iter().filter(|t| !t.trim().is_empty() && (!is_injected(t) || command(t).is_some() || shell(t).is_some())).collect()
}

/// A part as the user typed it: `/usage x` for a slash command, `! ls` for a shell command.
fn typed_text(part: &str) -> String {
    match (shell(part), command(part)) {
        (Some(line), _) => format!("! {line}"),
        (_, Some((name, ""))) => name.to_string(),
        (_, Some((name, args))) => format!("{name} {args}"),
        _ => part.to_string(),
    }
}

/// Content of the first `<name>` tag in `text`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let start = text.find(&format!("<{name}>"))? + name.len() + 2;
    let end = start + text[start..].find(&format!("</{name}>"))?;
    Some(text[start..end].trim())
}

/// Name and arguments of a slash command, stored as tags: `<command-name>/usage</command-name>
/// <command-message>usage</command-message><command-args>x</command-args>`.
fn command(part: &str) -> Option<(&str, &str)> {
    Some((tag(part, "command-name")?, tag(part, "command-args").unwrap_or_default()))
}

/// Line of a shell command: `<bash-input>ls</bash-input>`.
fn shell(part: &str) -> Option<&str> {
    part.trim_start().starts_with("<bash-input>").then(|| tag(part, "bash-input"))?
}

/// A block inserted by the CLI or IDE, not typed by the user: entirely one tag
/// (`<ide_selection>…</ide_selection>`, `<command-name>…`, `<system-reminder>…`).
fn is_injected(text: &str) -> bool {
    let t = text.trim();
    let Some(rest) = t.strip_prefix('<') else { return false };
    let tag = rest.split(['>', ' ']).next().unwrap_or_default();
    !tag.is_empty() && t.ends_with(&format!("</{tag}>"))
}

fn transcript(text: &str) -> Conversation {
    let rows = rows(text, false);
    let active = active_branch(&rows);
    let rows: Vec<&Value> = rows.iter().zip(active).filter(|(_, active)| *active).map(|(m, _)| m).collect();
    let model = rows.iter().rev().filter(|m| m["type"] == "assistant").find_map(|m| m["message"]["model"].as_str().filter(|m| *m != crate::SYNTHETIC));
    let mode = rows.iter().rev().find_map(|m| m["permissionMode"].as_str());
    let mut events = to_events(rows.iter().copied());
    events.extend(mode.map(|m| Event::PermissionMode(m.to_string())));
    Conversation { events, model: model.map(str::to_string) }
}

/// Lines of the main conversation, or (`sidechain`) of a subagent's own transcript.
fn rows(text: &str, sidechain: bool) -> Vec<Value> {
    // API request dumps are large and hold nothing to show.
    let lines = text.lines().filter(|l| !l.starts_with("{\"type\":\"api-request"));
    let rows = lines.filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|m| (m["isSidechain"] == true) == sidechain);
    rows.map(|mut m| {
        // Only its place in the conversation matters, and some are large.
        if m["type"] == "attachment" {
            m["attachment"] = Value::Null;
        }
        m
    })
    .collect()
}

/// Which rows belong to the conversation as it stands. A rewind in the CLI goes on from an earlier message in the same
/// file, so what it dropped is still there as a side branch. Rows that are no messages always belong.
fn active_branch(rows: &[Value]) -> Vec<bool> {
    let text = |m: &Value, key: &str| m[key].as_str().map(str::to_string);
    let mut active: Vec<bool> = rows.iter().map(|m| m["uuid"].is_null()).collect();
    let places: HashMap<&str, usize> = rows.iter().enumerate().filter_map(|(i, m)| Some((m["uuid"].as_str()?, i))).collect();
    let is_message = |m: &Value| m["type"] == "user" || m["type"] == "assistant";
    let mut at = rows.iter().rposition(|m| is_message(m) && !m["uuid"].is_null());
    while let Some(i) = at.filter(|i| !active[*i]) {
        active[i] = true;
        // What was said before a compaction stays readable.
        let parent = text(&rows[i], "parentUuid").or_else(|| text(&rows[i], "logicalParentUuid"));
        // A parent that is not in the file: go on with the message before it, rather than losing everything older.
        at = parent.and_then(|p| places.get(p.as_str()).copied().or_else(|| rows[..i].iter().rposition(|m| !m["uuid"].is_null())));
    }
    // Every block of an answer is its own row, and the results of parallel tool calls hang off their own call: only
    // one of them is on the path walked above.
    let answers: HashSet<&str> = rows.iter().zip(&active).filter(|(m, a)| **a && m["type"] == "assistant").filter_map(|(m, _)| m["message"]["id"].as_str()).collect();
    for (i, m) in rows.iter().enumerate().filter(|(_, m)| m["type"] == "assistant") {
        active[i] |= m["message"]["id"].as_str().is_some_and(|id| answers.contains(id));
    }
    for (i, m) in rows.iter().enumerate().filter(|(_, m)| m["type"] == "user") {
        let is_result = m["message"]["content"].as_array().is_some_and(|c| c.iter().any(|b| b["type"] == "tool_result"));
        let call = m["sourceToolAssistantUUID"].as_str().or(m["parentUuid"].as_str());
        active[i] |= is_result && call.and_then(|c| places.get(c)).is_some_and(|c| active[*c] && rows[*c]["type"] == "assistant");
    }
    active
}

fn to_events<'a>(rows: impl Iterator<Item = &'a Value>) -> Vec<Event> {
    let mut events = Vec::new();
    for m in rows {
        match m["type"].as_str().unwrap_or_default() {
            "user" => {
                let uuid = m["uuid"].as_str().unwrap_or_default().to_string();
                events.extend(user_text(m).map(|text| Event::User { text, uuid }));
                events.extend(parse(m));
            }
            "assistant" => {
                // The text of `<synthetic>` messages is already dropped by `parse`.
                let streamed = m["message"]["model"] != crate::SYNTHETIC;
                for b in m["message"]["content"].as_array().into_iter().flatten().filter(|_| streamed) {
                    let text = |key: &str| b[key].as_str().filter(|t| !t.is_empty()).map(str::to_string);
                    match b["type"].as_str() {
                        Some("text") => events.extend(text("text").map(|text| Event::TextDelta { parent: None, text })),
                        Some("thinking") => events.extend(text("thinking").map(|text| Event::ThinkingDelta { parent: None, text })),
                        _ => {}
                    }
                }
                events.extend(parse(m));
            }
            // Compact boundaries show again when an old session is opened.
            "system" if m["subtype"] == "compact_boundary" => events.extend(parse(m)),
            // A background task ended, or an agent handed its report back.
            "queue-operation" if m["operation"] == "enqueue" => {
                let task = m["content"].as_str().and_then(|t| crate::tasks::from_notification(m, t).or_else(|| crate::tasks::from_message(t)));
                events.extend(task.map(|t| Event::Task(Box::new(t))));
            }
            _ => {}
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jsonl(lines: &[Value]) -> String {
        lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn folder_name_replaces_non_alphanumerics() {
        let dir = sessions_dir(Path::new("d:\\code\\ex\\tubruk")).unwrap();
        assert_eq!(dir.file_name().unwrap(), "d--code-ex-tubruk");
        assert_eq!(dir.parent().unwrap().file_name().unwrap(), "projects");
    }

    #[test]
    fn injected_blocks_are_not_user_text() {
        assert!(is_injected("<ide_selection>The user selected…</ide_selection>"));
        assert!(is_injected("<command-name>/compact</command-name>"));
        assert!(!is_injected("<div> is a tag"));
        assert!(!is_injected("fix the bug"));
        let m = json!({"type": "user", "message": {"content": [
            {"type": "text", "text": "<ide_opened_file>a.rs</ide_opened_file>"},
            {"type": "text", "text": "explain this"},
        ]}});
        assert_eq!(user_text(&m).as_deref(), Some("explain this"));
        let command = |text: &str| json!({"type": "user", "message": {"content": text}});
        let usage = "<command-name>/usage</command-name>\n<command-message>usage</command-message>\n<command-args></command-args>";
        assert_eq!(user_text(&command(usage)).as_deref(), Some("/usage"));
        let doctor = "<command-message>doctor</command-message>\n<command-name>/doctor</command-name>\n<command-args>fast</command-args>";
        assert_eq!(user_text(&command(doctor)).as_deref(), Some("/doctor fast"));
        assert_eq!(user_text(&json!({"type": "user", "isMeta": true, "message": {"content": "x"}})), None);
    }

    #[test]
    fn archive_restore_and_delete() {
        let dir = std::env::temp_dir().join(format!("ce-claude-sessions-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("s1/subagents")).unwrap();
        let user = |at: &str| json!({"type": "user", "parentUuid": null, "timestamp": at, "message": {"content": "hi"}}).to_string();
        std::fs::write(dir.join("s1.jsonl"), user("2026-01-01T00:00:00Z")).unwrap();
        std::fs::write(dir.join("s2.jsonl"), user("2026-01-01T00:00:00Z")).unwrap();
        let ids = |archived| list_dirs(std::slice::from_ref(&dir), archived).into_iter().map(|s| s.id).collect::<Vec<_>>();

        archive_in(&dir, "s1", true).unwrap();
        assert_eq!((ids(false), ids(true)), (vec!["s2".into()], vec!["s1".to_string()]));
        assert!(dir.join("s1.jsonl").is_file(), "the CLI still finds it by id");
        archive_in(&dir, "s1", false).unwrap();
        archive_in(&dir, "s1", false).unwrap();
        assert_eq!((ids(false).len(), ids(true).len()), (2, 0), "restored; doing it twice is fine");

        // Archived by the CLI, then used again there.
        std::fs::create_dir_all(dir.join("s2")).unwrap();
        std::fs::write(dir.join("s2").join(ARCHIVED), r#"{"archived":true,"at":"2026-02-01T00:00:00.000Z"}"#).unwrap();
        assert_eq!(ids(true), ["s2"]);
        std::fs::write(dir.join("s2.jsonl"), user("2026-02-01T00:00:09Z") + "\n").unwrap();
        assert_eq!(ids(true), [""; 0], "a newer prompt brings it back");

        delete_in(&dir, "s1").unwrap();
        delete_in(&dir, "s2").unwrap();
        assert!(ids(false).is_empty() && !dir.join("s1").exists() && !dir.join("s2").exists());
        assert_eq!(delete_in(&dir, "s1").unwrap_err().kind(), io::ErrorKind::NotFound);
        for bad in ["..", ""] {
            assert_eq!(delete_in(&dir, bad).unwrap_err().kind(), io::ErrorKind::InvalidInput, "does not escape the session folder");
            assert_eq!(archive_in(&dir, bad, true).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn old_archive_is_migrated() {
        let dir = std::env::temp_dir().join(format!("tubruk-old-archive-{}", std::process::id()));
        let old = dir.join(OLD_ARCHIVE);
        std::fs::create_dir_all(old.join("s1/subagents")).unwrap();
        let user = json!({"type": "user", "parentUuid": null, "message": {"content": "hi"}}).to_string();
        std::fs::write(old.join("s1.jsonl"), &user).unwrap();
        std::fs::write(old.join("s2.jsonl"), "old").unwrap();
        std::fs::write(dir.join("s2.jsonl"), "current").unwrap();
        migrate_archive(&dir);
        assert_eq!(list_dirs(std::slice::from_ref(&dir), true).into_iter().map(|s| s.id).collect::<Vec<_>>(), ["s1"]);
        assert!(dir.join("s1/subagents").is_dir() && !old.join("s1").exists());
        assert_eq!(std::fs::read_to_string(dir.join("s2.jsonl")).unwrap(), "current", "nothing is overwritten");
        assert!(old.join("s2.jsonl").is_file());
        std::fs::remove_file(old.join("s2.jsonl")).unwrap();
        migrate_archive(&dir);
        assert!(!old.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parent_of_a_message() {
        let text = jsonl(&[
            json!({"type": "attachment", "uuid": "a1", "parentUuid": null}),
            json!({"type": "user", "uuid": "u1", "parentUuid": "a1", "message": {"content": "hi"}}),
            json!({"type": "user", "uuid": "u0", "parentUuid": null, "message": {"content": "first"}}),
            json!({"type": "assistant", "uuid": "x", "parentUuid": "u1", "message": {"content": "mentions u1"}}),
        ]);
        assert_eq!(parent_in(&text, "u1"), Some(Some("a1".into())));
        assert_eq!(parent_in(&text, "u0"), Some(None), "first message: no parent");
        assert_eq!(parent_in(&text, "nope"), None);
    }

    #[test]
    fn summary_is_read_again_only_when_the_file_changed() {
        let path = std::env::temp_dir().join(format!("tubruk-title-cache-{}.jsonl", std::process::id()));
        let now = SystemTime::now();
        let reads = std::cell::Cell::new(0);
        let get = |stamp, title: Option<&str>| {
            let read = || {
                reads.set(reads.get() + 1);
                Summary { title: title.map(str::to_string), ..Default::default() }
            };
            cached_summary(&path, stamp, read).title
        };
        assert_eq!(get((now, 10), Some("A")).as_deref(), Some("A"));
        assert_eq!(get((now, 10), Some("unread")).as_deref(), Some("A"));
        assert_eq!(get((now, 25), Some("B")).as_deref(), Some("B"), "the file grew");
        // A session without a user message has no title: remembered too, until it gets one.
        assert_eq!(get((now + std::time::Duration::from_secs(1), 25), None), None);
        assert_eq!(get((now + std::time::Duration::from_secs(1), 25), Some("unread")), None);
        assert_eq!(reads.get(), 3);
    }

    #[test]
    fn titles_in_the_order_of_the_cli() {
        let title = |rows: &[Value]| {
            let s = summary(&jsonl(rows), None);
            s.renamed.or(s.title)
        };
        let user = json!({"type": "user", "message": {"content": "first line\nsecond"}});
        let command = json!({"type": "user", "message": {"content": "<command-name>/clear</command-name>"}});
        let mut rows = vec![command.clone()];
        assert_eq!(title(&rows).as_deref(), Some("/clear"), "nothing else was typed");
        assert_eq!(title(&[json!({"type": "user", "message": {"content": "<bash-input>ls -la</bash-input>"}})]).as_deref(), Some("! ls -la"));
        let run = |name: &str, args: &str| json!({"type": "user", "message": {"content": format!("<command-name>/{name}</command-name>\n<command-args>{args}</command-args>")}});
        assert_eq!(title(&[run("model", "opus"), run("clear", "")]).as_deref(), Some("/model"), "the first one, without what was chosen");
        assert_eq!(title(&[run("model", "opus"), run("loop", "5m x"), user.clone()]).as_deref(), Some("/loop 5m x"), "a prompt of its own");
        assert_eq!(title(&[run("my:check", ""), user.clone()]).as_deref(), Some("first line second"));
        assert_eq!(title(&[json!({"type": "user", "message": {"content": "/usr/bin is gone"}}), user.clone()]).as_deref(), Some("/usr/bin is gone"));
        let typed = |text: &str| json!({"type": "user", "message": {"content": text}});
        assert_eq!(title(&[typed("<div>why is this red</div> please")]), None, "looks like a block of the CLI");
        assert_eq!(title(&[json!({"type": "user", "message": {"content": [{"type": "text", "text": "<b>x"}, {"type": "text", "text": "second part"}]}})]).as_deref(), Some("second part"));
        for shown in ["<!-- x --> y", "< 5 apples", "<Foo> comp"] {
            assert_eq!(title(&[typed(shown)]).as_deref(), Some(shown));
        }
        assert_eq!(title(&[typed("look\n<pasted_content id=\"ab12\">\nbody text\n</pasted_content id=\"ab12\">\n")]).as_deref(), Some("lookbody text"));
        rows.push(user);
        assert_eq!(title(&rows).as_deref(), Some("first line second"));
        // From the weakest to the strongest; each wins although a weaker one is written after it.
        for (row, expected) in [
            (json!({"type": "summary", "summary": "S"}), "S"),
            (json!({"type": "last-prompt", "lastPrompt": "L"}), "L"),
            (json!({"type": "ai-title", "aiTitle": "A"}), "A"),
            (json!({"type": "custom-title", "customTitle": "C"}), "C"),
        ] {
            rows.insert(0, row);
            assert_eq!(title(&rows).as_deref(), Some(expected));
        }
        rows.push(json!({"type": "custom-title", "customTitle": "Newer"}));
        assert_eq!(title(&rows).as_deref(), Some("Newer"));
        assert_eq!(one_line(&"é".repeat(300)).unwrap().chars().count(), 201);
    }

    #[test]
    fn only_conversations_of_a_person_are_listed() {
        let listed = |row: Value| {
            let s = summary(&jsonl(&[json!({"type": "mode"}), row]), None);
            s.started && !s.hidden
        };
        let user = |key: &str, value: Value| json!({"type": "user", "parentUuid": null, key: value, "message": {"content": "hi"}});
        for shown in ["cli", "claude-vscode", "tubruk"] {
            assert!(listed(user("entrypoint", json!(shown))));
        }
        for hidden in ["sdk-cli", "sdk-ts", "sdk-py"] {
            assert!(!listed(user("entrypoint", json!(hidden))));
        }
        assert!(!listed(user("sessionKind", json!("daemon"))) && !listed(user("nestedSession", json!(true))));
        assert!(!listed(user("teamName", json!("reviewers"))));
        assert!(!listed(json!({"type": "ai-title", "aiTitle": "No messages"})));
        let typed = |text: &str| json!({"type": "user", "parentUuid": null, "message": {"content": text}});
        assert!(!listed(typed("<command-name>/loop</command-name>\n<command-args>5m x</command-args>")));
        assert!(listed(typed("/loop typed as text")));
        assert!(summary("{\"parentUuid\":null,\"type\":\"user\",\"message\":{\"content\":\"cut o", None).started, "a first message larger than what is read");
    }

    /// Checked against `claude --resume` 2.1.358 with the same files.
    #[test]
    fn listed_like_the_picker() {
        let root = std::env::temp_dir().join(format!("tubruk-picker-{}", std::process::id()));
        let (own, other) = (root.join("own"), root.join("other"));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let write = |dir: &Path, id: &str, minute: u32, more: &[Value]| {
            let message = |kind: &str, second: u32| json!({"type": kind, "parentUuid": null, "timestamp": format!("2026-01-01T00:{minute:02}:{second:02}Z"), "message": {"content": id, "stop_reason": "end_turn"}});
            std::fs::write(dir.join(format!("{id}.jsonl")), jsonl(&[&[message("user", 0), message("assistant", 9)], more].concat())).unwrap();
        };
        let next = |id: &str| json!({"type": "continued-in", "continuedInSessionId": id});
        // Written in this order: the times of the files say the opposite.
        write(&own, "newest", 5, &[]);
        write(&own, "new", 4, &[json!({"type": "queue-operation", "timestamp": "2026-01-01T00:59:00Z"})]);
        write(&own, "continued", 3, &[next("new")]);
        write(&own, "continued-elsewhere", 2, &[next("gone")]);
        write(&own, "used-again", 1, &[next("new"), json!({"type": "user", "parentUuid": null, "message": {"content": "more"}})]);
        write(&other, "added", 3, &[]);
        let ids = |dirs: &[PathBuf]| list_dirs(dirs, false).into_iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids(std::slice::from_ref(&own)), ["newest", "new", "continued-elsewhere", "used-again"]);
        assert_eq!(ids(&[own.clone(), other]), ["newest", "new", "added", "continued-elsewhere", "used-again"]);
        assert_eq!(list_dirs(&[own], false)[0].modified, SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_909));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn long_folder_names_end_in_a_hash() {
        assert_eq!(folder_name(r"D:\my_app é"), "D--my-app--");
        // Made by CLI 2.1.358 for this path.
        let long = format!(r"C:\tmp\sesspick2\{}", (0..8).map(|i| format!("folder-with-a-long-name-{i:02}")).collect::<Vec<_>>().join(r"\"));
        let name = folder_name(&long);
        assert_eq!((name.len(), &name[MAX_FOLDER..]), (207, "-2lyj5l"));
    }

    #[test]
    fn a_path_belongs_to_the_innermost_worktree() {
        let trees = ["C:/repo", "C:/repo/.claude/worktrees/inner", "C:/repo-wt"].map(PathBuf::from);
        let of = |p: &str| worktree_of(Path::new(p), &trees).and_then(|w| trees.iter().position(|t| t == w));
        assert_eq!((of("C:/repo"), of("C:/Repo/sub/gone"), of("C:/repo/.claude/worktrees/inner/src")), (Some(0), Some(0), Some(1)));
        assert_eq!((of("C:/repo-wt"), of("C:/repo-gone"), of("C:/")), (Some(2), None, None));
    }

    /// `x-y` and `x/y` share a transcript folder.
    #[test]
    fn sessions_of_a_namesake_folder_are_left_out() {
        let root = std::env::temp_dir().join(format!("tubruk-namesake-{}", std::process::id()));
        let (nested, flat) = (root.join("x").join("y"), root.join("x-y"));
        std::fs::create_dir_all(&nested).unwrap();
        assert!(!is_namesake(&flat, &nested), "gone, so it may have been moved here");
        std::fs::create_dir_all(&flat).unwrap();
        assert!(is_namesake(&flat, &nested));
        assert!(!is_namesake(&nested, &nested) && !is_namesake(&root, &nested));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn long_transcripts_are_read_at_both_ends() {
        let path = std::env::temp_dir().join(format!("tubruk-title-tail-{}.jsonl", std::process::id()));
        let user = json!({"type": "user", "message": {"content": "first line"}});
        let ai = |t: &str| json!({"type": "ai-title", "aiTitle": t});
        // Multi-byte text, so the tail starts in the middle of a character for some of the lengths.
        let filler = |n: usize| json!({"type": "assistant", "message": {"content": "é".repeat(PART as usize + n)}});
        let read = |rows: &[Value]| {
            std::fs::write(&path, jsonl(rows)).unwrap();
            read_summary(&path).title
        };
        for n in 0..3 {
            assert_eq!(read(&[user.clone(), ai("Old"), filler(n), ai("New")]).as_deref(), Some("New"));
            assert_eq!(read(&[user.clone(), ai("Far"), filler(n)]).as_deref(), Some("Far"));
            assert_eq!(read(&[user.clone(), filler(n)]).as_deref(), Some("first line"));
            // Not the time of the first message when the end holds none: the file's own time is closer.
            std::fs::write(&path, jsonl(&[json!({"type": "user", "timestamp": "2026-01-01T00:00:00Z"}), json!({"type": "attachment", "x": "é".repeat(PART as usize + n)})])).unwrap();
            assert_eq!(read_summary(&path).active, None);
        }
        std::fs::remove_file(&path).ok();
    }

    /// Real transcripts: `SESSIONS=<folder in ~/.claude/projects> cargo test -p claude -- --ignored --nocapture real_sessions`.
    #[test]
    #[ignore = "needs a folder of real transcripts"]
    fn real_sessions() {
        let dir = PathBuf::from(std::env::var("SESSIONS").unwrap());
        let start = std::time::Instant::now();
        let sessions = list_dirs(std::slice::from_ref(&dir), false);
        println!("{} listed in {:?}", sessions.len(), start.elapsed());
        for s in &sessions {
            let text = std::fs::read_to_string(dir.join(format!("{}.jsonl", s.id))).unwrap();
            let start = std::time::Instant::now();
            let conversation = transcript(&text);
            let took = start.elapsed();
            let is_prompt = |e: &&Event| matches!(e, Event::User { .. });
            let (all, shown) = (to_events(rows(&text, false).iter()), &conversation.events);
            let results = |events: &[Event]| events.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count();
            let (prompts, kept) = (all.iter().filter(is_prompt).count(), shown.iter().filter(is_prompt).count());
            if prompts != kept || results(&all) != results(shown) {
                println!("{}: prompts {kept}/{prompts}, results {}/{}, {took:?}", s.id, results(shown), results(&all));
            }
        }
    }

    #[test]
    fn subagent_transcripts_are_found_and_read() {
        let root = std::env::temp_dir().join(format!("tubruk-subagents-{}", std::process::id()));
        let run = root.join("workflows/wf_1");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(root.join("agent-a1.jsonl"), "").unwrap();
        std::fs::write(run.join("agent-a2.jsonl"), "").unwrap();
        assert_eq!(subagent_file(&root, "a1"), Some(root.join("agent-a1.jsonl")));
        assert_eq!(subagent_file(&root, "a2"), Some(run.join("agent-a2.jsonl")));
        assert_eq!(subagent_file(&root, "a3"), None);
        std::fs::write(root.join("wf_1.json"), json!({"taskId": "w1", "workflowProgress": [{"type": "workflow_agent", "agentId": "a2", "label": "scan", "state": "done", "startedAt": 1}]}).to_string()).unwrap();
        assert!(matches!(&workflow_runs(&root)[..], [Event::Task(t)] if t.id == "w1" && t.steps.as_ref().unwrap()[0].id.as_deref() == Some("a2")));
        std::fs::remove_dir_all(&root).unwrap();
        let text = jsonl(&[
            json!({"type": "user", "isSidechain": true, "message": {"content": "the prompt"}}),
            json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {}}]}}),
            json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "done"}]}}),
        ]);
        assert_eq!(transcript(&text).events, vec![], "not part of the main conversation");
        // The prompt is shown by the task itself.
        let expected = [Event::ToolUse { parent: None, id: "t1".into(), name: "Read".into(), input: json!({}) }, Event::TextDelta { parent: None, text: "done".into() }];
        assert_eq!(to_events(rows(&text, true).iter()), expected);
    }

    #[test]
    fn ended_background_tasks_are_known_again() {
        let text = jsonl(&[
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "Async agent launched successfully."}]}]}, "toolUseResult": {"status": "async_launched", "agentId": "a1", "description": "Read"}}),
            json!({"type": "queue-operation", "operation": "enqueue", "content": "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<result>ok</result>\n</task-notification>"}),
        ]);
        let events = transcript(&text).events;
        assert!(matches!(&events[0], Event::ToolResult { content, .. } if content.is_empty()), "{events:?}");
        assert!(matches!(&events[1], Event::Task(t) if t.id == "a1" && t.is_working()));
        assert!(matches!(&events[2], Event::Task(t) if t.report.as_deref() == Some("ok")));
    }

    #[test]
    fn transcript_becomes_events() {
        let text = jsonl(&[
            json!({"type": "user", "uuid": "u1", "message": {"content": "hi"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "", "signature": "s"}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Reading."}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}, "toolUseResult": {"originalFile": "old"}}),
            json!({"type": "assistant", "isSidechain": true, "message": {"content": [{"type": "text", "text": "subagent"}]}}),
            json!({"type": "assistant", "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "## Context Usage"}]}}),
            json!({"type": "ai-title", "aiTitle": "T"}),
        ]);
        let events = transcript(&text).events;
        assert_eq!(
            events,
            vec![
                Event::User { text: "hi".into(), uuid: "u1".into() },
                Event::TextDelta { parent: None, text: "Reading.".into() },
                Event::ToolUse { parent: None, id: "t1".into(), name: "Read".into(), input: json!({"file_path": "a"}) },
                Event::ToolResult { parent: None, tool_use_id: "t1".into(), content: "ok".into(), is_error: false, original: Some("old".into()) },
                Event::TextDelta { parent: None, text: "## Context Usage".into() },
            ]
        );
    }

    #[test]
    fn a_rewound_conversation_shows_only_what_goes_on() {
        let user = |uuid: &str, parent: Value, text: &str| json!({"type": "user", "uuid": uuid, "parentUuid": parent, "permissionMode": "plan", "message": {"content": text}});
        let call = |uuid: &str, parent: &str, id: &str| json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "message": {"id": "m1", "model": "haiku", "content": [{"type": "tool_use", "id": id, "name": "Read", "input": {}}]}});
        let result = |uuid: &str, parent: &str, id: &str| json!({"type": "user", "uuid": uuid, "parentUuid": parent, "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]}});
        let answer = |uuid: &str, parent: &str, model: &str| json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "message": {"id": uuid, "model": model, "content": [{"type": "text", "text": uuid}]}});
        let mut lines = vec![
            user("u0", Value::Null, "before compaction"),
            json!({"type": "system", "subtype": "compact_boundary", "uuid": "c", "parentUuid": null, "logicalParentUuid": "u0"}),
            user("u1", json!("c"), "read two files"),
            // Parallel calls: the result of the first one is on no path to the end.
            call("a1", "u1", "t1"),
            call("a2", "a1", "t2"),
            result("r1", "a1", "t1"),
            result("r2", "a2", "t2"),
            answer("a3", "r2", "haiku"),
            user("u2", json!("a3"), "dropped"),
            answer("a4", "u2", "opus"),
        ];
        let shown = |lines: &[Value]| {
            let c = transcript(&jsonl(lines));
            let prompts: Vec<String> = c.events.iter().filter_map(|e| if let Event::User { text, .. } = e { Some(text.clone()) } else { None }).collect();
            let results = c.events.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count();
            assert_eq!(c.events.last(), Some(&Event::PermissionMode("plan".into())));
            (prompts, results, c.model)
        };
        assert_eq!(shown(&lines), (vec!["before compaction".into(), "read two files".into(), "dropped".into()], 2, Some("opus".into())));
        lines.push(user("u3", json!("a3"), "instead"));
        assert_eq!(shown(&lines), (vec!["before compaction".into(), "read two files".into(), "instead".into()], 2, Some("haiku".into())));
        // Lines missing from the file do not hide what came before them.
        lines.push(user("u4", json!("gone"), "later"));
        assert_eq!(shown(&lines).0.len(), 4);
    }
}
