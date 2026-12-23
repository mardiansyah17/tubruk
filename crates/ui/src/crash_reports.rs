//! Crash reports for the developers: a panic or native crash becomes a JSON file in `<config>/reports/`, and
//! a separate, healthy process (`tubruk.exe --send-reports` = [`sender_main`]) sends it right away. What
//! couldn't be sent (offline, API down) is retried at the next start.
//!
//! Errors shown to the user while the editor keeps running are reported too ([`record_error`]).
//!
//! The first start of an installation (and of each new version) also sends a [`ping`], to count installations.
//!
//! Always on, without a setting; what is sent is listed in the README. Reports carry no minidump, paths and
//! document text are removed from messages (see [`scrub_message`]).
//!
//! Only builds with the API key (`TUBRUK_REPORT_KEY` at compile time, see `release.sh`) record reports.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};

const API: &str = "https://app-monitor.mardiansyah.tech/api/v1";
const KEY: Option<&str> = option_env!("TUBRUK_REPORT_KEY");
/// Command line flag of the sender process.
const SEND_FLAG: &str = "--send-reports";
/// Unsent reports kept; further crashes aren't recorded until these are gone.
const MAX_PENDING: usize = 20;
/// Different crashes reported per process, so a panic loop doesn't start a sender every time.
const MAX_PER_PROCESS: usize = 5;
/// Same as the two above for [`record_error`]: lower and counted separately, so that errors never take the place
/// of a crash.
const MAX_PENDING_ERRORS: usize = 10;
const MAX_ERRORS_PER_PROCESS: usize = 10;
const MAX_MESSAGE: usize = 1000;
const MAX_BACKTRACE: usize = 30_000;

pub struct Crash<'a> {
    /// `panic`, `native`, or `message` (an error shown to the user).
    pub kind: &'a str,
    /// The process (or its main thread) died, as opposed to a panic on a background thread.
    pub fatal: bool,
    pub message: &'a str,
    pub location: Option<String>,
    pub backtrace: &'a str,
    /// Unix seconds.
    pub secs: u64,
}

fn enabled() -> bool {
    KEY.is_some_and(|k| !k.is_empty())
}

fn dir() -> Option<PathBuf> {
    platform::config_dir().map(|d| d.join("reports"))
}

/// Save `crash` and start the sender. Called while crashing: does as little as possible and never panics.
pub fn record(crash: &Crash) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let key = crash.location.clone().unwrap_or_else(|| crash.message.to_string());
    if save(crash, key, &SEEN, MAX_PER_PROCESS, MAX_PENDING)
        && let Ok(exe) = std::env::current_exe()
    {
        use std::process::Stdio;
        let _ = platform::background_command(&exe.to_string_lossy())
            .arg(SEND_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Report `message`, just shown to the user by the code at `location`, if it is about a failure. Works on its
/// own thread. Not for text written by language servers or extensions: those aren't Tubruk's errors and may
/// quote the user's code.
pub(crate) fn record_error(message: &str, location: &std::panic::Location) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    if !enabled() || !is_failure(message) {
        return;
    }
    let (message, location) = (scrub_names(message), location.to_string());
    std::thread::spawn(move || {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let key = format!("{location} {message}");
        let error = Crash { kind: "message", fatal: false, message: &message, location: Some(location), backtrace: "", secs };
        if save(&error, key, &SEEN, MAX_ERRORS_PER_PROCESS, MAX_PENDING_ERRORS) {
            flush();
        }
    });
}

/// Whether a notification is about something that went wrong, not a hint like "No references found".
/// ponytail: by wording; pass a severity to `show_message` if this misses or catches too much.
fn is_failure(message: &str) -> bool {
    let message = message.to_lowercase();
    ["failed", "could not", "error:", "fatal:", " stopped;"].iter().any(|w| message.contains(w))
}

/// Write the report unless `key` was already reported by this process or a limit is reached.
fn save(crash: &Crash, key: String, seen: &Mutex<Vec<String>>, max: usize, max_pending: usize) -> bool {
    if !enabled() {
        return false;
    }
    let Some(dir) = dir() else { return false };
    // `try_lock`: a crash in here must not wait for itself.
    let Ok(mut seen) = seen.try_lock() else { return false };
    if seen.len() >= max || seen.contains(&key) {
        return false;
    }
    seen.push(key);
    write_report(&dir, crash, max_pending).is_ok()
}

fn write_report(dir: &Path, crash: &Crash, max_pending: usize) -> std::io::Result<()> {
    if pending(dir).len() >= max_pending {
        return Err(std::io::Error::other("too many unsent reports"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let report = json!({
        "id": id,
        "type": if crash.fatal { "crash" } else { "error" },
        "version": env!("CARGO_PKG_VERSION"),
        "message": scrub_message(crash.message),
        "location": crash.location.as_deref().map(scrub_users),
        "backtrace": truncate(&scrub_users(crash.backtrace), MAX_BACKTRACE),
        "occurred_at": crash.secs,
        "context": { "kind": crash.kind, "arch": std::env::consts::ARCH },
    });
    std::fs::create_dir_all(dir)?;
    platform::write_atomic(&dir.join(format!("{id}.json")), report.to_string().as_bytes())
}

/// Unsent report files.
fn pending(dir: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    files.filter(|p| p.extension().is_some_and(|e| e == "json") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))).collect()
}

/// Random id of this installation, to count installations and to tell one user crashing ten times from ten users.
fn install_id(dir: &Path) -> std::io::Result<String> {
    let path = dir.join("install_id");
    if let Ok(id) = std::fs::read_to_string(&path)
        && uuid::Uuid::parse_str(id.trim()).is_ok()
    {
        return Ok(id.trim().to_string());
    }
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::create_dir_all(dir)?;
    platform::write_atomic(&path, id.as_bytes())?;
    Ok(id)
}

/// Add what is too much work while crashing (OS version, install id), so the files hold exactly what is
/// sent. Unreadable reports are deleted.
fn complete(dir: &Path) -> Vec<(PathBuf, Value)> {
    let mut reports = Vec::new();
    for path in pending(dir) {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Some(mut report) = serde_json::from_str::<Value>(&text).ok().filter(Value::is_object) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if report["os"].is_null() {
            let Ok(id) = install_id(dir) else { continue };
            report["install_id"] = id.into();
            report["os"] = platform::os_description().into();
            let _ = platform::write_atomic(&path, format!("{report:#}").as_bytes());
        }
        reports.push((path, report));
    }
    reports
}

/// Whether the API is done with a report: accepted, or refused in a way that retrying won't change.
/// A wrong key, a timeout, or a rate limit can be over by the next start.
fn settled(status: u16) -> bool {
    matches!(status, 200..=299 | 400..=499) && !matches!(status, 401 | 403 | 404 | 408 | 429)
}

/// POST `body` to `endpoint` of the API and return the status.
fn post(endpoint: &str, body: &Value) -> std::io::Result<u16> {
    let headers = [("X-App-Key", KEY.unwrap_or_default()), ("Content-Type", "application/json"), ("Accept", "application/json")];
    platform::http_request("POST", &format!("{API}/{endpoint}"), &headers, Some(&body.to_string())).map(|(status, _)| status)
}

/// Tell the API about this installation, once per version: `pinged` holds the last version it accepted. A failed
/// ping is retried at the next start.
fn ping(dir: &Path, send: impl FnOnce(&Value) -> std::io::Result<u16>) {
    let (marker, version) = (dir.join("pinged"), env!("CARGO_PKG_VERSION"));
    if std::fs::read_to_string(&marker).is_ok_and(|v| v.trim() == version) {
        return;
    }
    let Ok(id) = install_id(dir) else { return };
    let body = json!({ "install_id": id, "version": version, "os": platform::os_description() });
    if send(&body).is_ok_and(|status| (200..300).contains(&status)) {
        let _ = platform::write_atomic(&marker, version.as_bytes());
    }
}

/// Send all unsent reports. Blocks on the network. Sending a report twice is harmless: the API ignores
/// ids it already has.
fn send_pending(dir: &Path) {
    for (path, report) in complete(dir) {
        match post("reports", &report) {
            Ok(status) if settled(status) => {
                let _ = std::fs::remove_file(path);
            }
            // Offline or the API is down: the others would fail too.
            _ => return,
        }
    }
}

/// Send unsent reports. Blocks on the network.
fn flush() {
    if let (true, Some(dir)) = (enabled(), dir()) {
        send_pending(&dir);
    }
}

/// At startup of the editor, on its own thread: ping, then the reports the sender couldn't deliver.
pub fn start() {
    if let (true, Some(dir)) = (enabled(), dir()) {
        std::thread::spawn(move || {
            ping(&dir, |body| post("ping", body));
            send_pending(&dir);
        });
    }
}

/// `tubruk.exe --send-reports`: [`flush`], then exit with the returned code. `None` when the process wasn't
/// started for that.
pub fn sender_main() -> Option<i32> {
    if std::env::args().nth(1).as_deref() != Some(SEND_FLAG) {
        return None;
    }
    flush();
    Some(0)
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

/// Panic message without document text and file paths: string slicing panics quote the string (often a line of
/// the user's code), and paths carry user and project names.
fn scrub_message(message: &str) -> String {
    let mut end = message.len();
    for quote in [" of `", "slicing `", "string `"] {
        if let Some(i) = message.find(quote) {
            end = end.min(i + quote.len() - 1);
        }
    }
    let mut out = scrub_paths(&message[..end]);
    if end < message.len() {
        out += "<text>";
    }
    truncate(&out, MAX_MESSAGE)
}

/// Error text without the names it mentions: quoted parts, URLs, and words with a slash (relative paths, branches).
fn scrub_names(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(i) = rest.find(['"', '\'', '`']) {
        let quote = &rest[i..i + 1];
        let before = rest[..i].chars().next_back().or(out.chars().next_back());
        out += &rest[..i + 1];
        rest = &rest[i + 1..];
        // An apostrophe ("server's") doesn't open a quote.
        if !before.is_some_and(char::is_alphanumeric)
            && let Some(end) = rest.find(quote)
        {
            out += "<name>";
            out += quote;
            rest = &rest[end + 1..];
        }
    }
    out += rest;
    let word = |w: &str| match w.trim_end_matches([':', ',', '.', ')', ';']) {
        w if w.contains("://") => Some("<url>"),
        w if w.contains(['/', '\\']) => Some("<path>"),
        _ => None,
    };
    // Whole paths first: they may contain spaces.
    let out = scrub_paths(&out);
    out.split(' ').map(|w| word(w).unwrap_or(w)).collect::<Vec<_>>().join(" ")
}

/// Absolute paths (`C:\...`, `/...`) replaced by `<path>`, up to a quote, line end, or `: `.
fn scrub_paths(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\n');
    let sep = |c: char| c == '/' || c == '\\';
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let starts_word = i == 0 || !(chars[i - 1].is_alphanumeric() || sep(chars[i - 1]) || chars[i - 1] == ':');
        let drive = at(i).is_ascii_alphabetic() && at(i + 1) == ':' && sep(at(i + 2));
        let rooted = sep(at(i)) && (at(i + 1).is_alphanumeric() || sep(at(i + 1)) && at(i + 2).is_alphanumeric());
        if !starts_word || !(drive || rooted) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        out += "<path>";
        i += if drive { 3 } else { 1 };
        while i < chars.len() && !matches!(at(i), '"' | '\'' | '`' | '\n' | '<' | '>' | '|') && !(at(i) == ':' && at(i + 1).is_whitespace()) {
            i += 1;
        }
    }
    out
}

/// The user name in home folders (`C:\Users\name\`, `/Users/name/`, `/home/name/`) replaced by `<user>`.
/// Source paths in backtraces and locations stay readable.
fn scrub_users(text: &str) -> String {
    let sep = |c: char| c == '/' || c == '\\';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((i, dir)) = ["Users", "home"].iter().filter_map(|d| rest.find(d).map(|i| (i, *d))).min() {
        let name = &rest[i + dir.len()..];
        let start = name.len() - name.trim_start_matches(sep).len();
        out += &rest[..i + dir.len() + start];
        rest = &name[start..];
        if start > 0 && out[..out.len() - dir.len() - start].ends_with(sep) {
            out += "<user>";
            rest = &rest[rest.find(|c| sep(c) || matches!(c, '"' | '\'' | '\n')).unwrap_or(rest.len())..];
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crash(message: &str) -> Crash<'_> {
        Crash { kind: "panic", fatal: true, message, location: Some(r"C:\Users\budi s\.cargo\a.rs:1:2".into()), backtrace: "0: main\n  at /home/budi/a.rs", secs: 7 }
    }

    #[test]
    fn messages_lose_paths_and_document_text() {
        assert_eq!(scrub_message("index out of bounds: the len is 3 but the index is 5"), "index out of bounds: the len is 3 but the index is 5");
        assert_eq!(scrub_message("called `Option::unwrap()` on a `None` value"), "called `Option::unwrap()` on a `None` value");
        assert_eq!(scrub_message("byte index 2 is out of bounds of `let password = 1;`"), "byte index 2 is out of bounds of <text>");
        assert_eq!(scrub_message("begin <= end (4 <= 2) when slicing `secret`"), "begin <= end (4 <= 2) when slicing <text>");
        assert_eq!(scrub_message(r#"open "D:\\klien x\\a.rs": denied"#), r#"open "<path>": denied"#);
        assert_eq!(scrub_message("read /srv/secret/a.rs: denied, and/or 3 / 4"), "read <path>: denied, and/or 3 / 4");
        assert_eq!(scrub_message(&"é".repeat(MAX_MESSAGE + 5)).chars().count(), MAX_MESSAGE + 1);
    }

    #[test]
    fn only_failures_are_reported_as_errors() {
        for text in ["Rename failed: x", "Could not delete the session: x", "Git: fatal: nope", "Language server a stopped; restart it"] {
            assert!(is_failure(text), "{text}");
        }
        for text in ["No references found", "This symbol cannot be renamed", "Git: authentication was cancelled", "Building a…"] {
            assert!(!is_failure(text), "{text}");
        }
    }

    #[test]
    fn errors_lose_the_names_they_mention() {
        assert_eq!(scrub_names(r"Failed to save D:\klien x\a.rs: Access is denied. (os error 5)"), "Failed to save <path>: Access is denied. (os error 5)");
        assert_eq!(scrub_names("Could not apply the language server's edit: no 'secret'"), "Could not apply the language server's edit: no '<name>'");
        assert_eq!(scrub_names("Git: fatal: unable to access 'https://tok@host/x.git/': failed"), "Git: fatal: unable to access '<name>': failed");
        assert_eq!(scrub_names("fetch https://tok@host/x.git failed on feat/klien"), "fetch <url> failed on <path>");
    }

    #[test]
    fn user_names_are_removed_from_source_paths() {
        assert_eq!(scrub_users(r"C:\Users\budi s\x.rs and C:\\Users\\ani\\y.rs"), r"C:\Users\<user>\x.rs and C:\\Users\\<user>\\y.rs");
        assert_eq!(scrub_users("/home/budi/x.rs /Users/ani"), "/home/<user>/x.rs /Users/<user>");
        assert_eq!(scrub_users(r"crates\ui\src\home.rs Users"), r"crates\ui\src\home.rs Users");
    }

    #[test]
    fn reports_are_written_and_completed() {
        let dir = std::env::temp_dir().join(format!("tubruk-reports-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_report(&dir, &crash("boom"), MAX_PENDING).unwrap();
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        let reports = complete(&dir);
        assert_eq!(reports.len(), 1, "the unreadable one is dropped");
        let report = &reports[0].1;
        // All fields the API requires.
        for key in ["id", "install_id", "type", "version", "os", "message"] {
            assert!(report[key].as_str().is_some_and(|s| !s.is_empty()), "{key}");
        }
        assert_eq!((&report["type"], &report["occurred_at"]), (&json!("crash"), &json!(7)));
        assert!(!report.to_string().contains("budi"), "{report}");
        assert_eq!(&complete(&dir)[0].1, report, "completing again changes nothing");

        write_report(&dir, &crash("again"), MAX_PENDING).unwrap();
        assert!(complete(&dir).iter().all(|(_, r)| r["install_id"] == report["install_id"]));
        while pending(&dir).len() < MAX_PENDING {
            write_report(&dir, &crash("more"), MAX_PENDING).unwrap();
        }
        assert!(write_report(&dir, &crash("full"), MAX_PENDING).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pings_once_per_version_and_retries_failures() {
        let dir = std::env::temp_dir().join(format!("tubruk-ping-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ids = std::cell::RefCell::new(Vec::new());
        let run = |status: u16| {
            ping(&dir, |body| {
                ids.borrow_mut().push(body["install_id"].clone());
                Ok(status)
            })
        };
        run(500);
        run(200);
        run(200);
        assert_eq!(ids.borrow().len(), 2, "retried after the failure, then not again");
        std::fs::write(dir.join("pinged"), "0.0.1").unwrap();
        run(200);
        assert_eq!(ids.borrow().len(), 3, "again after an update");
        assert!(ids.borrow().iter().all(|id| id == &ids.borrow()[0] && id.is_string()), "same installation");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_temporary_failures_are_retried() {
        assert!([200, 201, 409, 413, 422].into_iter().all(settled));
        assert!(![0, 302, 401, 404, 429, 500, 503].into_iter().any(settled));
    }
}
