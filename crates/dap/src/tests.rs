use std::io::Cursor;
use std::net::TcpListener;

use futures::StreamExt;
use futures::executor::block_on;

use super::*;

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn parses_events() {
    let stopped = Event::parse("stopped", json!({"reason": "step", "threadId": 4, "text": "x"}));
    assert_eq!(stopped, Event::Stopped { reason: "step".into(), thread_id: Some(4), all_threads_stopped: false, description: Some("x".into()) });
    assert_eq!(Event::parse("continued", json!({"threadId": 1})), Event::Continued { thread_id: Some(1), all_threads_continued: true });
    assert_eq!(Event::parse("output", json!({"output": "hi\n"})), Event::Output { category: "console".into(), output: "hi\n".into() });
    assert_eq!(Event::parse("exited", json!({"exitCode": 3})), Event::Exited { exit_code: 3 });
    assert_eq!(Event::parse("terminated", Value::Null), Event::Terminated);
    assert_eq!(Event::parse("thread", json!({"reason": "started", "threadId": 2})), Event::Thread { reason: "started".into(), thread_id: 2 });
    let bp = Event::parse("breakpoint", json!({"reason": "changed", "breakpoint": {"id": 1, "verified": true, "line": 9}}));
    assert_eq!(bp, Event::Breakpoint { reason: "changed".into(), breakpoint: Breakpoint { id: Some(1), verified: true, line: Some(9), message: None } });
    assert!(matches!(Event::parse("breakpoint", json!({})), Event::Other { .. }), "a broken body doesn't panic");
    assert!(matches!(Event::parse("module", json!({"x": 1})), Event::Other { event, body } if event == "module" && body["x"] == 1));
}

#[test]
fn error_responses_carry_adapter_message() {
    let ok = response_result(json!({"type": "response", "success": true, "body": {"a": 1}}));
    assert_eq!(ok.unwrap(), json!({"a": 1}));
    let plain = response_result(json!({"success": false, "message": "not possible"}));
    assert_eq!(plain.unwrap_err().to_string(), "not possible");
    let formatted = response_result(json!({"success": false, "message": "evaluate",
        "body": {"error": {"format": "{a} and {b}", "variables": {"a": "x", "b": "y"}}}}));
    assert_eq!(formatted.unwrap_err().to_string(), "x and y");
}

#[test]
fn reader_routes_events_and_rejects_reverse_requests() {
    let mut input = Vec::new();
    for m in [
        json!({"seq": 1, "type": "event", "event": "output", "body": {"category": "stdout", "output": "a"}}),
        json!({"seq": 2, "type": "event", "event": "initialized"}),
        json!({"seq": 7, "type": "request", "command": "runInTerminal", "arguments": {"args": ["x"]}}),
        json!({"seq": 8, "type": "response", "request_seq": 99, "success": true}),
        json!({"seq": 9, "type": "event", "event": "process", "body": {"name": "a"}}),
    ] {
        input.extend(lsp::encode(&m));
    }
    let out = SharedBuf::default();
    let (client, events) = Client::new(Cursor::new(input), out.clone());
    let got: Vec<Event> = block_on(events.collect());
    assert_eq!(got.len(), 4);
    assert_eq!(got[0], Event::Output { category: "stdout".into(), output: "a".into() });
    assert_eq!(got[1], Event::Initialized);
    assert!(matches!(&got[2], Event::Other { event, .. } if event == "process"));
    assert_eq!(got[3], Event::Closed);

    // The reverse request answer is written by the writer thread; wait a moment.
    for _ in 0..200 {
        if !out.0.lock().unwrap().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let written = lsp::read_message(&mut Cursor::new(out.0.lock().unwrap().clone())).unwrap().unwrap();
    assert_eq!((written["seq"].clone(), written["request_seq"].clone()), (json!(1), json!(7)));
    assert_eq!((written["success"].clone(), written["command"].clone()), (json!(false), json!("runInTerminal")));
    assert!(written["message"].as_str().unwrap().contains("internalConsole"));
    assert!(block_on(client.threads()).is_err(), "connection already closed: requests fail immediately");
}

#[test]
fn connect_retry_stops_when_adapter_dies() {
    let err = connect_retry(1, Duration::from_secs(30), || Err(anyhow!("adapter died"))).unwrap_err();
    assert_eq!(err.to_string(), "adapter died");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(connect_retry(port, Duration::from_secs(5), || Ok(())).is_ok());
}

#[test]
fn spawning_missing_adapter_fails() {
    assert!(Client::spawn_stdio(Command::new("nonexistent-dap-adapter")).is_err());
    assert!(Client::spawn_tcp(Command::new("nonexistent-dap-adapter"), 1, Duration::from_secs(1)).is_err());
}

fn send(w: &mut impl Write, seq: &mut i64, mut m: Value) {
    *seq += 1;
    m["seq"] = (*seq).into();
    w.write_all(&lsp::encode(&m)).unwrap();
}

/// Fake adapter over TCP: answers the session sequence like debugpy (the `launch` answer is only
/// sent after `configurationDone`), sends a `runInTerminal` reverse request, then
/// `stopped` at a breakpoint. Returns the sequence of messages it received.
fn fake_adapter(listener: TcpListener) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let (mut w, _) = listener.accept().unwrap();
        let mut r = BufReader::new(w.try_clone().unwrap());
        let mut seq = 0;
        let mut seen = Vec::new();
        let mut launch = None;
        while let Ok(Some(req)) = lsp::read_message(&mut r) {
            if req["type"] == "response" {
                assert_eq!((req["command"].as_str(), req["success"].as_bool()), (Some("runInTerminal"), Some(false)));
                seen.push("response:runInTerminal".to_string());
                let body = json!({"reason": "breakpoint", "threadId": 1, "allThreadsStopped": true});
                send(&mut w, &mut seq, json!({"type": "event", "event": "stopped", "body": body}));
                continue;
            }
            let command = req["command"].as_str().unwrap().to_string();
            seen.push(command.clone());
            let ok = |body: Value| json!({"type": "response", "request_seq": req["seq"], "success": true, "command": command, "body": body});
            let args = &req["arguments"];
            match command.as_str() {
                "initialize" => {
                    assert_eq!((args["linesStartAt1"].as_bool(), args["pathFormat"].as_str()), (Some(true), Some("path")));
                    assert_eq!(args["adapterID"], "python");
                    let caps = json!({
                        "supportsConfigurationDoneRequest": true,
                        "exceptionBreakpointFilters": [
                            {"filter": "raised", "label": "Raised", "default": false},
                            {"filter": "uncaught", "label": "Uncaught", "default": true}
                        ]
                    });
                    send(&mut w, &mut seq, ok(caps));
                    send(&mut w, &mut seq, json!({"type": "event", "event": "initialized"}));
                }
                "launch" => {
                    assert_eq!((args["program"].as_str(), args["justMyCode"].as_bool()), (Some("/p/a.py"), Some(false)));
                    launch = Some(ok(json!({})));
                }
                "setBreakpoints" => {
                    assert_eq!(args["source"]["path"], "/p/a.py");
                    let line = args["breakpoints"][0]["line"].as_i64().unwrap();
                    send(&mut w, &mut seq, ok(json!({"breakpoints": [{"id": 1, "verified": true, "line": line + 1}]})));
                }
                "setExceptionBreakpoints" => {
                    assert_eq!(args["filters"], json!(["uncaught"]), "only the default filter");
                    send(&mut w, &mut seq, ok(json!({})));
                }
                "configurationDone" => {
                    send(&mut w, &mut seq, ok(json!({})));
                    send(&mut w, &mut seq, launch.take().expect("launch already received"));
                    let args = json!({"kind": "integrated", "cwd": "/p", "args": ["python", "a.py"]});
                    send(&mut w, &mut seq, json!({"type": "request", "command": "runInTerminal", "arguments": args}));
                }
                "threads" => send(&mut w, &mut seq, ok(json!({"threads": [{"id": 1, "name": "MainThread"}]}))),
                "stackTrace" => {
                    assert_eq!(args["threadId"], 1);
                    let frame = json!({"id": 10, "name": "<module>", "source": {"name": "a.py", "path": "/p/a.py"}, "line": 4, "column": 1});
                    send(&mut w, &mut seq, ok(json!({"stackFrames": [frame], "totalFrames": 1})));
                }
                "scopes" => {
                    assert_eq!(args["frameId"], 10);
                    send(&mut w, &mut seq, ok(json!({"scopes": [{"name": "Locals", "variablesReference": 100, "expensive": false}]})));
                }
                "variables" => {
                    assert_eq!(args["variablesReference"], 100);
                    let var = json!({"name": "x", "value": "42", "type": "int", "variablesReference": 0});
                    send(&mut w, &mut seq, ok(json!({"variables": [var]})));
                }
                "evaluate" => {
                    let error = json!({"id": 3, "format": "name '{name}' is not defined", "variables": {"name": args["expression"]}});
                    let response = json!({"type": "response", "request_seq": req["seq"], "success": false,
                        "command": "evaluate", "message": "evaluate", "body": {"error": error}});
                    send(&mut w, &mut seq, response);
                }
                "disconnect" => {
                    send(&mut w, &mut seq, ok(json!({})));
                    break;
                }
                other => panic!("unexpected request: {other}"),
            }
        }
        seen
    })
}

#[test]
fn session_runs_until_stopped_then_inspects_stack() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let adapter = fake_adapter(listener);
    let (client, mut events) = Client::connect(("127.0.0.1", port)).unwrap();
    let config = parse_launch_json(r#"{"configurations": [{"name": "t", "type": "python", "program": "/p/a.py", "justMyCode": false}]}"#)
        .unwrap()
        .remove(0);
    let file = PathBuf::from("/p/a.py");
    let breakpoints = BTreeMap::from([(file.clone(), vec![SourceBreakpoint { line: 3, ..Default::default() }])]);

    block_on(async {
        let verified = client.start(&config, &breakpoints, None).await.unwrap();
        assert_eq!(verified[&file], [Breakpoint { id: Some(1), verified: true, line: Some(4), message: None }]);
        assert!(client.supports("supportsConfigurationDoneRequest"));

        let stopped = loop {
            match events.next().await.expect("event channel still open") {
                e @ Event::Stopped { .. } => break e,
                Event::Closed => panic!("connection closed before stopped"),
                _ => {}
            }
        };
        assert_eq!(stopped, Event::Stopped { reason: "breakpoint".into(), thread_id: Some(1), all_threads_stopped: true, description: None });

        let threads = client.threads().await.unwrap();
        assert_eq!(threads, [Thread { id: 1, name: "MainThread".into() }]);
        let frames = client.stack_trace(threads[0].id).await.unwrap();
        assert_eq!((frames[0].line, frames[0].source.as_ref().unwrap().path.as_deref()), (4, Some("/p/a.py")));
        let scopes = client.scopes(frames[0].id).await.unwrap();
        let vars = client.variables(scopes[0].variables_reference).await.unwrap();
        assert_eq!(vars, [Variable { name: "x".into(), value: "42".into(), type_: Some("int".into()), variables_reference: 0 }]);
        let err = client.evaluate("y", Some(frames[0].id), "repl").await.unwrap_err();
        assert_eq!(err.to_string(), "name 'y' is not defined");

        client.disconnect(true).await.unwrap();
        let rest: Vec<Event> = events.collect().await;
        assert_eq!(rest.last(), Some(&Event::Closed));
        assert!(client.threads().await.is_err(), "requests after the connection closed fail immediately");
    });
    let expected = [
        "initialize",
        "launch",
        "setBreakpoints",
        "setExceptionBreakpoints",
        "configurationDone",
        "response:runInTerminal",
        "threads",
        "stackTrace",
        "scopes",
        "variables",
        "evaluate",
        "disconnect",
    ];
    assert_eq!(adapter.join().unwrap(), expected);
}

#[test]
fn failed_launch_ends_start_without_waiting_for_initialized() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let adapter = thread::spawn(move || {
        let (mut w, _) = listener.accept().unwrap();
        let mut r = BufReader::new(w.try_clone().unwrap());
        let mut seq = 0;
        while let Ok(Some(req)) = lsp::read_message(&mut r) {
            let response = match req["command"].as_str() {
                Some("initialize") => json!({"type": "response", "request_seq": req["seq"], "success": true, "body": {}}),
                _ => json!({"type": "response", "request_seq": req["seq"], "success": false, "message": "program not found"}),
            };
            send(&mut w, &mut seq, response);
        }
    });
    let (client, _events) = Client::connect(("127.0.0.1", port)).unwrap();
    let config = LaunchConfig {
        name: "x".into(),
        type_: "go".into(),
        request: "launch".into(),
        program: None,
        args: vec![],
        cwd: None,
        env: BTreeMap::new(),
        extra: Default::default(),
    };
    let err = block_on(client.start(&config, &BTreeMap::new(), None)).unwrap_err();
    assert_eq!(format!("{err:#}"), "launch failed: program not found");
    drop(client);
    adapter.join().unwrap();
}
