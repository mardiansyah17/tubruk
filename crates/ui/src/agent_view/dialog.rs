//! Dialogs for slash commands that the VS Code extension shows as a window, not as text in the chat
//! (`/context`, `/usage`, `/cost`, `/status`, `/mcp`, `/memory`, `/skills`). Their content comes from CLI control
//! requests that return structured data; this module only turns it into tables.

use agent_protocol::{Usage, Window as UsageWindow};
use serde_json::Value;

/// Commands opened as a dialog: name, description for the `/` menu, control request subtype.
pub(crate) const DIALOG_COMMANDS: &[(&str, &str, &str)] = &[
    ("context", "Show current context usage", "get_context_usage"),
    ("usage", "Show plan usage limits", "get_usage"),
    ("cost", "Show the total cost and duration of this session", "get_session_cost"),
    ("status", "Show version, model, account and connections", "get_status"),
    ("mcp", "Show MCP servers and their status", "mcp_status"),
    ("memory", "Show memory files (CLAUDE.md)", "get_memory_dialog"),
    ("skills", "Show available skills", "get_skills_dialog"),
];

/// Control request subtype for input text that is exactly a dialog command's `/name`.
pub(crate) fn command_request(text: &str) -> Option<&'static str> {
    let name = text.trim().strip_prefix('/')?;
    DIALOG_COMMANDS.iter().find(|c| c.0 == name).map(|c| c.2)
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Dialog {
    pub title: String,
    /// Small line below the title.
    pub lines: Vec<String>,
    /// Usage bar: (share 0..1, theme color key); the rest is gray.
    pub bar: Vec<(f32, &'static str)>,
    pub tables: Vec<Table>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Table {
    pub title: Option<String>,
    /// Column titles (the title row is hidden if all are empty); no columns = a
    /// label/value table (first column fixed width).
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Row {
    /// Color swatch (theme key) before the first column.
    pub swatch: Option<&'static str>,
    pub cells: Vec<String>,
}

impl Row {
    fn new(cells: impl IntoIterator<Item = String>) -> Self {
        Self { swatch: None, cells: cells.into_iter().collect() }
    }
}

/// Dialog for the response to request `subtype`. `now` = Unix seconds, for the time left until the quota reset.
pub(crate) fn build(subtype: &str, v: &Value, now: i64) -> Dialog {
    match subtype {
        "get_context_usage" => context(v),
        "get_usage" => usage(&claude::usage_from_get_usage(v), now),
        "get_session_cost" => cost(v),
        "get_status" => status(v),
        "mcp_status" => mcp(v),
        "get_memory_dialog" => memory(v),
        "get_skills_dialog" => skills(v),
        _ => Dialog { title: subtype.into(), ..Default::default() },
    }
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Context category colors, in the same order as the extension (prompt orange, tools blue, ...).
fn category_color(id: &str) -> &'static str {
    match id {
        "system_prompt" => "terminal.ansiYellow",
        "system_tools" => "terminal.ansiBlue",
        "memory_files" => "terminal.ansiCyan",
        "skills" => "terminal.ansiMagenta",
        "messages" => "terminal.ansiRed",
        "autocompact_buffer" => "terminal.ansiBrightCyan",
        _ => "terminal.ansiGreen",
    }
}

fn context(v: &Value) -> Dialog {
    let max = v["maxTokens"].as_f64().unwrap_or(0.).max(1.);
    let total = v["totalTokens"].as_f64().unwrap_or(0.);
    // The `deferred` category isn't loaded into the context (tools only loaded when searched for).
    let categories: Vec<&Value> =
        v["categories"].as_array().into_iter().flatten().filter(|c| c["kind"] != "deferred").collect();
    let rows = categories
        .iter()
        .map(|c| {
            let tokens = c["tokens"].as_f64().unwrap_or(0.);
            Row {
                swatch: (c["kind"] != "free").then(|| category_color(c["id"].as_str().unwrap_or_default())),
                cells: vec![str_of(&c["name"]), tokens_label(tokens), format!("{:.1}%", tokens / max * 100.)],
            }
        })
        .collect();
    let bar = categories
        .iter()
        .filter(|c| c["kind"] != "free")
        .map(|c| ((c["tokens"].as_f64().unwrap_or(0.) / max) as f32, category_color(c["id"].as_str().unwrap_or_default())))
        .collect();
    let memory_files: Vec<Row> = v["memoryFiles"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| Row::new([home_relative(&str_of(&f["path"])), tokens_label(f["tokens"].as_f64().unwrap_or(0.))]))
        .collect();
    let mut tables = vec![Table { title: None, columns: vec!["Category".into(), "Tokens".into(), "%".into()], rows }];
    if !memory_files.is_empty() {
        // Columns without titles: right-aligned number layout, no column title row.
        tables.push(Table { title: Some("Memory files".into()), columns: vec![String::new(), String::new()], rows: memory_files });
    }
    Dialog {
        title: "Context usage".into(),
        lines: vec![
            str_of(&v["model"]),
            format!("{} / {} tokens ({:.0}%)", tokens_label(total), tokens_label(max), total / max * 100.),
        ],
        bar,
        tables,
    }
}

fn usage(u: &Usage, now: i64) -> Dialog {
    let row = |label: &str, w: Option<UsageWindow>| {
        w.map(|w| Row::new([label.into(), format!("{:.0}% used · resets {}", w.percent, crate::agent_view::reset_time(w.resets_at, now))]))
    };
    let rows: Vec<Row> = [row("Session (5hr)", u.five_hour), row("Weekly (7 day)", u.seven_day)].into_iter().flatten().collect();
    Dialog {
        title: "Usage".into(),
        lines: if rows.is_empty() { vec!["No plan usage limits for this account.".into()] } else { Vec::new() },
        bar: Vec::new(),
        tables: vec![Table { title: None, columns: Vec::new(), rows }],
    }
}

/// `Estimated cost:        $0.01` per line becomes label/value.
fn cost(v: &Value) -> Dialog {
    let rows = str_of(&v["text"])
        .lines()
        .filter_map(|l| l.split_once(':').map(|(k, val)| Row::new([k.trim().to_string(), val.trim().to_string()])))
        .collect();
    Dialog { title: "Session cost".into(), tables: vec![Table { rows, ..Default::default() }], ..Default::default() }
}

fn status(v: &Value) -> Dialog {
    let tables = v["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| Table {
            title: s["title"].as_str().map(str::to_string),
            columns: Vec::new(),
            rows: s["rows"].as_array().into_iter().flatten().map(|r| Row::new([str_of(&r["label"]), str_of(&r["value"])])).collect(),
        })
        .collect();
    Dialog { title: "Status".into(), tables, ..Default::default() }
}

fn mcp(v: &Value) -> Dialog {
    let rows: Vec<Row> = v["mcpServers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let status = match (str_of(&s["status"]).as_str(), s["tools"].as_array().map(Vec::len)) {
                ("connected", Some(n)) => format!("connected · {n} tools"),
                ("needs-auth", _) => "needs authentication".into(),
                (other, _) => other.to_string(),
            };
            Row::new([str_of(&s["name"]), status])
        })
        .collect();
    Dialog {
        title: "MCP servers".into(),
        lines: if rows.is_empty() { vec!["No MCP servers configured.".into()] } else { Vec::new() },
        tables: vec![Table { rows, ..Default::default() }],
        ..Default::default()
    }
}

fn memory(v: &Value) -> Dialog {
    let files = v["files"].as_array().into_iter().flatten().map(|f| {
        let path = home_relative(&str_of(&f["path"]));
        let path = if f["exists"] == false { format!("{path} (not created)") } else { path };
        Row::new([str_of(&f["label"]), path])
    });
    let auto = v["auto_memory"]["status"].as_str().map(|s| Row::new(["Auto memory".into(), s.to_string()]));
    Dialog { title: "Memory".into(), tables: vec![Table { rows: files.chain(auto).collect(), ..Default::default() }], ..Default::default() }
}

fn skills(v: &Value) -> Dialog {
    let skills = v["skills"].as_array().map(Vec::as_slice).unwrap_or_default();
    // Codex doesn't count tokens per skill: the column is dropped.
    let tokens = skills.iter().any(|s| s["tokens"].is_number());
    let rows: Vec<Row> = skills
        .iter()
        .map(|s| {
            let cells = [str_of(&s["display_name"]), str_of(&s["source"])];
            Row::new(cells.into_iter().chain(tokens.then(|| tokens_label(s["tokens"].as_f64().unwrap_or(0.)))))
        })
        .collect();
    let columns = ["Skill", "Source"].into_iter().chain(tokens.then_some("Tokens")).map(str::to_string).collect();
    Dialog {
        title: "Skills".into(),
        lines: vec![format!("{} skills", rows.len())],
        tables: vec![Table { title: None, columns, rows }],
        ..Default::default()
    }
}

/// `152100` → `152.1k`, `1000000` → `1.0M`.
fn tokens_label(tokens: f64) -> String {
    match tokens {
        t if t >= 1_000_000. => format!("{:.1}M", t / 1_000_000.),
        t if t >= 1_000. => format!("{:.1}k", t / 1_000.),
        t => format!("{t:.0}"),
    }
}

/// Paths under the home folder are written as `~\...`.
fn home_relative(path: &str) -> String {
    match std::env::home_dir().and_then(|h| path.strip_prefix(h.to_string_lossy().as_ref()).map(str::to_string)) {
        Some(rest) => format!("~{rest}"),
        None => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_dialog_commands_open_dialogs() {
        assert_eq!(command_request(" /context "), Some("get_context_usage"));
        assert_eq!(command_request("/context now"), None, "with arguments it's sent to the CLI");
        assert_eq!(command_request("/compact"), None);
        assert_eq!(command_request("context"), None);
    }

    #[test]
    fn context_usage_becomes_table_and_bar() {
        let v = json!({
            "model": "claude-opus-5-5", "totalTokens": 152_100, "maxTokens": 1_000_000,
            "categories": [
                {"id": "system_prompt", "name": "System prompt", "tokens": 3_800, "kind": "used"},
                {"id": "mcp_tools_deferred", "name": "MCP tools (deferred)", "tokens": 4_898, "kind": "deferred"},
                {"id": "messages", "name": "Messages", "tokens": 115_000, "kind": "used"},
                {"id": "free_space", "name": "Free space", "tokens": 814_900, "kind": "free"},
            ],
            "memoryFiles": [{"path": "d:\\proj\\CLAUDE.md", "tokens": 4_500}],
        });
        let d = build("get_context_usage", &v, 0);
        assert_eq!(d.lines, ["claude-opus-5-5", "152.1k / 1.0M tokens (15%)"]);
        let rows = &d.tables[0].rows;
        assert_eq!(rows.len(), 3, "deferred category isn't shown");
        assert_eq!(rows[1].cells, ["Messages", "115.0k", "11.5%"]);
        assert_eq!((rows[0].swatch, rows[2].swatch), (Some("terminal.ansiYellow"), None));
        assert_eq!(d.bar.len(), 2, "free space isn't part of the bar");
        assert_eq!(d.tables[1].rows[0].cells, ["d:\\proj\\CLAUDE.md", "4.5k"]);
    }

    #[test]
    fn other_dialogs() {
        let cost = build("get_session_cost", &json!({"text": "Estimated cost:        $0.0123\nTotal duration (API):  4s"}), 0);
        assert_eq!(cost.tables[0].rows[0].cells, ["Estimated cost", "$0.0123"]);
        let mcp = build(
            "mcp_status",
            &json!({"mcpServers": [{"name": "memory", "status": "connected", "tools": [{}, {}]}, {"name": "notion", "status": "needs-auth"}]}),
            0,
        );
        assert_eq!(mcp.tables[0].rows[0].cells, ["memory", "connected · 2 tools"]);
        assert_eq!(mcp.tables[0].rows[1].cells, ["notion", "needs authentication"]);
        let usage = build("get_usage", &json!({"rate_limits": {"five_hour": {"utilization": 62, "resets_at": "1970-01-01T01:00:00Z"}}}), 0);
        // The hour depends on the machine's time zone; the hour format is tested in `agent_view`.
        assert_eq!(usage.tables[0].rows[0].cells, ["Session (5hr)".to_string(), format!("62% used · resets {}", crate::agent_view::reset_time(3600, 0))]);
        assert_eq!(build("get_usage", &json!({}), 0).lines.len(), 1);
        // Codex skills without token counts: the Tokens column is dropped.
        let skills = build("get_skills_dialog", &json!({"skills": [{"display_name": "review", "source": "user"}]}), 0);
        assert_eq!((skills.tables[0].columns.len(), skills.tables[0].rows[0].cells.clone()), (2, vec!["review".to_string(), "user".to_string()]));
    }
}
