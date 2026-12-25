//! Session history: transcripts stored by the CLI in `~/.claude/projects/<cwd>/<id>.jsonl` (or
//! under `CLAUDE_CONFIG_DIR`). The format is internal like the protocol, so reading is tolerant:
//! unknown lines are skipped.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use agent_protocol::{Event, SessionInfo};
use serde_json::Value;

use crate::parse;

/// The CLI's config folder: `CLAUDE_CONFIG_DIR`, or `~/.claude`.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| std::env::home_dir().map(|h| h.join(".claude")))
}

/// Transcript folder for project `cwd`: every character other than an ASCII letter/digit becomes `-`.
// ponytail: the CLI shortens folder names for very long paths (>200 characters) with a hash;
// such projects have no history here.
pub fn sessions_dir(cwd: &Path) -> Option<PathBuf> {
    let name: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    Some(config_dir()?.join("projects").join(name))
}

/// Subfolder of archived sessions. The CLI only reads transcripts directly in the project folder, so
/// sessions here don't show up in history or `claude --resume` until restored.
const ARCHIVE: &str = "archived";

/// Sessions of project `cwd`, newest first, at most `limit`. Sessions without user messages are skipped.
pub fn list_sessions(cwd: &Path, limit: usize) -> Vec<SessionInfo> {
    list_in(sessions_dir(cwd), limit)
}

/// Archived sessions of project `cwd` ([`archive_session`]), newest first.
pub fn list_archived_sessions(cwd: &Path, limit: usize) -> Vec<SessionInfo> {
    list_in(sessions_dir(cwd).map(|d| d.join(ARCHIVE)), limit)
}

/// Archive session `id` (`archive`) or restore it from the archive.
pub fn archive_session(cwd: &Path, id: &str, archive: bool) -> io::Result<()> {
    move_session(&project_dir(cwd)?, id, archive)
}

/// Delete the transcript of session `id` (in history or archive) along with its `<id>/` folder.
pub fn delete_session(cwd: &Path, id: &str) -> io::Result<()> {
    delete_in(&project_dir(cwd)?, id)
}

fn project_dir(cwd: &Path) -> io::Result<PathBuf> {
    sessions_dir(cwd).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))
}

/// The id is used as a file name: reject ones that could escape the session folder.
fn check_id(id: &str) -> io::Result<()> {
    match id.is_empty() || id.contains(['/', '\\', '.', ':']) {
        true => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid session id: {id}"))),
        false => Ok(()),
    }
}

/// Move `<id>.jsonl` (and the `<id>/` folder: subagent transcripts, tool results) between `dir` and its archive.
fn move_session(dir: &Path, id: &str, archive: bool) -> io::Result<()> {
    check_id(id)?;
    let archived = dir.join(ARCHIVE);
    let (from, to) = if archive { (dir, archived.as_path()) } else { (archived.as_path(), dir) };
    std::fs::create_dir_all(to)?;
    std::fs::rename(from.join(format!("{id}.jsonl")), to.join(format!("{id}.jsonl")))?;
    if from.join(id).is_dir() {
        std::fs::rename(from.join(id), to.join(id))?;
    }
    Ok(())
}

fn delete_in(dir: &Path, id: &str) -> io::Result<()> {
    check_id(id)?;
    let mut found = false;
    for d in [dir.to_path_buf(), dir.join(ARCHIVE)] {
        let file = d.join(format!("{id}.jsonl"));
        if file.is_file() {
            std::fs::remove_file(file)?;
            found = true;
        }
        if d.join(id).is_dir() {
            std::fs::remove_dir_all(d.join(id))?;
        }
    }
    match found {
        true => Ok(()),
        false => Err(io::Error::new(io::ErrorKind::NotFound, "session transcript not found")),
    }
}

fn list_in(dir: Option<PathBuf>, limit: usize) -> Vec<SessionInfo> {
    let Some(entries) = dir.and_then(|d| std::fs::read_dir(d).ok()) else { return Vec::new() };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .filter_map(|p| {
            let meta = p.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), p))
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .into_iter()
        .filter_map(|(modified, len, path)| {
            let title = cached_title(&path, (modified, len), || title(&std::fs::read_to_string(&path).ok()?))?;
            Some(SessionInfo { id: path.file_stem()?.to_string_lossy().into(), title, modified })
        })
        .take(limit)
        .collect()
}

/// Title of the transcript at `path`, read (`read`) only if the file changed (`stamp`: modification time
/// and size) since it was last asked for: the session lists are reloaded often, and a transcript can be
/// tens of MB.
// ponytail: entries of deleted transcripts stay until the editor closes (a path and a title each).
fn cached_title(path: &Path, stamp: (SystemTime, u64), read: impl FnOnce() -> Option<String>) -> Option<String> {
    type Titles = HashMap<PathBuf, ((SystemTime, u64), Option<String>)>;
    static TITLES: LazyLock<Mutex<Titles>> = LazyLock::new(Default::default);
    let lock = || TITLES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, title)) = lock().get(path).filter(|(s, _)| *s == stamp) {
        return title.clone();
    }
    // Not locked while reading: lists of several projects load at the same time.
    let title = read();
    lock().insert(path.to_path_buf(), (stamp, title.clone()));
    title
}

/// Contents of session `id` as events, ready to display like an ongoing conversation.
pub fn load_session(cwd: &Path, id: &str) -> io::Result<Vec<Event>> {
    let dir = sessions_dir(cwd).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
    let mut events = transcript(&std::fs::read_to_string(dir.join(format!("{id}.jsonl")))?);
    events.extend(workflow_runs(&dir.join(id).join("workflows")));
    Ok(events)
}

/// Agents of the workflows a session ran; the transcript itself does not name them.
fn workflow_runs(dir: &Path) -> Vec<Event> {
    let runs = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
    runs.filter_map(|p| crate::tasks::from_run(&serde_json::from_slice(&std::fs::read(p).ok()?).ok()?)).map(|t| Event::Task(Box::new(t))).collect()
}

/// Conversation of subagent `agent` of session `id` (also while it runs: the CLI appends every step). Workflow
/// agents are one folder deeper. `known` = file size at the last read: `Ok(None)` if nothing was added.
pub fn load_subagent(cwd: &Path, id: &str, agent: &str, known: u64) -> io::Result<Option<(u64, Vec<Event>)>> {
    let dir = sessions_dir(cwd).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
    check_id(id)?;
    check_id(agent)?;
    let path = subagent_file(&dir.join(id).join("subagents"), agent).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "this agent has no transcript"))?;
    if path.metadata()?.len() == known {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)?;
    Ok(Some((text.len() as u64, events(&text, true))))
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
    let dir = sessions_dir(cwd).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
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

/// Session title: the latest title from the CLI (`custom-title`, `ai-title`, `summary`), otherwise
/// the first user message. `None` if the session has no user message yet.
fn title(transcript: &str) -> Option<String> {
    let mut first = None;
    let mut named = None;
    for line in transcript.lines() {
        // Large lines (tool results, snapshots) needn't be parsed to find the title.
        if !(line.contains("\"type\":\"user\"") || line.contains("title\"") || line.contains("\"type\":\"summary\"")) {
            continue;
        }
        let Ok(m) = serde_json::from_str::<Value>(line) else { continue };
        match m["type"].as_str().unwrap_or_default() {
            "custom-title" => named = m["customTitle"].as_str().map(str::to_string).or(named),
            "ai-title" => named = m["aiTitle"].as_str().map(str::to_string).or(named),
            "summary" => named = m["summary"].as_str().map(str::to_string).or(named),
            "user" if first.is_none() => first = user_text(&m),
            _ => {}
        }
    }
    let first = first?;
    Some(named.unwrap_or_else(|| first.lines().next().unwrap_or_default().to_string()))
}

/// Text typed by the user in a `user` line (without CLI/IDE-inserted blocks), or `None`.
pub(crate) fn user_text(m: &Value) -> Option<String> {
    if m["isMeta"] == true || m["isSidechain"] == true || m["isCompactSummary"] == true {
        return None;
    }
    let content = &m["message"]["content"];
    let parts: Vec<&str> = match content {
        Value::String(s) => vec![s.as_str()],
        Value::Array(blocks) => blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect(),
        _ => vec![],
    };
    let text = parts
        .into_iter()
        .filter_map(|t| command_text(t).or_else(|| (!is_injected(t)).then(|| t.to_string())))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Slash commands stored by the CLI as tags (`<command-name>/usage</command-name>
/// <command-message>usage</command-message><command-args>x</command-args>`) become `/usage x`.
fn command_text(text: &str) -> Option<String> {
    let tag = |name: &str| -> Option<&str> {
        let start = text.find(&format!("<{name}>"))? + name.len() + 2;
        let end = start + text[start..].find(&format!("</{name}>"))?;
        Some(text[start..end].trim())
    };
    let name = tag("command-name")?;
    Some(match tag("command-args").unwrap_or_default() {
        "" => name.to_string(),
        args => format!("{name} {args}"),
    })
}

/// A block inserted by the CLI or IDE, not typed by the user: entirely one tag
/// (`<ide_selection>…</ide_selection>`, `<command-name>…`, `<system-reminder>…`).
fn is_injected(text: &str) -> bool {
    let t = text.trim();
    let Some(rest) = t.strip_prefix('<') else { return false };
    let tag = rest.split(['>', ' ']).next().unwrap_or_default();
    !tag.is_empty() && t.ends_with(&format!("</{tag}>"))
}

fn transcript(text: &str) -> Vec<Event> {
    events(text, false)
}

/// Lines of the main conversation, or (`sidechain`) of a subagent's own transcript.
fn events(text: &str, sidechain: bool) -> Vec<Event> {
    let mut events = Vec::new();
    // API request dumps are large and hold nothing to show.
    let lines = text.lines().filter(|l| !l.starts_with("{\"type\":\"api-request"));
    for m in lines.filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        if (m["isSidechain"] == true) != sidechain {
            continue;
        }
        match m["type"].as_str().unwrap_or_default() {
            "user" => {
                let uuid = m["uuid"].as_str().unwrap_or_default().to_string();
                events.extend(user_text(&m).map(|text| Event::User { text, uuid }));
                events.extend(parse(&m));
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
                events.extend(parse(&m));
            }
            // Compact boundaries show again when an old session is opened.
            "system" if m["subtype"] == "compact_boundary" => events.extend(parse(&m)),
            // A background task ended, or an agent handed its report back.
            "queue-operation" if m["operation"] == "enqueue" => {
                let task = m["content"].as_str().and_then(|t| crate::tasks::from_notification(&m, t).or_else(|| crate::tasks::from_message(t)));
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
    use serde_json::json;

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
        let user = json!({"type": "user", "message": {"content": "hi"}}).to_string();
        std::fs::write(dir.join("s1.jsonl"), &user).unwrap();
        std::fs::write(dir.join("s2.jsonl"), &user).unwrap();
        let ids = |d: PathBuf| list_in(Some(d), 10).into_iter().map(|s| s.id).collect::<Vec<_>>();

        move_session(&dir, "s1", true).unwrap();
        assert_eq!(ids(dir.clone()), ["s2"], "archived ones disappear from history");
        assert_eq!(ids(dir.join(ARCHIVE)), ["s1"]);
        assert!(dir.join(ARCHIVE).join("s1/subagents").is_dir(), "session folder moves along");
        move_session(&dir, "s1", false).unwrap();
        assert!(dir.join("s1.jsonl").is_file() && dir.join("s1").is_dir(), "restored from archive");

        move_session(&dir, "s2", true).unwrap();
        delete_in(&dir, "s1").unwrap();
        delete_in(&dir, "s2").unwrap();
        assert!(ids(dir.clone()).is_empty() && ids(dir.join(ARCHIVE)).is_empty() && !dir.join("s1").exists());
        assert_eq!(delete_in(&dir, "s1").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(delete_in(&dir, "..").unwrap_err().kind(), io::ErrorKind::InvalidInput, "does not escape the session folder");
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
    fn title_is_read_again_only_when_the_file_changed() {
        let path = std::env::temp_dir().join(format!("tubruk-title-cache-{}.jsonl", std::process::id()));
        let now = SystemTime::now();
        let reads = std::cell::Cell::new(0);
        let get = |stamp, title: Option<&str>| {
            cached_title(&path, stamp, || {
                reads.set(reads.get() + 1);
                title.map(str::to_string)
            })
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
    fn title_prefers_latest_cli_title() {
        let user = json!({"type": "user", "message": {"content": "first line\nsecond"}});
        assert_eq!(title(&jsonl(std::slice::from_ref(&user))).as_deref(), Some("first line"));
        let titled = jsonl(&[user, json!({"type": "ai-title", "aiTitle": "Old"}), json!({"type": "ai-title", "aiTitle": "New"})]);
        assert_eq!(title(&titled).as_deref(), Some("New"));
        assert_eq!(title(&jsonl(&[json!({"type": "ai-title", "aiTitle": "Empty"})])), None);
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
        assert_eq!(transcript(&text), vec![], "not part of the main conversation");
        // The prompt is shown by the task itself.
        let expected = [Event::ToolUse { parent: None, id: "t1".into(), name: "Read".into(), input: json!({}) }, Event::TextDelta { parent: None, text: "done".into() }];
        assert_eq!(events(&text, true), expected);
    }

    #[test]
    fn ended_background_tasks_are_known_again() {
        let text = jsonl(&[
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "Async agent launched successfully."}]}]}, "toolUseResult": {"status": "async_launched", "agentId": "a1", "description": "Read"}}),
            json!({"type": "queue-operation", "operation": "enqueue", "content": "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<result>ok</result>\n</task-notification>"}),
        ]);
        let events = transcript(&text);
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
        let events = transcript(&text);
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
}
