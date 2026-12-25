//! What the Antigravity CLI keeps about its saved conversations but doesn't offer over ACP (checked with `agy` 1.6.4): title
//! and archive mark are in `annotations/<id>.pbtxt`, a protobuf text file; deleting is a subcommand.
//!
//! The CLI has an HTTP service for this too, but only for commands its own agent runs, and starting its shared server goes on
//! with every interrupted conversation.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// A process that was just stopped still has the conversation's file open for a moment.
const DELETE_WAIT: Duration = Duration::from_secs(8);

fn folder() -> io::Result<PathBuf> {
    let home = std::env::home_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home folder"))?;
    Ok(home.join(".gemini/antigravity-cli"))
}

fn annotations() -> io::Result<PathBuf> {
    Ok(folder()?.join("annotations"))
}

/// Ids of the archived conversations. `session/list` includes them, the CLI's own picker doesn't.
pub fn archived() -> HashSet<String> {
    let files = annotations().and_then(std::fs::read_dir).into_iter().flatten().flatten().map(|f| f.path());
    files.filter(|p| std::fs::read_to_string(p).is_ok_and(|text| is_archived(&text))).filter_map(|p| Some(p.file_stem()?.to_str()?.to_string())).collect()
}

pub fn archive(id: &str, archive: bool) -> io::Result<()> {
    annotate(&annotations()?, id, "archived", &archive.to_string())
}

pub fn rename(id: &str, title: &str) -> io::Result<()> {
    annotate(&annotations()?, id, "title", &quoted(title))
}

/// Delete conversation `id` with the CLI itself; blocks until that is done. No process may have it open.
pub fn delete(program: &str, id: &str) -> Result<(), String> {
    check(id).map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        let out = platform::background_command(program).args(["conversations", "clean", "--yes", id]).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            // The CLI's picker also removes the folder with the transcript and artifacts, this command leaves it.
            let rest = folder().and_then(|f| std::fs::remove_dir_all(f.join("brain").join(id)));
            return rest.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(format!("its transcript could not be removed ({})", e.kind())) });
        }
        // Names the file it could not remove.
        let in_use = String::from_utf8_lossy(&out.stdout).contains(&format!("{id}.db"));
        if !in_use {
            let error = String::from_utf8_lossy(&out.stderr);
            return Err(error.trim().trim_start_matches("Error: ").to_string());
        }
        if started.elapsed() > DELETE_WAIT {
            return Err("it is still open in another window or terminal".into());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// `id` becomes a file name and an argument.
fn check(id: &str) -> io::Result<()> {
    let valid = id.starts_with(|c: char| c.is_ascii_alphanumeric()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if valid { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, "not a conversation id")) }
}

/// Set field `name` of conversation `id`; the others stay as they are.
fn annotate(folder: &Path, id: &str, name: &str, value: &str) -> io::Result<()> {
    check(id)?;
    let file = folder.join(format!("{id}.pbtxt"));
    let text = match std::fs::read_to_string(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        text => text?,
    };
    std::fs::create_dir_all(folder)?;
    platform::write_atomic(&file, with_field(&text, name, value).as_bytes())
}

fn is_archived(text: &str) -> bool {
    fields(text).iter().any(|f| f == "archived:true")
}

fn with_field(text: &str, name: &str, value: &str) -> String {
    let mut fields = fields(text);
    fields.retain(|f| f.split([':', '{']).next() != Some(name));
    fields.push(format!("{name}:{value}"));
    fields.join(" ")
}

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out + "\""
}

/// Top-level fields of a protobuf text message as `name:value`, without the spaces around the colon.
fn fields(text: &str) -> Vec<String> {
    let mut tokens = vec![String::new()];
    let (mut depth, mut quote, mut escaped) = (0usize, None, false);
    for c in text.chars() {
        match (quote, c) {
            (Some(q), _) => {
                if c == q && !escaped {
                    quote = None;
                }
                escaped = !escaped && c == '\\';
            }
            (None, '"' | '\'') => quote = Some(c),
            (None, '{' | '[' | '<') => depth += 1,
            (None, '}' | ']' | '>') => depth = depth.saturating_sub(1),
            (None, ',' | ';') if depth == 0 => continue,
            (None, c) if depth == 0 && c.is_whitespace() => {
                tokens.push(String::new());
                continue;
            }
            _ => {}
        }
        tokens.last_mut().expect("never empty").push(c);
    }
    let mut fields: Vec<String> = Vec::new();
    for token in tokens.into_iter().filter(|t| !t.is_empty()) {
        match fields.last_mut() {
            Some(last) if last.ends_with(':') || token.starts_with([':', '{', '<', '"', '\'']) => last.push_str(&token),
            _ => fields.push(token),
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As written by `agy` 1.6.4.
    const SAVED: &str = r#"title:"Say \"hi\" {é} \\"  archived:false  last_user_view_time:{seconds:1798211121  nanos:909978900}  marked_as_unread:false"#;

    #[test]
    fn one_annotation_changes_and_the_others_stay() {
        assert!(!is_archived(SAVED) && !is_archived(r#"title:"archived:true""#) && is_archived("archived: true"));
        let archived = with_field(SAVED, "archived", "true");
        assert_eq!(archived, r#"title:"Say \"hi\" {é} \\" last_user_view_time:{seconds:1798211121  nanos:909978900} marked_as_unread:false archived:true"#);
        assert!(is_archived(&archived));
        assert_eq!(with_field(r#"title: "a b"  pinned:true"#, "title", &quoted("C:\\x \"y\"\nz")), r#"pinned:true title:"C:\\x \"y\" z""#);
        assert_eq!(with_field("", "archived", "true"), "archived:true");
    }

    #[test]
    fn annotations_are_kept_in_a_file_per_conversation() {
        let folder = std::env::temp_dir().join(format!("tubruk-agy-{}", std::process::id()));
        annotate(&folder, "a-1", "title", "\"T\"").unwrap();
        annotate(&folder, "a-1", "archived", "true").unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("a-1.pbtxt")).unwrap(), "title:\"T\" archived:true");
        for id in ["../a", "", "--all", "a b"] {
            assert!(annotate(&folder, id, "archived", "true").is_err(), "{id}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Against the real CLI, signed in; sends one tiny prompt: `cargo test -p acp -- --ignored live_saved`.
    #[test]
    #[ignore = "needs the Antigravity CLI and uses quota"]
    fn live_saved_conversations() {
        use crate::{Options, Session};
        use agent_protocol::Event;
        use futures::executor::block_on;

        let cwd = std::env::temp_dir();
        let (tx, rx) = std::sync::mpsc::channel();
        let options = Options { cwd: cwd.clone(), effort: Some("low".into()), ..Default::default() };
        let (session, init) = Session::spawn("agy", &["acp"], &options, move |e| drop(tx.send(e))).unwrap();
        block_on(init).unwrap();
        session.send_message("Reply with just: ok", &[], &[]);
        let mut id = String::new();
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(60)) {
            match event {
                Event::Init { session_id, .. } => id = session_id,
                Event::TurnEnd { .. } => break,
                _ => {}
            }
        }
        assert!(session.has_opened(&id));
        drop(session);

        let (client, _init) = Session::spawn("agy", &["acp"], &Options { cwd, detached: true, ..Default::default() }, |_| {}).unwrap();
        let find = || block_on(client.list_sessions(false)).unwrap().into_iter().find(|s| s.id == id);
        rename(&id, "Tubruk \"test\" \u{e9}").unwrap();
        archive(&id, true).unwrap();
        assert_eq!(find().expect("listed, although archived").title, "Tubruk \"test\" \u{e9}");
        assert!(archived().contains(&id));
        archive(&id, false).unwrap();
        assert!(!archived().contains(&id));
        delete("agy", &id).unwrap();
        assert!(find().is_none() && !folder().unwrap().join("brain").join(&id).exists());
        assert!(delete("agy", &id).unwrap_err().contains("not found"));
    }
}
