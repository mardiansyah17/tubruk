//! One-shot CLI commands outside the stream-json session: account (`auth logout`), plugins, and
//! settings editing (`edit-permission-rules`, `edit-hook`), same as the VS Code extension.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Result, anyhow};
use serde_json::Value;

/// Run `claude <args>` in `cwd` without a console window, with `stdin` (JSON) if given.
/// The result is the last JSON line on stdout (`Null` if none). A non-zero exit code becomes
/// an error containing the CLI's message. Blocking: call from a background thread.
pub fn run(args: &[&str], stdin: Option<&Value>, cwd: &Path) -> Result<Value> {
    let mut command = platform::background_command("claude");
    command.args(args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| anyhow!("Could not run Claude Code ({e})"))?;
    let mut input = child.stdin.take().expect("stdin is piped");
    if let Some(value) = stdin {
        input.write_all(value.to_string().as_bytes())?;
    }
    drop(input);
    let out = child.wait_with_output()?;
    let json = last_json(&String::from_utf8_lossy(&out.stdout));
    if out.status.success() {
        return Ok(json.unwrap_or(Value::Null));
    }
    let stderr = strip_ansi(&String::from_utf8_lossy(&out.stderr));
    let message = json
        .as_ref()
        .and_then(|j| j["error"].as_str().or(j["message"].as_str()))
        .map(str::to_string)
        .or_else(|| stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_string))
        .map(|m| m.trim_start_matches("Error: ").to_string());
    Err(anyhow!(message.unwrap_or_else(|| format!("claude {} failed ({})", args.join(" "), out.status))))
}

/// Last line of `stdout` that is JSON; `--json` output may be preceded by plain text, and
/// lists like `plugin list --json` are pretty-printed (many lines) with no other text.
fn last_json(stdout: &str) -> Option<Value> {
    serde_json::from_str(stdout.trim()).ok().or_else(|| stdout.lines().rev().find_map(|l| serde_json::from_str(l.trim()).ok()))
}

/// Strip ANSI color codes (`\x1b[31m`).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            chars.by_ref().find(|c| c.is_ascii_alphabetic());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_the_result_line() {
        assert_eq!(last_json("Installing…\n{\"ok\":true}\n"), Some(json!({"ok": true})));
        assert_eq!(last_json("[\n  {\"id\": \"a\"}\n]\n"), Some(json!([{"id": "a"}])), "pretty multi-line JSON");
        assert_eq!(last_json("done\n"), None);
        assert_eq!(strip_ansi("\x1b[31mError: nope\x1b[0m"), "Error: nope");
    }
}
