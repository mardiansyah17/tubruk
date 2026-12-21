//! End-to-end test with a real debugpy: run a Python script until it stops at a
//! breakpoint, read its variables, then continue until it finishes.
//!
//! Python is taken from env `DAP_TEST_PYTHON` (e.g. a venv python that has debugpy), or
//! `python` on PATH. The test is skipped if the debugpy module cannot be imported.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use dap::{AdapterCommand, Event, Events, SourceBreakpoint, Transport};
use futures::StreamExt;
use futures::executor::block_on;

fn python_with_debugpy() -> Option<String> {
    let python = std::env::var("DAP_TEST_PYTHON").unwrap_or_else(|_| "python".into());
    let ok = platform::background_command(&python).args(["-c", "import debugpy"]).output().is_ok_and(|o| o.status.success());
    ok.then_some(python)
}

/// The next event matching `want`, waiting at most 30 seconds.
fn wait_for(events: &mut Events, want: impl Fn(&Event) -> bool) -> Event {
    let (tx, rx) = mpsc::channel();
    let deadline = std::thread::spawn(move || rx.recv_timeout(Duration::from_secs(30)).is_err());
    loop {
        let event = block_on(events.next()).expect("event channel closed before the awaited event");
        if want(&event) {
            let _ = tx.send(());
            assert!(!deadline.join().unwrap(), "waited too long for the event");
            return event;
        }
        assert_ne!(event, Event::Closed, "adapter stopped before the awaited event");
    }
}

#[test]
fn debugpy_stops_at_breakpoint_and_reads_variables() {
    let Some(python) = python_with_debugpy() else {
        eprintln!("skipped: debugpy not found (set DAP_TEST_PYTHON to a python that has debugpy)");
        return;
    };
    let dir = std::env::temp_dir().join(format!("dap-debugpy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("hello.py");
    std::fs::write(&script, "x = 41\ny = x + 1\nprint('result', y)\n").unwrap();
    let script: PathBuf = std::path::absolute(&script).unwrap();

    let adapter = AdapterCommand { command: python, args: vec!["-m".into(), "debugpy.adapter".into()], transport: Transport::Stdio };
    let (client, mut events) = adapter.start(Some(&dir)).expect("debugpy adapter running");
    let config = dap::parse_launch_json(&format!(
        r#"{{"configurations": [{{"name": "test", "type": "python", "request": "launch",
            "program": {:?}, "cwd": {:?}, "console": "internalConsole"}}]}}"#,
        script.display().to_string(),
        dir.display().to_string(),
    ))
    .unwrap()
    .remove(0);
    let breakpoints = BTreeMap::from([(script.clone(), vec![SourceBreakpoint { line: 2, ..Default::default() }])]);

    let client = std::sync::Arc::new(client);
    let starter = {
        let client = client.clone();
        std::thread::spawn(move || block_on(client.start(&config, &breakpoints, None)))
    };
    let stopped = wait_for(&mut events, |e| matches!(e, Event::Stopped { .. }));
    let verified = starter.join().unwrap().expect("session started");
    assert!(verified[&script][0].verified, "breakpoint verified: {verified:?}");

    let Event::Stopped { reason, thread_id, .. } = stopped else { unreachable!() };
    assert_eq!(reason, "breakpoint");
    let thread = thread_id.expect("thread stopped");
    let frames = block_on(client.stack_trace(thread)).unwrap();
    assert_eq!(frames[0].line, 2);
    let scopes = block_on(client.scopes(frames[0].id)).unwrap();
    let vars = block_on(client.variables(scopes[0].variables_reference)).unwrap();
    let x = vars.iter().find(|v| v.name == "x").expect("variable x read");
    assert_eq!(x.value, "41");
    let eval = block_on(client.evaluate("x * 2", Some(frames[0].id), "repl")).unwrap();
    assert_eq!(eval.result, "82");

    block_on(client.continue_(thread)).unwrap();
    // `print` may arrive in pieces ("result", " ", "42", newline).
    let stdout = std::cell::RefCell::new(String::new());
    wait_for(&mut events, |e| {
        if let Event::Output { category, output } = e
            && category == "stdout"
        {
            stdout.borrow_mut().push_str(output);
        }
        matches!(e, Event::Terminated | Event::Exited { .. })
    });
    assert!(stdout.borrow().contains("result 42"), "stdout: {:?}", stdout.borrow());
    let _ = block_on(client.disconnect(true));
    let _ = std::fs::remove_dir_all(&dir);
}
