//! Tasks next to the main conversation: subagents, background commands, and workflows. The CLI announces
//! them with `task_*` system messages; saved transcripts only hold the tool results and
//! `<task-notification>` texts, so the same updates are read from those too.

use agent_protocol::{Event, TaskKind, TaskState, TaskUpdate, WorkflowStep};
use serde_json::Value;

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|t| !t.trim().is_empty()).map(str::to_string)
}

fn kind(task_type: &Value) -> Option<TaskKind> {
    Some(match task_type.as_str()? {
        "local_agent" => TaskKind::Agent,
        "local_bash" => TaskKind::Shell,
        "local_workflow" => TaskKind::Workflow,
        _ => TaskKind::Other,
    })
}

fn state(status: &str) -> Option<TaskState> {
    match status {
        "running" => Some(TaskState::Working),
        "completed" => Some(TaskState::Finished),
        "failed" => Some(TaskState::Failed),
        "killed" | "stopped" => Some(TaskState::Stopped),
        _ => None,
    }
}

/// ISO time of a message → Unix ms.
fn time(m: &Value, key: &str) -> Option<i64> {
    m[key].as_str().and_then(crate::parse_iso8601).map(|s| s * 1000)
}

fn workflow_steps(progress: &Value) -> Option<Vec<WorkflowStep>> {
    let agents = progress.as_array()?.iter().filter(|p| p["type"] == "workflow_agent");
    Some(
        agents
            .map(|a| WorkflowStep {
                id: text(&a["agentId"]),
                label: text(&a["label"]).unwrap_or_else(|| "agent".into()),
                phase: text(&a["phaseTitle"]).unwrap_or_default(),
                state: match a["state"].as_str() {
                    Some("done") => Some(TaskState::Finished),
                    Some("error" | "failed") => Some(TaskState::Failed),
                    Some("skipped" | "killed" | "stopped") => Some(TaskState::Stopped),
                    // Announced before it gets a slot.
                    _ if a["startedAt"].is_null() => None,
                    _ => Some(TaskState::Working),
                },
                model: text(&a["model"]),
                tokens: a["tokens"].as_u64(),
                tool_uses: a["toolCalls"].as_u64(),
                duration_ms: a["durationMs"].as_u64(),
            })
            .collect(),
    )
}

/// Update from a `task_*` / `background_tasks_changed` system message.
pub(crate) fn system_event(m: &Value) -> Option<Event> {
    let base = |t: &Value| TaskUpdate {
        id: t["task_id"].as_str().unwrap_or_default().to_string(),
        tool_use_id: text(&t["tool_use_id"]),
        parent: text(&t["parent_task_id"]),
        kind: kind(&t["task_type"]),
        agent_type: text(&t["subagent_type"]),
        tokens: t["usage"]["total_tokens"].as_u64(),
        tool_uses: t["usage"]["tool_uses"].as_u64(),
        duration_ms: t["usage"]["duration_ms"].as_u64(),
        steps: workflow_steps(&t["workflow_progress"]),
        ..Default::default()
    };
    if m["subtype"] == "background_tasks_changed" {
        // Ambient tasks belong to the CLI itself, not to the conversation.
        let tasks = m["tasks"].as_array().into_iter().flatten().filter(|t| t["ambient"] != true);
        let running = tasks.map(|t| TaskUpdate { description: text(&t["description"]), background: Some(true), started_at: t["start_time"].as_i64(), ..base(t) });
        return Some(Event::TasksRunning(running.collect()));
    }
    m["task_id"].as_str()?;
    let update = match m["subtype"].as_str()? {
        "task_started" if m["ambient"] == true || m["skip_transcript"] == true => return None,
        "task_started" => TaskUpdate {
            description: text(&m["description"]),
            prompt: text(&m["prompt"]).filter(|_| m["task_type"] == "local_agent"),
            background: m["is_backgrounded"].as_bool().or((m["task_type"] == "local_workflow").then_some(true)),
            state: Some(TaskState::Working),
            started_at: time(m, "written_at"),
            ..base(m)
        },
        // `description` is the current step here, not the task's name.
        "task_progress" => TaskUpdate { activity: text(&m["description"]), ..base(m) },
        "task_updated" => {
            let patch = &m["patch"];
            TaskUpdate {
                state: patch["status"].as_str().and_then(state),
                background: patch["is_backgrounded"].as_bool(),
                ended_at: patch["end_time"].as_i64(),
                error: text(&patch["error"]),
                ..base(m)
            }
        }
        "task_notification" => {
            let state = m["status"].as_str().and_then(state);
            // For an agent the summary is its final answer, for the others a status line.
            let report = m["report_message_uuids"].is_array() || m["summary_is_report"] == true;
            let base = base(m);
            TaskUpdate {
                state,
                report: text(&m["summary"]).filter(|s| report && state == Some(TaskState::Finished) && !handed_back(s)),
                error: text(&m["summary"]).filter(|_| state == Some(TaskState::Failed)),
                output_file: text(&m["output_file"]),
                duration_ms: base.duration_ms.or(m["duration_ms"].as_u64()),
                ..base
            }
        }
        _ => return None,
    };
    Some(Event::Task(Box::new(update)))
}

/// Update from the structured result of the tool that started a task; `at` = time of the message (Unix ms).
/// A launched task gets no state: it works unless something else already said it ended.
pub(crate) fn from_result(m: &Value, structured: &Value, tool_use_id: &str) -> Option<TaskUpdate> {
    let at = time(m, "timestamp");
    let started = |id: &Value, kind: TaskKind| {
        Some(TaskUpdate { id: text(id)?, tool_use_id: Some(tool_use_id.to_string()), kind: Some(kind), background: Some(true), started_at: at, ..Default::default() })
    };
    if structured["agentId"].is_string() {
        let agent = TaskUpdate {
            description: text(&structured["description"]),
            agent_type: text(&structured["agentType"]),
            model: text(&structured["resolvedModel"]),
            prompt: text(&structured["prompt"]),
            ..started(&structured["agentId"], TaskKind::Agent)?
        };
        if structured["status"] != "completed" {
            return Some(agent);
        }
        let duration = structured["totalDurationMs"].as_u64();
        return Some(TaskUpdate {
            state: Some(TaskState::Finished),
            background: None,
            started_at: at.map(|t| t - duration.unwrap_or(0) as i64),
            ended_at: at,
            tokens: structured["totalTokens"].as_u64(),
            tool_uses: structured["totalToolUseCount"].as_u64(),
            duration_ms: duration,
            ..agent
        });
    }
    if structured["backgroundTaskId"].is_string() {
        return Some(TaskUpdate { output_file: text(&structured["backgroundOutputPath"]), ..started(&structured["backgroundTaskId"], TaskKind::Shell)? });
    }
    if structured["taskType"] == "local_workflow" {
        return Some(TaskUpdate { description: text(&structured["summary"]).or(text(&structured["workflowName"])), ..started(&structured["taskId"], TaskKind::Workflow)? });
    }
    None
}

/// Agents of a finished workflow from its saved run (`<session>/workflows/wf_*.json`).
pub(crate) fn from_run(run: &Value) -> Option<TaskUpdate> {
    Some(TaskUpdate { id: text(&run["taskId"])?, steps: Some(workflow_steps(&run["workflowProgress"])?), ..Default::default() })
}

/// Update from a `<task-notification>` text in a transcript.
pub(crate) fn from_notification(m: &Value, text: &str) -> Option<TaskUpdate> {
    let body = text.trim().strip_prefix("<task-notification>")?;
    let tag = |name: &str| -> Option<&str> {
        let start = body.find(&format!("<{name}>"))? + name.len() + 2;
        // The result may itself contain tags: it ends at its last closing tag.
        let end = start + body[start..].rfind(&format!("</{name}>"))?;
        Some(body[start..end].trim())
    };
    let state = tag("status").and_then(state);
    let result = tag("result").map(unescape).filter(|r| !handed_back(r));
    let number = |name: &str| tag(name).and_then(|n| n.parse().ok());
    // Only an agent's result is prose; a workflow returns data.
    let agent = tag("task-id")?.starts_with('a');
    Some(TaskUpdate {
        id: tag("task-id")?.to_string(),
        tool_use_id: tag("tool-use-id").map(str::to_string),
        state,
        ended_at: time(m, "timestamp"),
        report: result.filter(|_| agent && state == Some(TaskState::Finished)),
        error: tag("summary").filter(|_| state == Some(TaskState::Failed)).map(unescape),
        output_file: tag("output-file").map(str::to_string),
        tokens: number("subagent_tokens"),
        tool_uses: number("tool_uses"),
        duration_ms: number("duration_ms"),
        ..Default::default()
    })
}

/// Report an agent handed back as a message (`<agent-message from="id">`); its notification then only points there.
pub(crate) fn from_message(text: &str) -> Option<TaskUpdate> {
    let (id, body) = text.trim().strip_prefix("<agent-message from=\"")?.split_once("\">")?;
    let report = agent_report(body.trim_end().strip_suffix("</agent-message>")?)?;
    Some(TaskUpdate { id: id.to_string(), report: Some(report), ..Default::default() })
}

/// The CLI's note to the model in place of a report that was handed back as a message.
fn handed_back(report: &str) -> bool {
    report.starts_with("This agent's report was delivered to you as a message")
}

/// Newer CLIs escape the texts inside a notification, older ones left them as they were (a bare `<` tells).
fn unescape(text: &str) -> String {
    match text.contains('<') {
        true => text.to_string(),
        false => text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&"),
    }
}

/// The report inside an `Agent` tool result. The CLI wraps it for the model: a frame line, every other line
/// indented by two spaces, notes above the frame. Notes other than the tool list (security warnings) are
/// kept as a quote. `None` = not wrapped.
pub(crate) fn agent_report(result: &str) -> Option<String> {
    let lines: Vec<&str> = result.lines().collect();
    let frame = lines.iter().position(|l| l.starts_with("[Subagent hand-back]"))?;
    let unindent = |lines: &[&str]| lines.iter().map(|l| l.strip_prefix("  ").unwrap_or(l)).collect::<Vec<_>>().join("\n");
    let notes: Vec<String> = unindent(&lines[..frame])
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("<tools-used-before-summary>"))
        .map(|l| format!("> {l}"))
        .collect();
    let report = unindent(&lines[frame + 1..]).trim().to_string();
    Some(if notes.is_empty() { report } else { format!("{}\n\n{report}", notes.join("\n")) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(m: Value) -> TaskUpdate {
        match system_event(&m) {
            Some(Event::Task(t)) => *t,
            other => panic!("not a task: {other:?}"),
        }
    }

    /// Real shapes from CLI 2.1.355 (trimmed): a background agent from start to finish.
    #[test]
    fn agent_life_cycle() {
        let mut t = task(json!({"type": "system", "subtype": "task_started", "task_id": "a1", "tool_use_id": "toolu_1", "description": "Read calc", "subagent_type": "general-purpose",
            "is_backgrounded": true, "parent_task_id": "a0", "task_type": "local_agent", "prompt": "Read it", "written_at": "2026-12-22T15:24:32.845Z"}));
        assert_eq!((t.kind, t.background, t.parent.as_deref(), t.prompt.as_deref()), (Some(TaskKind::Agent), Some(true), Some("a0"), Some("Read it")));
        assert_eq!(t.started_at, crate::parse_iso8601("2026-12-22T15:24:32Z").map(|s| s * 1000));
        t.merge(task(json!({"type": "system", "subtype": "task_progress", "task_id": "a1", "description": "Reading calc.py", "usage": {"total_tokens": 32572, "tool_uses": 1, "duration_ms": 2359}})));
        assert_eq!((t.description.as_deref(), t.activity.as_deref(), t.tokens, t.tool_uses), (Some("Read calc"), Some("Reading calc.py"), Some(32572), Some(1)));
        t.merge(task(json!({"type": "system", "subtype": "task_updated", "task_id": "a1", "patch": {"status": "completed", "end_time": 9}})));
        t.merge(task(json!({"type": "system", "subtype": "task_notification", "task_id": "a1", "status": "completed", "summary": "# Read calc", "report_message_uuids": ["u"]})));
        assert_eq!((t.state, t.ended_at, t.report.as_deref()), (Some(TaskState::Finished), Some(9), Some("# Read calc")));
    }

    #[test]
    fn stopped_and_failed_tasks_have_no_report() {
        let stopped = task(json!({"type": "system", "subtype": "task_notification", "task_id": "b1", "status": "stopped", "summary": "Count lines", "output_file": "C:\\o", "duration_ms": 4028}));
        assert_eq!((stopped.state, stopped.report, stopped.error, stopped.duration_ms), (Some(TaskState::Stopped), None, None, Some(4028)));
        let failed = task(json!({"type": "system", "subtype": "task_notification", "task_id": "b1", "status": "failed", "summary": "exit code 1"}));
        assert_eq!((failed.state, failed.error.as_deref()), (Some(TaskState::Failed), Some("exit code 1")));
        assert_eq!(system_event(&json!({"type": "system", "subtype": "task_started", "task_id": "x", "ambient": true})), None);
    }

    #[test]
    fn workflow_progress_becomes_steps() {
        let t = task(json!({"type": "system", "subtype": "task_progress", "task_id": "w1", "description": "Scan: scan:1", "workflow_progress": [
            {"type": "workflow_phase", "index": 1, "title": "Scan"},
            {"type": "workflow_agent", "label": "scan:1", "phaseTitle": "Scan", "agentId": "a1", "state": "done", "startedAt": 1, "tokens": 28845, "toolCalls": 0, "durationMs": 1757},
            {"type": "workflow_agent", "label": "scan:2", "phaseTitle": "Scan", "agentId": "a2", "state": "start", "startedAt": 1},
            {"type": "workflow_agent", "label": "check", "phaseTitle": "Check", "state": "start"},
        ]}));
        let steps = t.steps.unwrap();
        assert_eq!(steps.iter().map(|s| s.state).collect::<Vec<_>>(), [Some(TaskState::Finished), Some(TaskState::Working), None]);
        assert_eq!((steps[0].phase.as_str(), steps[0].tokens, steps[2].id.as_deref()), ("Scan", Some(28845), None));
    }

    #[test]
    fn results_name_their_task() {
        let m = json!({"timestamp": "2026-12-22T15:24:36.238Z"});
        let done = from_result(&m, &json!({"status": "completed", "agentId": "a1", "agentType": "Explore", "resolvedModel": "claude-haiku-5-5", "prompt": "p", "totalDurationMs": 2000, "totalTokens": 7, "totalToolUseCount": 1}), "t").unwrap();
        assert_eq!((done.state, done.ended_at.unwrap() - done.started_at.unwrap(), done.background), (Some(TaskState::Finished), 2000, None));
        let launched = from_result(&m, &json!({"isAsync": true, "status": "async_launched", "agentId": "a1", "description": "d"}), "t").unwrap();
        assert!(launched.state.is_none() && launched.background == Some(true));
        let shell = from_result(&m, &json!({"stdout": "", "backgroundTaskId": "b1", "backgroundOutputPath": "C:\\o"}), "t").unwrap();
        assert_eq!((shell.kind, shell.output_file.as_deref()), (Some(TaskKind::Shell), Some("C:\\o")));
        let workflow = from_result(&m, &json!({"status": "async_launched", "taskId": "w1", "taskType": "local_workflow", "summary": "Scan"}), "t").unwrap();
        assert_eq!((workflow.kind, workflow.description.as_deref()), (Some(TaskKind::Workflow), Some("Scan")));
        assert_eq!(from_result(&m, &json!({"type": "text"}), "t"), None);
    }

    #[test]
    fn notifications_in_transcripts() {
        let text = "<task-notification>\n<task-id>a7c1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<output-file>C:\\o</output-file>\n<status>completed</status>\n<summary>Agent \"x\" finished</summary>\n<result>uses `<result>` tags</result>\n<usage><subagent_tokens>33697</subagent_tokens><tool_uses>1</tool_uses><duration_ms>3192</duration_ms></usage>\n</task-notification>";
        let t = from_notification(&json!({"timestamp": "2026-12-22T15:24:36.031Z"}), text).unwrap();
        assert_eq!((t.id.as_str(), t.state, t.report.as_deref()), ("a7c1", Some(TaskState::Finished), Some("uses `<result>` tags")));
        assert_eq!((t.tokens, t.tool_uses, t.duration_ms), (Some(33697), Some(1), Some(3192)));
        assert!(t.ended_at.is_some());
        assert_eq!(from_notification(&json!({}), "hi <task-notification>"), None);
    }

    #[test]
    fn notification_results_are_unescaped() {
        let report = |result: &str| from_notification(&json!({}), &format!("<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<result>{result}</result>\n</task-notification>")).unwrap().report;
        assert_eq!(report("f(&amp;Path) -&gt; Vec&lt;T&gt;, &amp;lt;").as_deref(), Some("f(&Path) -> Vec<T>, &lt;"));
        assert_eq!(report("Vec<T> is &amp; here").as_deref(), Some("Vec<T> is &amp; here"), "not escaped by an older CLI");
    }

    #[test]
    fn handed_back_reports_come_from_the_message() {
        let message = "<agent-message from=\"a1\">\n[Subagent hand-back] The report follows:\n  Done.\n  \n  - a\n</agent-message>";
        let mut t = from_message(message).unwrap();
        let note = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<result>This agent's report was delivered to you as a message from \"a1\" (its SubagentHandback call). Read it there; it is not repeated here.\n</result>\n</task-notification>";
        t.merge(from_notification(&json!({}), note).unwrap());
        assert_eq!((t.id.as_str(), t.state, t.report.as_deref()), ("a1", Some(TaskState::Finished), Some("Done.\n\n- a")));
        assert_eq!(from_message("<agent-message from=\"a1\">\nhi\n</agent-message>"), None);
    }

    #[test]
    fn reports_lose_their_wrapper() {
        let raw = "  <tools-used-before-summary>Read</tools-used-before-summary>\n  \n[Subagent hand-back] The text below is the final report. The report follows:\n  # Title\n  \n  - a\n    - b";
        assert_eq!(agent_report(raw).as_deref(), Some("# Title\n\n- a\n  - b"));
        let warned = "  SECURITY WARNING: odd\n[Subagent hand-back] x\n  ok";
        assert_eq!(agent_report(warned).as_deref(), Some("> SECURITY WARNING: odd\n\nok"));
        assert_eq!(agent_report("plain"), None);
    }
}
