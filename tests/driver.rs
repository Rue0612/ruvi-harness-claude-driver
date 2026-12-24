//! End-to-end tests: the driver binary against a scripted fake Claude Code.
//!
//! Each test plays the daemon's side of `ruvi-harness-driver` v1 and checks
//! what reaches the daemon and what reaches Claude Code.

mod support;

use serde_json::{Value, json};
use support::Daemon;

fn prompt(daemon: &mut Daemon, session: &str, text: &str, mode: &str) -> Value {
    daemon.request(
        "driver/prompt",
        &json!({ "sessionId": session, "prompt": text, "mode": mode }),
    )
}

/// `initialize` reports the catalog Claude Code gave the probe.
#[test]
fn initialize_returns_claude_models() {
    let mut daemon = Daemon::start("init", &[]);
    let id = daemon.request("driver/initialize", &json!({ "protocolVersion": 1 }));
    let (_, response) = daemon.until_response(&id);
    assert_eq!(
        response["result"],
        json!({
            "protocolVersion": 1,
            "models": [{ "id": "sonnet", "label": "Sonnet", "context_window": null }],
            "supportsFork": false,
            "supportsRollback": false,
            "supportsQuotaSignals": true,
        })
    );
    let bad = daemon.request("driver/initialize", &json!({ "protocolVersion": 2 }));
    assert_eq!(daemon.until_response(&bad).1["error"]["code"], -32602);
    assert!(daemon.close().success());
}

/// A build turn streams text, the tool call, usage and completion; the
/// second turn resumes the session the first one created.
#[test]
fn build_turn_streams_events_then_resumes() {
    let mut daemon = Daemon::start("text", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:text", "build");
    let (events, response) = daemon.until_response(&id);
    assert_eq!(response["result"], json!({ "stopReason": "completed" }));
    assert_eq!(
        events,
        vec![
            json!({ "type": "text_delta", "text": "hello" }),
            json!({ "type": "tool_call", "tool": "Read", "summary": "src/main.rs" }),
            json!({ "type": "usage", "input_tokens": 3, "output_tokens": 4, "cost_micros": 500_000 }),
            json!({ "type": "completed", "stop_reason": "completed" }),
        ]
    );
    let again = prompt(&mut daemon, &session, "SCENARIO:text", "build");
    daemon.until_response(&again);
    let runs = daemon.claude_runs();
    assert!(runs[0].contains(&format!("--session-id {session}")));
    assert!(runs[0].contains("--permission-mode acceptEdits"));
    assert!(runs[1].contains(&format!("--resume {session}")));
    assert!(daemon.close().success());
}

/// A permission prompt goes to the daemon; only an explicit allow allows.
#[test]
fn permission_prompts_ask_the_daemon_and_fail_closed() {
    let mut daemon = Daemon::start("perm", &[]);
    let session = daemon.open_session();
    for (answer, expected) in [
        (json!({ "result": { "decision": "allow" } }), "allowed"),
        (json!({ "result": { "decision": "deny" } }), "denied"),
        (
            json!({ "error": { "code": -32601, "message": "method not handled" } }),
            "denied",
        ),
    ] {
        let id = prompt(&mut daemon, &session, "SCENARIO:permission", "build");
        let ask = daemon.next();
        assert_eq!(ask["method"], "driver/request_permission");
        assert_eq!(ask["params"]["tool"], "Edit");
        assert_eq!(ask["params"]["summary"], "src/main.rs");
        assert_eq!(ask["params"]["sessionId"], session.as_str());
        let mut reply = json!({ "jsonrpc": "2.0", "id": ask["id"] });
        reply
            .as_object_mut()
            .unwrap()
            .extend(answer.as_object().unwrap().clone());
        daemon.send(&reply);
        let (events, response) = daemon.until_response(&id);
        assert_eq!(events[0], json!({ "type": "text_delta", "text": expected }));
        assert_eq!(response["result"]["stopReason"], "completed");
    }
    assert!(daemon.close().success());
}

/// Each turn offers a closed list of tools, without a shell or web tools, and
/// is stopped if Claude Code reports or uses anything else.
#[test]
fn a_turn_stops_when_a_tool_outside_the_list_appears() {
    let mut daemon = Daemon::start("closed-list", &[]);
    let session = daemon.open_session();
    for mode in ["plan", "build"] {
        for (scenario, named) in [
            ("extra-tool", "Bash"),
            ("other-server", "mcp__other__run"),
            ("no-tool-list", "did not say"),
            ("late-tool", "Bash"),
            ("no-init", "did not say"),
        ] {
            let text = format!("SCENARIO:{scenario}");
            let id = prompt(&mut daemon, &session, &text, mode);
            let (events, response) = daemon.until_response(&id);
            assert_eq!(events, Vec::<Value>::new(), "{mode} {scenario}");
            assert_eq!(response["error"]["code"], -32000, "{mode} {scenario}");
            let message = response["error"]["message"].as_str().unwrap();
            assert!(message.contains(named), "{mode} {scenario}: {message}");
        }
    }
    let runs = daemon.claude_runs();
    assert!(runs[0].contains("--tools Read,Grep,Glob --"), "{}", runs[0]);
    let build = runs.last().unwrap();
    assert!(
        build.contains("--tools Read,Grep,Glob,Edit,Write,NotebookEdit --"),
        "{build}"
    );
    assert!(daemon.close().success());
}

/// Claude Code gets the harness's MCP server from `driver/session_open`, and
/// does not ask about its tools: the harness asks for itself.
#[test]
fn the_harness_server_reaches_claude_code() {
    let mut daemon = Daemon::start("mcp", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:text", "build");
    daemon.until_response(&id);
    let run = &daemon.claude_runs()[0];
    let config = r#"--mcp-config {"mcpServers":{"ruvi-harness":{"args":["mcp-bridge"],"command":"/opt/ruvi-harnessd","type":"stdio"}}}"#;
    assert!(run.contains(config), "{run}");
    assert!(run.contains("--strict-mcp-config"), "{run}");
    assert!(run.contains("--allowedTools mcp__ruvi-harness"), "{run}");
    assert!(daemon.close().success());
}

/// The driver starts neither with an old release nor with one that does not
/// say its version.
#[test]
fn initialize_refuses_an_old_claude_code() {
    for version in ["2.1.294", "1.9.999", ""] {
        let env = [("FAKE_CLAUDE_VERSION", version)];
        let mut daemon = Daemon::start_with_env("old", &[], &env);
        let id = daemon.request("driver/initialize", &json!({ "protocolVersion": 1 }));
        let (_, response) = daemon.until_response(&id);
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("2.1.295"), "{version}: {response}");
        assert!(daemon.close().success());
    }
}

/// `driver/cancel` interrupts Claude Code and the turn ends as cancelled.
#[test]
fn cancel_interrupts_the_turn() {
    let mut daemon = Daemon::start("cancel", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:cancel", "build");
    std::thread::sleep(std::time::Duration::from_millis(300));
    daemon.notify("driver/cancel", &json!({ "sessionId": session }));
    let (events, response) = daemon.until_response(&id);
    assert_eq!(response["result"]["stopReason"], "cancelled");
    assert_eq!(
        events.last().unwrap(),
        &json!({ "type": "completed", "stop_reason": "cancelled" })
    );
    assert!(daemon.close().success());
}

/// A hit limit becomes one `quota_exhausted` event, not an error.
#[test]
fn rate_limit_becomes_a_quota_event() {
    let mut daemon = Daemon::start("quota", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:quota", "build");
    let (events, response) = daemon.until_response(&id);
    assert_eq!(response["result"]["stopReason"], "quota_exhausted");
    let quotas: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "quota_exhausted")
        .collect();
    assert_eq!(quotas.len(), 1);
    assert_eq!(quotas[0]["reason"], "Claude Code five_hour limit reached");
    assert!(daemon.close().success());
}

/// Claude Code errors (such as no login) and crashes answer the prompt with
/// an error, and the driver keeps serving.
#[test]
fn claude_errors_answer_the_prompt() {
    let mut daemon = Daemon::start("errors", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:not-logged-in", "build");
    let (_, response) = daemon.until_response(&id);
    assert_eq!(response["error"]["message"], "Claude Code: Not logged in");
    let id = prompt(&mut daemon, &session, "SCENARIO:crash", "build");
    let (_, response) = daemon.until_response(&id);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("without finishing")
    );
    assert!(daemon.close().success());
}

/// Protocol misuse gets JSON-RPC errors instead of a crash.
#[test]
fn bad_requests_get_errors() {
    let mut daemon = Daemon::start("bad", &[]);
    let id = daemon.request("driver/unknown", &json!({}));
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32601);
    let id = daemon.request(
        "driver/prompt",
        &json!({ "sessionId": "nope", "prompt": "x", "mode": "build" }),
    );
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32602);
    let id = daemon.request(
        "driver/session_open",
        &json!({ "taskId": "t", "cwd": daemon.dir, "resumeSessionId": "--evil" }),
    );
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32602);
    let id = daemon.request(
        "driver/session_open",
        &json!({ "taskId": "t", "cwd": daemon.dir, "model": "--dangerously-skip-permissions" }),
    );
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32602);
    for (key, value) in [
        ("name", "evil,Bash"),
        ("name", "a__b"),
        ("name", ""),
        ("command", "ruvi-harnessd"),
    ] {
        let mut server = support::harness_server();
        server[key] = json!(value);
        let id = daemon.request(
            "driver/session_open",
            &json!({ "taskId": "t", "cwd": daemon.dir, "mcp_servers": [server] }),
        );
        let (_, response) = daemon.until_response(&id);
        assert_eq!(response["error"]["code"], -32602, "{key}={value}");
    }
    daemon.notify("driver/shutdown", &Value::Null);
    assert!(daemon.close().success());
}

/// Claude Code reports the running total of a resumed session, and the daemon
/// adds `usage` events up, so each event must carry only its turn's cost.
#[test]
fn usage_carries_the_cost_of_the_turn_not_of_the_session() {
    let mut daemon = Daemon::start("cost", &[]);
    let session = daemon.open_session();
    let costs: Vec<Value> = (0..3)
        .map(|_| {
            let id = prompt(&mut daemon, &session, "SCENARIO:running-total", "build");
            let (events, _) = daemon.until_response(&id);
            events
                .iter()
                .find(|event| event["type"] == "usage")
                .expect("no usage event")["cost_micros"]
                .clone()
        })
        .collect();
    // Totals are 0.25, 1.00 and 2.25 dollars.
    assert_eq!(costs, [json!(250_000), json!(750_000), json!(1_250_000)]);
    assert!(daemon.close().success());
}
