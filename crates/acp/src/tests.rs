use super::*;
use futures::executor::block_on;

type Rx = mpsc::Receiver<Option<Value>>;
type Events = Arc<Mutex<Vec<Event>>>;

/// Session without a process: outgoing messages are collected in the receiver.
fn start(options: Options) -> (Session, Rx, Events, BoxFuture<'static, Result<Value>>) {
    let (tx, rx) = mpsc::channel();
    let events = Events::default();
    let sink = events.clone();
    let options = Options { cwd: PathBuf::from("D:/proj"), ..options };
    let shared = Shared::new(tx, &options, Box::new(move |e| sink.lock().unwrap().push(e)));
    let init = shared.initialize(options.resume.clone(), options.detached);
    (Session { shared, child: None, tools: None }, rx, events, init)
}

fn sent(rx: &Rx) -> Vec<Value> {
    rx.try_iter().flatten().collect()
}

fn take(events: &Events) -> Vec<Event> {
    std::mem::take(&mut *events.lock().unwrap())
}

/// The only message sent since the last look, which must be `method`.
fn expect(rx: &Rx, method: &str) -> Value {
    let all = sent(rx);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0]["method"], method);
    all[0].clone()
}

fn answer(s: &Session, request: &Value, result: Value) {
    s.shared.handle(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
}

fn fail(s: &Session, request: &Value, code: i64) {
    s.shared.handle(json!({"jsonrpc": "2.0", "id": request["id"], "error": {"code": code, "message": "nope"}}));
}

fn update(s: &Session, update: Value) {
    s.shared.handle(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": update}}));
}

fn config(model: &str, mode: &str) -> Value {
    json!([
        {"id": "m", "category": "model", "currentValue": model, "options": [{"group": "g", "name": "G", "options": [{"value": "neon", "name": "Neon"}, {"value": "helium", "name": "Helium"}]}]},
        {"id": "t", "category": "thought_level", "currentValue": "low", "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
        {"id": "mode", "category": "mode", "currentValue": mode, "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]},
    ])
}

/// Session `s1`, open and idle.
fn open() -> (Session, Rx, Events) {
    let (s, rx, events, init) = start(Options::default());
    answer(&s, &expect(&rx, "initialize"), json!({"agentCapabilities": {}, "agentInfo": {"name": "agy", "version": "1"}}));
    answer(&s, &expect(&rx, "session/new"), json!({"sessionId": "s1", "configOptions": config("neon", "default")}));
    assert_eq!(block_on(init).unwrap()["account"]["email"], "agy 1");
    take(&events);
    (s, rx, events)
}

#[test]
fn chosen_options_are_applied_before_the_first_prompt() {
    let (s, rx, events, init) = start(Options { model: Some("helium".into()), effort: Some("gone".into()), mode: Some("plan".into()), ..Default::default() });
    let initialize = expect(&rx, "initialize");
    assert_eq!(initialize["params"]["protocolVersion"], 1);
    s.send_message("hi", &["<ide_opened_file>a</ide_opened_file>".into()], &[]);
    answer(&s, &initialize, json!({}));
    let new = expect(&rx, "session/new");
    assert_eq!(new["params"], json!({"cwd": "D:/proj", "mcpServers": []}));
    answer(&s, &new, json!({"sessionId": "s1", "configOptions": config("neon", "default")}));
    let model = expect(&rx, "session/set_config_option");
    assert_eq!(model["params"], json!({"sessionId": "s1", "configId": "m", "value": "helium"}));
    answer(&s, &model, json!({"configOptions": config("helium", "default")}));
    let mode = expect(&rx, "session/set_config_option");
    assert_eq!(mode["params"]["value"], "plan", "a thinking level that is not offered is skipped");
    answer(&s, &mode, json!({"configOptions": config("helium", "plan")}));
    let prompt = expect(&rx, "session/prompt");
    assert_eq!(prompt["params"]["prompt"][0]["text"], "hi", "the message sent before the session was ready");
    assert_eq!(prompt["params"]["prompt"][1]["text"], "<ide_opened_file>a</ide_opened_file>");
    assert!(take(&events).contains(&Event::Init { session_id: "s1".into(), model: "helium".into(), permission_mode: "plan".into() }));
    let init = block_on(init).unwrap();
    let models = agent_protocol::ModelInfo::list(&init);
    assert_eq!((models.len(), models[1].display_name.as_str()), (2, "Helium"));
    assert_eq!(models[0].effort_levels, ["low", "high"]);
}

#[test]
fn agents_without_config_options_use_modes_and_models() {
    let (s, rx, _, _init) = start(Options { mode: Some("yolo".into()), ..Default::default() });
    answer(&s, &expect(&rx, "initialize"), json!({}));
    let modes = json!({"currentModeId": "default", "availableModes": [{"id": "default", "name": "D"}, {"id": "yolo", "name": "Y"}]});
    answer(&s, &expect(&rx, "session/new"), json!({"sessionId": "s1", "modes": modes, "models": {"currentModelId": "a", "availableModels": [{"modelId": "a", "name": "A"}]}}));
    let mode = expect(&rx, "session/set_mode");
    assert_eq!(mode["params"], json!({"sessionId": "s1", "modeId": "yolo"}));
    answer(&s, &mode, json!({}));
    assert_eq!(s.shared.state.lock().unwrap().current("mode").as_deref(), Some("yolo"));
    drop(s.set_model("b"));
    assert_eq!(expect(&rx, "session/set_model")["params"]["modelId"], "b");
}

#[test]
fn missing_login_is_told_and_signing_in_opens_the_session() {
    let (s, rx, events, init) = start(Options::default());
    let methods = json!([{"id": "terminal-login", "type": "terminal"}, {"id": "gemini-api-key"}, {"id": "oauth-personal"}]);
    answer(&s, &expect(&rx, "initialize"), json!({"authMethods": methods}));
    fail(&s, &expect(&rx, "session/new"), AUTH_REQUIRED);
    assert!(block_on(init).unwrap()["account"].is_null(), "starts without an account instead of failing");
    s.send_message("hi", &[], &[]);
    assert!(matches!(&take(&events)[..], [Event::TurnEnd { is_error: true, text, .. }] if text == SIGN_IN));

    let login = std::thread::scope(|scope| {
        let login = scope.spawn(|| block_on(s.login()));
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let auth = next();
        assert_eq!((&auth["method"], &auth["params"]["methodId"]), (&json!("authenticate"), &json!("oauth-personal")));
        answer(&s, &auth, json!({}));
        answer(&s, &next(), json!({"sessionId": "s1"}));
        login.join().unwrap()
    });
    login.unwrap();
    assert!(take(&events).iter().any(|e| matches!(e, Event::Other(v) if v["type"] == "account" && v["email"].is_string())));
    s.send_message("hi", &[], &[]);
    expect(&rx, "session/prompt");
}

#[test]
fn a_session_that_fails_to_open_does_not_swallow_messages() {
    let (s, rx, events, init) = start(Options { resume: Some("gone".into()), ..Default::default() });
    answer(&s, &expect(&rx, "initialize"), json!({}));
    fail(&s, &expect(&rx, "session/load"), -32002);
    assert!(block_on(init).is_err());
    take(&events);
    s.send_message("hi", &[], &[]);
    assert!(matches!(&take(&events)[..], [Event::TurnEnd { is_error: true, .. }]));
}

#[test]
fn a_steered_message_keeps_the_turn_running() {
    let (s, rx, events) = open();
    s.send_message("one", &[], &[]);
    let first = expect(&rx, "session/prompt");
    s.send_message("two", &[], &[]);
    let second = expect(&rx, "session/prompt");
    take(&events);
    answer(&s, &second, json!({"stopReason": "end_turn"}));
    assert_eq!(take(&events), []);
    answer(&s, &first, json!({"stopReason": "end_turn"}));
    assert!(matches!(&take(&events)[..], [Event::TurnEnd { is_error: false, .. }, Event::Init { .. }]));
    s.send_message("three", &[], &[]);
    let third = expect(&rx, "session/prompt");
    take(&events);
    answer(&s, &third, json!({"stopReason": "refusal"}));
    assert!(matches!(&take(&events)[0], Event::TurnEnd { is_error: true, .. }));
}

#[test]
fn switching_sessions_drops_the_old_turn() {
    let (s, rx, events) = open();
    s.send_message("one", &[], &[]);
    let old = expect(&rx, "session/prompt");
    drop(s.open_session(None));
    let messages = sent(&rx);
    assert_eq!(messages.iter().map(|m| m["method"].as_str().unwrap()).collect::<Vec<_>>(), ["session/cancel", "session/new"]);
    answer(&s, &messages[1], json!({"sessionId": "s2"}));
    take(&events);
    answer(&s, &old, json!({"stopReason": "cancelled"}));
    update(&s, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "late"}}));
    assert_eq!(take(&events), [], "answers and updates of s1");
}

#[test]
fn a_loaded_session_replays_its_conversation() {
    let (s, rx, events, _init) = start(Options { resume: Some("s1".into()), ..Default::default() });
    answer(&s, &expect(&rx, "initialize"), json!({}));
    let load = expect(&rx, "session/load");
    let chunk = |kind: &str, id: &str, text: &str| json!({"sessionUpdate": kind, "messageId": id, "content": {"type": "text", "text": text}});
    update(&s, chunk("user_message_chunk", "u1", "fix "));
    update(&s, chunk("user_message_chunk", "u1", "it<ide_opened_file>x</ide_opened_file>"));
    update(&s, chunk("agent_message_chunk", "a1", "Do"));
    update(&s, chunk("agent_message_chunk", "a1", "ne"));
    update(&s, chunk("agent_message_chunk", "a2", "Next"));
    update(&s, chunk("user_message_chunk", "u2", "thanks"));
    answer(&s, &load, json!({}));
    let text = |t: &str| Event::TextDelta { parent: None, text: t.into() };
    let user = |t: &str| Event::User { text: t.into(), uuid: String::new() };
    let events = take(&events);
    assert_eq!(events[..6], [user("fix it"), text("Do"), text("ne"), text("\n\nNext"), user("thanks"), Event::Other(json!({"type": "history_loaded"}))]);
}

#[test]
fn shell_calls_wait_for_their_command_and_stream_output() {
    let (s, _rx, events) = open();
    update(&s, json!({"sessionUpdate": "tool_call", "toolCallId": "c", "title": "Run", "kind": "execute", "status": "pending"}));
    assert_eq!(take(&events), [], "the command is not known yet");
    let output = |status: &str, text: &str| json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": status, "rawInput": {"CommandLine": "ls"}, "content": [{"type": "content", "content": {"type": "text", "text": text}}]});
    update(&s, output("in_progress", "a\n"));
    update(&s, output("in_progress", "a\nb\n"));
    update(&s, output("completed", "a\nb\n"));
    let live = |t: &str| Event::Other(json!({"type": "tool_output", "id": "c", "text": t}));
    assert_eq!(take(&events), [
        Event::ToolUse { parent: None, id: "c".into(), name: "Shell".into(), input: json!({"command": "ls"}) },
        live("a\n"),
        live("b\n"),
        Event::ToolResult { parent: None, tool_use_id: "c".into(), content: "a\nb\n".into(), is_error: false, original: None },
    ]);
}

#[test]
fn diffs_become_edits_with_the_original_file() {
    let dir = std::env::temp_dir().join(format!("tubruk-acp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    let call = |id: &str, status: &str, diffs: &[(&Path, &str, &str)]| {
        let content: Vec<Value> = diffs.iter().map(|(p, old, new)| json!({"type": "diff", "path": p, "oldText": old, "newText": new})).collect();
        json!({"toolCallId": id, "kind": "edit", "status": status, "content": content})
    };
    let mut tools = tools::Tools::default();
    std::fs::write(&file, "one\ntwo\n").unwrap();
    let shown = tools.update(&call("1", "in_progress", &[(&file, "two", "2")]), &dir, true);
    assert!(matches!(&shown[..], [Event::ToolUse { name, input, .. }] if name == "Edit" && *input == json!({"file_path": "a.txt", "old_string": "two", "new_string": "2"})), "{shown:?}");
    std::fs::write(&file, "one\n2\n").unwrap();
    let done = tools.update(&json!({"toolCallId": "1", "status": "completed"}), &dir, true);
    assert!(matches!(&done[..], [Event::ToolResult { original: Some(o), is_error: false, .. }] if o == "one\ntwo\n"), "{done:?}");
    // Seen only after it ran: the edit is undone.
    let late = tools.update(&call("2", "completed", &[(&file, "two", "2")]), &dir, true);
    assert!(matches!(&late[1], Event::ToolResult { original: Some(o), .. } if o == "one\ntwo\n"), "{late:?}");
    let new = dir.join("b.txt");
    let patch = tools.update(&call("3", "completed", &[(&file, "two", "2"), (&new, "", "hi")]), &dir, true);
    let names: Vec<_> = patch.iter().filter_map(|e| if let Event::ToolUse { name, parent, .. } = e { Some((name.as_str(), parent.is_some())) } else { None }).collect();
    assert_eq!(names, [("Patch", false), ("Edit", true), ("Write", true)]);
    assert_eq!(patch.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count(), 3);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Recorded from `agy` 1.6.3: the diff comes with the permission request, and again as whole files with a URI-like path.
#[test]
fn antigravity_edit_as_recorded() {
    let cwd = Path::new("C:\\proj");
    let call = |status: &str, path: &str, content: Value| {
        json!({"toolCallId": "c", "name": "edit_file", "status": status, "kind": "edit", "title": "File a.txt", "locations": [{"path": path}],
            "rawInput": {"Path": "C:\\proj\\a.txt", "Replacement": "TWO", "Target": "two"}, "content": content})
    };
    let mut tools = tools::Tools::default();
    assert_eq!(tools.update(&call("in_progress", "C:\\proj\\a.txt", Value::Null), cwd, true), [], "no diff yet");
    let diff = json!([{"type": "diff", "path": "C:\\proj\\a.txt", "oldText": "two", "newText": "TWO"}]);
    let (events, shown) = tools.ask(&call("pending", "C:\\proj\\a.txt", diff), cwd);
    assert_eq!((events.len(), shown.name.as_str(), &shown.input["file_path"]), (1, "Edit", &json!("a.txt")));
    let whole = json!([{"type": "diff", "path": "/C:/proj/a.txt", "oldText": "one\ntwo\n", "newText": "one\nTWO\n"}]);
    let done = call("completed", "/C:/proj/a.txt", whole);
    assert!(matches!(&tools.update(&done, cwd, true)[..], [Event::ToolResult { is_error: false, .. }]));
    let replayed = tools::Tools::default().update(&done, cwd, false);
    assert!(matches!(&replayed[0], Event::ToolUse { input, .. } if input["file_path"] == "a.txt"), "{replayed:?}");
}

#[test]
fn permissions_are_shown_and_answered_with_the_offered_option() {
    let (s, rx, events) = open();
    let ask = |id: u64| {
        s.shared.handle(json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {"sessionId": "s1",
            "toolCall": {"toolCallId": "c", "title": "`rm x`", "kind": "execute"},
            "options": [{"optionId": "y", "kind": "allow_once"}, {"optionId": "a", "kind": "allow_always"}, {"optionId": "n", "kind": "reject_once"}]}}));
    };
    ask(7);
    let shown = take(&events);
    assert!(matches!(&shown[..], [Event::ToolUse { id, .. }, Event::Permission(p)] if id == "c" && p.tool_use_id == "c" && p.input == json!({"command": "rm x"}) && !p.suggestions.is_empty()), "{shown:?}");
    s.respond("7", &Decision::Allow { input: Value::Null, remember: Vec::new() });
    assert_eq!(sent(&rx), [json!({"jsonrpc": "2.0", "id": 7, "result": {"outcome": {"outcome": "selected", "optionId": "y"}}})]);
    ask(8);
    assert!(matches!(&take(&events)[..], [Event::Permission(_)]), "the card exists already");
    drop(s.interrupt());
    let messages = sent(&rx);
    assert_eq!(messages[0]["method"], "session/cancel");
    assert_eq!(messages[1]["result"]["outcome"]["outcome"], "cancelled");
    assert_eq!(take(&events), [Event::PermissionCancelled { request_id: "8".into() }]);
}

#[test]
fn an_approval_is_never_widened() {
    let allow = |remember: Vec<Value>| Decision::Allow { input: Value::Null, remember };
    let only_always = [json!({"optionId": "a", "kind": "allow_always"}), json!({"optionId": "n", "kind": "reject_always"})];
    assert_eq!(choose_option(&only_always, &allow(Vec::new())), None);
    assert_eq!(choose_option(&only_always, &allow(vec![json!("allow_always")])).as_deref(), Some("a"));
    assert_eq!(choose_option(&only_always, &Decision::Deny { message: String::new() }).as_deref(), Some("n"));
    let plan = [json!({"optionId": "accept-edits", "kind": "allow_always"}), json!({"optionId": "once", "kind": "allow_once"})];
    let mode = |m: &str| allow(vec![json!({"type": "setMode", "mode": m})]);
    assert_eq!(choose_option(&plan, &mode("accept-edits")).as_deref(), Some("accept-edits"));
    assert_eq!(choose_option(&plan, &mode("default")).as_deref(), Some("once"));
}

#[test]
fn forms_become_questions() {
    let (s, rx, events) = open();
    let form = json!({"sessionId": "s1", "mode": "form", "message": "Which?", "requestedSchema": {"type": "object", "properties": {
        "pick": {"type": "string", "title": "Pick", "oneOf": [{"const": "x", "title": "The x"}]},
        "many": {"type": "array", "title": "Many", "items": {"enum": ["a", "a, b", "c"]}},
        "count": {"type": "integer", "title": "Count"},
    }}});
    s.shared.handle(json!({"jsonrpc": "2.0", "id": 3, "method": "elicitation/create", "params": form}));
    let shown = take(&events);
    assert!(matches!(&shown[..], [Event::Permission(p)] if p.tool_name == "AskUserQuestion" && p.input["questions"].as_array().unwrap().len() == 3), "{shown:?}");
    let input = json!({"answers": {"Pick": "The x", "Many": "a, b, c", "Count": "4"}});
    s.respond("3", &Decision::Allow { input, remember: Vec::new() });
    assert_eq!(sent(&rx)[0]["result"], json!({"action": "accept", "content": {"pick": "x", "many": ["a, b", "c"], "count": 4}}));
    s.shared.handle(json!({"jsonrpc": "2.0", "id": 4, "method": "elicitation/create", "params": {"sessionId": "s1", "mode": "url", "url": "https://x"}}));
    assert_eq!(sent(&rx)[0]["result"], json!({"action": "decline"}));
}

#[test]
fn own_answers_go_to_the_other_field() {
    let (s, rx, events) = open();
    // Shape of `agy` 1.6.3.
    let ask = |id: i64| {
        let form = json!({"sessionId": "s1", "toolCallId": "c1", "mode": "form", "message": "The agent has a question.", "requestedSchema": {"type": "object", "properties": {
            "q1": {"type": "string", "title": "Tea or coffee?", "oneOf": [{"const": "1", "title": "Tea"}, {"const": "2", "title": "Coffee"}]},
            "q1_other": {"type": "string", "title": "Other", "description": "Optional free-form answer to: Tea or coffee?"},
            "q2": {"type": "array", "title": "Extras?", "items": {"type": "string", "oneOf": [{"const": "1", "title": "Milk"}, {"const": "2", "title": "Sugar"}]}},
            "q2_other": {"type": "string", "title": "Other"},
        }}});
        s.shared.handle(json!({"jsonrpc": "2.0", "id": id, "method": "elicitation/create", "params": form}));
    };
    ask(3);
    let shown = take(&events);
    let [Event::Permission(p)] = &shown[..] else { panic!("{shown:?}") };
    let questions: Vec<_> = p.input["questions"].as_array().unwrap().iter().map(|q| q["question"].as_str().unwrap()).collect();
    assert_eq!(questions, ["Tea or coffee?", "Extras?"]);
    let answer = |id: &str, drink: &str, extras: &str| {
        s.respond(id, &Decision::Allow { input: json!({"answers": {"Tea or coffee?": drink, "Extras?": extras}}), remember: Vec::new() });
        sent(&rx)[0]["result"]["content"].clone()
    };
    assert_eq!(answer("3", "Coffee", "Milk, Sugar"), json!({"q1": "2", "q2": ["1", "2"]}));
    assert!(matches!(&take(&events)[..], [Event::ToolResult { tool_use_id, .. }] if *tool_use_id == p.tool_use_id), "the card is closed");
    ask(4);
    assert_eq!(answer("4", "Water", "Milk, a straw"), json!({"q1_other": "Water", "q2": ["1"], "q2_other": "a straw"}));
    // The tool call behind the form has no card of its own.
    take(&events);
    update(&s, json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "name": "ask_question", "kind": "other", "status": "in_progress", "rawInput": {"questions": []}}));
    assert!(take(&events).is_empty());
}

#[test]
fn a_written_plan_waits_for_approval() {
    let (s, rx, events) = open();
    let propose = |id: &str| {
        s.send_message("Plan it", &[], &[]);
        let prompt = sent(&rx).pop().unwrap();
        update(&s, json!({"sessionUpdate": "tool_call", "toolCallId": id, "name": "write_file", "kind": "edit", "status": "completed",
            "rawInput": {"ArtifactMetadata": {"RequestFeedback": true}, "Content": "1. do", "Path": "C:/brain/implementation_plan.md"}}));
        answer(&s, &prompt, json!({"stopReason": "end_turn"}));
        take(&events)
    };
    let shown = propose("p1");
    assert!(shown.iter().any(|e| matches!(e, Event::ToolUse { name, input, .. } if name == "ExitPlanMode" && input["plan"] == "1. do")), "{shown:?}");
    assert!(!shown.iter().any(|e| matches!(e, Event::PermissionCancelled { .. } | Event::ToolResult { .. })), "still open after the turn: {shown:?}");
    s.respond("plan-p1", &Decision::Allow { input: json!({}), remember: vec![json!({"type": "setMode", "mode": "accept-edits"})] });
    let out = sent(&rx);
    assert_eq!(out.iter().map(|m| m["method"].as_str().unwrap()).collect::<Vec<_>>(), ["session/set_config_option", "session/prompt"]);
    assert!(take(&events).iter().any(|e| matches!(e, Event::ToolResult { tool_use_id, .. } if tool_use_id == "p1")));
    answer(&s, &out[1], json!({"stopReason": "end_turn"}));
    // Writing a message instead closes the card without approving.
    propose("p2");
    s.send_message("Use another name", &[], &[]);
    assert!(take(&events).iter().any(|e| matches!(e, Event::PermissionCancelled { request_id } if request_id == "plan-p2")));
    let out = sent(&rx);
    assert_eq!((out.len(), &out[0]["params"]["prompt"][0]["text"]), (1, &json!("Use another name")));
}

#[test]
fn subagents_and_written_files_have_their_own_cards() {
    let (s, _rx, events) = open();
    update(&s, json!({"sessionUpdate": "tool_call", "toolCallId": "a", "name": "invoke_subagent", "kind": "other", "status": "completed", "rawInput": {"Prompt": "Say pong", "Role": "Ping", "TypeName": "research"}}));
    update(&s, json!({"sessionUpdate": "tool_call", "toolCallId": "b", "name": "write_file", "kind": "edit", "status": "completed", "rawInput": {"Content": "done", "Path": "D:/proj/walkthrough.md", "ArtifactMetadata": {"RequestFeedback": false}}}));
    let tools: Vec<_> = take(&events).into_iter().filter_map(|e| if let Event::ToolUse { name, input, .. } = e { Some((name, input)) } else { None }).collect();
    assert_eq!(tools, [
        ("Agent".to_string(), json!({"description": "Ping", "prompt": "Say pong", "subagent_type": "research"})),
        ("Write".to_string(), json!({"file_path": "walkthrough.md", "content": "done"})),
    ]);
}

#[test]
fn editor_tools_are_offered_and_need_no_permission() {
    let (s, rx, events, _init) = start(Options::default());
    s.shared.state.lock().unwrap().tool_server = Some(json!({"type": "http", "name": "tubruk"}));
    answer(&s, &expect(&rx, "initialize"), json!({"agentCapabilities": {"mcpCapabilities": {"http": true}}}));
    let new = expect(&rx, "session/new");
    assert_eq!(new["params"]["mcpServers"], json!([{"type": "http", "name": "tubruk"}]));
    answer(&s, &new, json!({"sessionId": "s1"}));
    take(&events);
    let ask = |id: &str, server: &str| {
        let call = json!({"toolCallId": id, "name": "call_mcp_tool", "kind": "execute", "status": "pending", "rawInput": {"ServerName": server, "ToolName": "hover", "Arguments": {"line": 3}}});
        let options = json!([{"optionId": "allow", "kind": "allow_once"}, {"optionId": "deny", "kind": "reject_once"}]);
        update(&s, call.clone());
        s.shared.handle(json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {"sessionId": "s1", "toolCall": call, "options": options}}));
        (sent(&rx), take(&events))
    };
    let (replies, _) = ask("a", "tubruk");
    assert_eq!(replies[0]["result"]["outcome"], json!({"outcome": "selected", "optionId": "allow"}));
    let (replies, shown) = ask("b", "other");
    assert!(replies.is_empty(), "other servers still ask");
    assert!(shown.iter().any(|e| matches!(e, Event::Permission(p) if p.tool_name == "mcp__other__hover" && p.input == json!({"line": 3}))), "{shown:?}");
}

#[test]
fn session_list_is_sorted_and_follows_pages() {
    let (s, rx, _, _init) = start(Options { detached: true, ..Default::default() });
    let list = s.list_sessions(true);
    answer(&s, &expect(&rx, "initialize"), json!({"agentCapabilities": {"sessionCapabilities": {"list": {}}}}));
    let sessions = std::thread::scope(|scope| {
        let list = scope.spawn(|| block_on(list));
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let first = next();
        assert!(first["params"]["cwd"].is_null(), "of all projects");
        answer(&s, &first, json!({"sessions": [{"sessionId": "old", "cwd": "D:/other", "title": "Old", "updatedAt": "2025-10-27T15:30:00Z"}], "nextCursor": "p2"}));
        let second = next();
        assert_eq!(second["params"]["cursor"], "p2");
        answer(&s, &second, json!({"sessions": [{"sessionId": "new", "updatedAt": "2025-10-29T14:22:15Z"}]}));
        list.join().unwrap().unwrap()
    });
    assert_eq!(sessions.iter().map(|s| (s.id.as_str(), s.title.as_str())).collect::<Vec<_>>(), [("new", "Untitled"), ("old", "Old")]);
    assert_eq!(sessions[1].cwd, Some(PathBuf::from("D:/other")));
    drop(s.list_sessions(false));
    assert_eq!(expect(&rx, "session/list")["params"]["cwd"], "D:/proj");
}

#[test]
fn slash_commands_go_without_editor_context() {
    let blocks = prompt_blocks("/usage", &["<ide_opened_file>a</ide_opened_file>".into()], &[]);
    assert_eq!(blocks, [json!({"type": "text", "text": "/usage"})]);
}

/// Against the real CLI (`agy` installed and signed in): `cargo test -p acp -- --ignored --nocapture`. Sends no prompt, so
/// it costs no quota.
#[test]
#[ignore = "needs the Antigravity CLI"]
fn live_session_opens() {
    let (session, init) = Session::spawn("agy", &["acp"], &Options { cwd: std::env::current_dir().unwrap(), ..Default::default() }, |e| println!("{e:?}")).unwrap();
    let init = block_on(init).unwrap();
    println!("{init:#}");
    assert!(init["account"]["email"].is_string(), "sign in with `agy` first");
    assert!(!agent_protocol::ModelInfo::list(&init).is_empty());
    let (own, all) = (block_on(session.list_sessions(false)).unwrap(), block_on(session.list_sessions(true)).unwrap());
    println!("{} of {}", own.len(), all.len());
    assert!(all.iter().all(|s| s.cwd.is_some()) && own.iter().all(|s| all.contains(s)));
}
