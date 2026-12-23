//! ACP tool calls → tools the chat tab knows. A call arrives in pieces (`tool_call`, then `tool_call_update`s that
//! replace single fields), while the view takes the complete input once: a call is shown as soon as its input is
//! known, or at the latest when it asks for permission or finishes.
//!
//! `execute` → `Shell`; diffs → `Edit`/`MultiEdit`/`Write`, several files → `Patch` with each file as its child;
//! `read`/`search`/`fetch`/`delete` → `Read`/`Grep`/`WebFetch`/`Delete`; `switch_mode` → `ExitPlanMode`; anything else
//! under its own name. Known from `agy`: a plan is a file written with `RequestFeedback`, `invoke_subagent` → `Agent`, and
//! `ask_question` is shown by the form that comes with it.

use std::collections::HashMap;
use std::path::Path;

use agent_protocol::{Event, PermissionRequest};
use serde_json::{Value, json};

use super::relative;

/// The question tool of `agy`; the question itself arrives as a form (`elicitation/create`).
const ASK: &str = "ask_question";

#[derive(Default)]
pub(super) struct Tools(HashMap<String, Call>);

#[derive(Default)]
struct Call {
    /// All fields received so far.
    fields: Value,
    shown: bool,
    finished: bool,
    /// Children of a `Patch`: id and file content before the edit.
    children: Vec<(String, Option<String>)>,
    original: Option<String>,
    is_shell: bool,
    /// Output already streamed into the card.
    live: String,
}

/// A call as the view shows it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shown {
    pub id: String,
    pub name: String,
    pub input: Value,
}

struct Diff<'a> {
    path: &'a str,
    old: &'a str,
    new: &'a str,
}

fn diffs(call: &Value) -> Vec<Diff<'_>> {
    let content = call["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "diff");
    content.filter_map(|c| Some(Diff { path: c["path"].as_str()?, old: c["oldText"].as_str().unwrap_or_default(), new: c["newText"].as_str().unwrap_or_default() })).collect()
}

/// `Write` for new files, `Edit` otherwise.
fn edit(d: &Diff, cwd: &Path) -> (&'static str, Value) {
    let path = relative(d.path, cwd);
    match d.old.is_empty() {
        true => ("Write", json!({"file_path": path, "content": d.new})),
        false => ("Edit", json!({"file_path": path, "old_string": d.old, "new_string": d.new})),
    }
}

/// File content before `edits`, for the diff tab: the file itself, or once the edit ran the file with it undone.
fn original(edits: &[Diff], cwd: &Path, finished: bool) -> Option<String> {
    let first = edits.first()?;
    let current = std::fs::read_to_string(cwd.join(relative(first.path, cwd))).ok();
    if edits.iter().all(|d| d.old.is_empty()) {
        return if finished { Some(String::new()) } else { Some(current.unwrap_or_default()) };
    }
    let current = current?;
    if !finished {
        return Some(current);
    }
    edits.iter().rev().try_fold(current, |text, d| (!d.new.is_empty() && text.contains(d.new)).then(|| text.replacen(d.new, d.old, 1)))
}

fn text_content(call: &Value) -> String {
    let content = call["content"].as_array().into_iter().flatten();
    content.filter(|c| c["type"] == "content").filter_map(|c| c["content"]["text"].as_str()).collect::<Vec<_>>().join("\n")
}

/// Result text: the content, or the raw output if there is none.
fn output(call: &Value) -> String {
    let text = text_content(call);
    if !text.is_empty() {
        return text;
    }
    let raw = &call["rawOutput"];
    match ["output", "stdout", "text", "result", "error", "message"].iter().find_map(|k| raw[k].as_str()).or(raw.as_str()) {
        Some(text) => text.to_string(),
        None if raw.is_null() || !diffs(call).is_empty() => String::new(),
        None => serde_json::to_string_pretty(raw).unwrap_or_default(),
    }
}

fn input_field<'a>(call: &'a Value, names: &[&str]) -> Option<&'a str> {
    // Agents name their inputs freely (`command`, `CommandLine`): compared without case and underscores.
    let plain = |s: &str| s.replace('_', "").to_lowercase();
    let input = call["rawInput"].as_object()?;
    names.iter().find_map(|n| input.iter().find(|(k, _)| plain(k) == *n).and_then(|(_, v)| v.as_str()))
}

/// The plan in a file `agy` wrote for review; an edit of an earlier plan only carries the changed part, so that one is
/// read from the file.
fn plan(call: &Value) -> Option<String> {
    if call["rawInput"]["ArtifactMetadata"]["RequestFeedback"] != true {
        return None;
    }
    input_field(call, &["content"]).map(str::to_string).or_else(|| std::fs::read_to_string(input_field(call, &["path", "targetfile"])?).ok())
}

/// Server and tool of an MCP call (`agy`: `call_mcp_tool`).
pub(super) fn mcp_call(call: &Value) -> Option<(&str, &str)> {
    let input = &call["rawInput"];
    (call["name"] == "call_mcp_tool").then_some(())?;
    Some((input["ServerName"].as_str()?, input["ToolName"].as_str()?))
}

fn view(id: &str, call: &Value, cwd: &Path) -> Shown {
    let title = call["title"].as_str().unwrap_or_default();
    let path = call["locations"][0]["path"].as_str().or_else(|| input_field(call, &["filepath", "absolutepath", "path", "targetfile", "file"]));
    let path = path.map(|p| relative(p, cwd));
    let edits = diffs(call);
    let (name, input) = match (edits.as_slice(), call["kind"].as_str().unwrap_or_default()) {
        _ if let Some(plan) = plan(call) => ("ExitPlanMode", json!({"plan": plan})),
        _ if call["name"] == "invoke_subagent" && let Some(prompt) = input_field(call, &["prompt"]) => {
            let role = input_field(call, &["role"]).unwrap_or_else(|| prompt.lines().next().unwrap_or_default());
            ("Agent", json!({"description": role, "prompt": prompt, "subagent_type": input_field(call, &["typename"])}))
        }
        _ if let Some((server, tool)) = mcp_call(call) => {
            return Shown { id: id.into(), name: format!("mcp__{server}__{tool}"), input: call["rawInput"]["Arguments"].clone() };
        }
        _ if call["name"] == ASK => {
            let questions = call["rawInput"]["questions"].as_array().into_iter().flatten();
            ("AskUserQuestion", json!({"description": questions.filter_map(|q| q["question"].as_str()).collect::<Vec<_>>().join(" ")}))
        }
        ([one], _) => edit(one, cwd),
        ([first, rest @ ..], _) if rest.iter().all(|d| d.path == first.path) => {
            let list: Vec<Value> = edits.iter().map(|d| json!({"old_string": d.old, "new_string": d.new})).collect();
            ("MultiEdit", json!({"file_path": relative(first.path, cwd), "edits": list}))
        }
        ([_, ..], _) => ("Patch", json!({"description": format!("{} files", edits.len())})),
        ([], "edit") if let (Some(path), Some(content)) = (&path, input_field(call, &["content"])) => ("Write", json!({"file_path": path, "content": content})),
        (_, "execute") => ("Shell", json!({"command": input_field(call, &["command", "commandline", "cmd"]).unwrap_or(title.trim_matches('`'))})),
        (_, "read") if path.is_some() => ("Read", json!({"file_path": path})),
        (_, "delete") if path.is_some() => ("Delete", json!({"file_path": path})),
        (_, "search") => {
            let mut input = json!({"pattern": input_field(call, &["pattern", "query"]).unwrap_or(title)});
            if let Some(path) = path {
                input["path"] = path.into();
            }
            ("Grep", input)
        }
        (_, "fetch") => ("WebFetch", json!({"url": input_field(call, &["url", "query"]).unwrap_or(title)})),
        (_, "switch_mode") => {
            let plan = text_content(call);
            ("ExitPlanMode", json!({"plan": if plan.is_empty() { title.to_string() } else { plan }}))
        }
        (_, kind) => {
            let name = call["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(if kind == "edit" { "Edit file" } else { "Tool" });
            let mut input = json!({"description": title});
            if let Some(path) = path {
                input["file_path"] = path.into();
            }
            return Shown { id: id.into(), name: name.into(), input };
        }
    };
    Shown { id: id.into(), name: name.into(), input }
}

impl Call {
    /// Enough is known to show the call.
    fn complete(&self) -> bool {
        let f = &self.fields;
        let started = f["status"] != "pending" && !f["status"].is_null();
        match f["kind"].as_str() {
            Some("edit") => !diffs(f).is_empty(),
            _ => started || f["rawInput"].as_object().is_some_and(|o| !o.is_empty()),
        }
    }

    fn show(&mut self, id: &str, cwd: &Path, live: bool) -> Vec<Event> {
        let shown = view(id, &self.fields, cwd);
        self.shown = true;
        self.is_shell = shown.name == "Shell";
        let is_patch = shown.name == "Patch";
        let mut events = vec![Event::ToolUse { parent: None, id: id.into(), name: shown.name, input: shown.input }];
        let done = self.fields["status"] == "completed";
        let edits = diffs(&self.fields);
        if is_patch {
            // ponytail: a file with several diffs in one patch becomes one card per diff.
            for (i, d) in edits.iter().enumerate() {
                let (child, (name, input)) = (format!("{id}/{i}"), edit(d, cwd));
                events.push(Event::ToolUse { parent: Some(id.into()), id: child.clone(), name: name.into(), input });
                self.children.push((child, live.then(|| original(std::slice::from_ref(d), cwd, done)).flatten()));
            }
        } else if live {
            // A replayed edit may be long gone from the file: no diff tab for it.
            self.original = original(&edits, cwd, done);
        }
        events
    }

    fn finish(&mut self, id: &str, content: String, is_error: bool) -> Vec<Event> {
        self.finished = true;
        let result = |id: &str, content: String, original: Option<String>, parent: Option<String>| Event::ToolResult { parent, tool_use_id: id.into(), content, is_error, original };
        let children = std::mem::take(&mut self.children);
        let mut events: Vec<Event> = children.into_iter().map(|(child, original)| result(&child, String::new(), original, Some(id.into()))).collect();
        events.push(result(id, content, self.original.take(), None));
        events
    }
}

impl Tools {
    fn merge(&mut self, update: &Value) -> Option<(String, &mut Call)> {
        let id = update["toolCallId"].as_str()?.to_string();
        let call = self.0.entry(id.clone()).or_insert_with(|| Call { fields: json!({}), ..Default::default() });
        for (key, value) in update.as_object()? {
            if !value.is_null() {
                call.fields[key] = value.clone();
            }
        }
        Some((id, call))
    }

    /// `live` = happening now, not replayed.
    pub(super) fn update(&mut self, update: &Value, cwd: &Path, live: bool) -> Vec<Event> {
        let Some((id, call)) = self.merge(update) else { return Vec::new() };
        if call.finished || (live && call.fields["name"] == ASK) {
            return Vec::new();
        }
        let status = call.fields["status"].as_str().unwrap_or_default().to_string();
        let ended = matches!(status.as_str(), "completed" | "failed" | "cancelled");
        let mut events = Vec::new();
        if !call.shown && (ended || call.complete()) {
            events = call.show(&id, cwd, live);
        }
        if ended {
            let mut content = output(&call.fields);
            if content.is_empty() && status == "cancelled" {
                content = "Cancelled".into();
            }
            let result = call.finish(&id, content, status != "completed");
            match plan(&call.fields).filter(|_| live && status == "completed") {
                // `agy` ends its turn and waits for a reply: the card stays open until the user decides.
                Some(plan) => events.push(Event::Permission(PermissionRequest {
                    request_id: format!("plan-{id}"),
                    tool_name: "ExitPlanMode".into(),
                    tool_use_id: id,
                    input: json!({"plan": plan}),
                    description: String::new(),
                    suggestions: Vec::new(),
                })),
                None => events.extend(result),
            }
        } else if call.shown && call.is_shell {
            // Updates carry the whole output; the view appends.
            let text = text_content(&call.fields);
            if let Some(new) = text.strip_prefix(call.live.as_str()).filter(|t| !t.is_empty()) {
                events.push(Event::Other(json!({"type": "tool_output", "id": id, "text": new})));
                call.live = text;
            }
        }
        events
    }

    /// The call asks for permission: shown now, with what is known.
    pub(super) fn ask(&mut self, update: &Value, cwd: &Path) -> (Vec<Event>, Shown) {
        let Some((id, call)) = self.merge(update) else {
            let shown = view("permission", update, cwd);
            return (Vec::new(), shown);
        };
        let events = if call.shown { Vec::new() } else { call.show(&id, cwd, true) };
        (events, view(&id, &call.fields, cwd))
    }

    /// End of the turn: calls the agent left open are closed.
    pub(super) fn finish_all(&mut self, interrupted: bool) -> Vec<Event> {
        let open = self.0.iter_mut().filter(|(_, c)| c.shown && !c.finished);
        let content = if interrupted { "Interrupted" } else { "" };
        let events = open.flat_map(|(id, call)| call.finish(id, content.into(), interrupted)).collect();
        self.0.clear();
        events
    }
}
