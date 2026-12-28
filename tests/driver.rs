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
            "supportsImages": true,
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
    let plan_id = prompt(&mut daemon, &session, "SCENARIO:text", "plan");
    daemon.until_response(&plan_id);
    let runs = daemon.claude_runs();
    let config = r#"--mcp-config {"mcpServers":{"ruvi-harness":{"args":["mcp-bridge"],"command":"/opt/ruvi-harnessd","type":"stdio"}}}"#;
    assert!(runs[0].contains(config), "{}", runs[0]);
    assert!(runs[0].contains("--strict-mcp-config"), "{}", runs[0]);
    assert!(
        runs[0].contains("--allowedTools mcp__ruvi-harness"),
        "{}",
        runs[0]
    );
    for tool in ["list_files", "search_text", "propose_team"] {
        let rule = format!("mcp__ruvi-harness__{tool}");
        assert!(runs[1].contains(&rule), "plan missing {rule}: {}", runs[1]);
    }
    assert!(daemon.close().success());
}

/// An empty `non_edit_tools` list fails closed in plan mode by omitting
/// `--allowedTools`.
#[test]
fn empty_non_edit_tools_omits_allowed_tools_in_plan_mode() {
    let mut daemon = Daemon::start("mcp-empty", &[]);
    let mut server = support::harness_server();
    server["non_edit_tools"] = json!([]);
    let open = daemon.request(
        "driver/session_open",
        &json!({ "taskId": "t1", "cwd": daemon.dir, "mcp_servers": [server] }),
    );
    let (_, response) = daemon.until_response(&open);
    let session = response["result"]["sessionId"].as_str().unwrap().to_owned();
    let id = prompt(&mut daemon, &session, "SCENARIO:text", "plan");
    daemon.until_response(&id);
    let run = &daemon.claude_runs()[0];
    assert!(run.contains("--mcp-config"), "{run}");
    assert!(!run.contains("--allowedTools"), "{run}");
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
    assert_eq!(quotas[0]["extra_usage"], false);
    assert!(events.iter().all(|e| e["type"] != "text_delta"));
    assert!(daemon.close().success());
}

/// A server that is busy for a moment is a failed turn: the plan is fine.
#[test]
fn a_busy_server_is_not_the_end_of_the_plan() {
    let mut daemon = Daemon::start("busy", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:busy", "build");
    let (events, response) = daemon.until_response(&id);
    assert_eq!(response["error"]["message"], "Claude Code: Server is busy");
    assert!(events.iter().all(|e| e["type"] != "quota_exhausted"));
    assert!(daemon.close().success());
}

/// Extra usage costs money: Claude Code is stopped as soon as it uses it,
/// unless the prompt says that the user said yes.
#[test]
fn extra_usage_waits_for_a_yes() {
    let mut daemon = Daemon::start("extra", &[]);
    let session = daemon.open_session();
    for (scenario, stop) in [
        ("extra-usage", "quota_exhausted"),
        // It ended before it could be stopped, but the next turn would pay.
        ("extra-usage-fast", "completed"),
    ] {
        let text = format!("SCENARIO:{scenario}");
        let id = prompt(&mut daemon, &session, &text, "build");
        let (events, response) = daemon.until_response(&id);
        assert_eq!(response["result"]["stopReason"], stop, "{scenario}");
        let quota = events.iter().find(|e| e["type"] == "quota_exhausted");
        assert_eq!(quota.unwrap()["extra_usage"], true, "{scenario}");
    }
    let params = json!({ "sessionId": session, "prompt": "SCENARIO:extra-usage-paid",
        "mode": "build", "extraUsage": true });
    let id = daemon.request("driver/prompt", &params);
    let (events, response) = daemon.until_response(&id);
    assert_eq!(response["result"]["stopReason"], "completed");
    assert_eq!(events[0]["text"], "going on");
    assert!(events.iter().all(|e| e["type"] != "quota_exhausted"));
    assert!(daemon.close().success());
}

/// Without a login the prompt gets an error of its own, so the harness can ask
/// the user to sign in, and nothing reads as the agent's words.
#[test]
fn an_ended_login_answers_with_its_own_error() {
    let mut daemon = Daemon::start("login", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:not-logged-in", "build");
    let (events, response) = daemon.until_response(&id);
    assert_eq!(response["error"]["code"], -32002);
    assert_eq!(response["error"]["message"], "Claude Code: Not logged in");
    assert!(events.iter().all(|e| e["type"] != "text_delta"));
    assert!(daemon.close().success());
}

/// Claude Code errors and crashes answer the prompt with
/// an error, and the driver keeps serving.
#[test]
fn claude_errors_answer_the_prompt() {
    let mut daemon = Daemon::start("errors", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:refused", "build");
    let (_, response) = daemon.until_response(&id);
    assert_eq!(response["error"]["code"], -32000);
    assert_eq!(response["error"]["message"], "Claude Code: Refused");
    let id = prompt(&mut daemon, &session, "SCENARIO:crash", "build");
    let (_, response) = daemon.until_response(&id);
    let crash_msg = response["error"]["message"].as_str().unwrap();
    assert!(crash_msg.contains("without finishing"), "{crash_msg}");
    assert!(crash_msg.contains("exit code 3"), "{crash_msg}");

    let id = prompt(&mut daemon, &session, "SCENARIO:crash-stderr", "build");
    let (_, response) = daemon.until_response(&id);
    let stderr_msg = response["error"]["message"].as_str().unwrap();
    assert!(stderr_msg.contains("exit code 42"), "{stderr_msg}");
    assert!(
        stderr_msg.contains("network panic | unexpected EOF"),
        "{stderr_msg}"
    );

    let id = prompt(&mut daemon, &session, "SCENARIO:crash-signal", "build");
    let (_, response) = daemon.until_response(&id);
    let sig_msg = response["error"]["message"].as_str().unwrap();
    assert!(sig_msg.contains("signal 9"), "{sig_msg}");
    assert!(sig_msg.contains("about to be killed"), "{sig_msg}");
    assert!(daemon.close().success());
}

/// A probe crash reports exit status and stderr (and still forwards stderr to
/// the driver's stderr) instead of claiming Claude Code is too old, whereas a
/// clean EOF without a control response still reports too old.
#[test]
fn probe_classifies_crash_vs_clean_eof_and_forwards_stderr() {
    let stderr_log = std::env::temp_dir().join(format!(
        "ruvi-claude-driver-probe-stderr-{}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&stderr_log);
    let fake =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude.sh");
    let mut daemon = Daemon::start_with_claude(
        "probe-crash",
        &fake,
        &[],
        &[("FAKE_CLAUDE_PROBE", "crash")],
        Some(&stderr_log),
    );
    let id = daemon.request("driver/initialize", &json!({ "protocolVersion": 1 }));
    let (_, response) = daemon.until_response(&id);
    let message = response["error"]["message"].as_str().unwrap();
    assert!(message.contains("exit code 7"), "{message}");
    assert!(message.contains("fatal: broken installation"), "{message}");
    assert!(!message.contains("too old"), "{message}");
    assert!(daemon.close().success());
    let forwarded = std::fs::read_to_string(&stderr_log).unwrap();
    assert!(
        forwarded.contains("fatal: broken installation"),
        "{forwarded}"
    );
    let _ = std::fs::remove_file(&stderr_log);

    let mut eof_daemon = Daemon::start_with_env("probe-eof", &[], &[("FAKE_CLAUDE_PROBE", "eof")]);
    let id = eof_daemon.request("driver/initialize", &json!({ "protocolVersion": 1 }));
    let (_, response) = eof_daemon.until_response(&id);
    let message = response["error"]["message"].as_str().unwrap();
    assert!(message.contains("too old"), "{message}");
    assert!(eof_daemon.close().success());
}

/// A missing `claude` binary produces actionable install/config guidance during
/// both probe and turn execution rather than a raw OS spawn error.
#[test]
fn missing_claude_binary_gives_setup_guidance() {
    let missing = std::path::Path::new("/nonexistent/ruvi-missing-claude");
    let mut daemon = Daemon::start_with_claude("missing-bin", missing, &[], &[], None);
    let id = daemon.request("driver/initialize", &json!({ "protocolVersion": 1 }));
    let (_, response) = daemon.until_response(&id);
    let probe_msg = response["error"]["message"].as_str().unwrap();
    assert!(probe_msg.contains("install Claude Code"), "{probe_msg}");
    assert!(probe_msg.contains("tool_paths"), "{probe_msg}");
    assert!(probe_msg.contains("--claude"), "{probe_msg}");
    assert!(!probe_msg.contains("os error"), "{probe_msg}");

    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "hello", "build");
    let (_, response) = daemon.until_response(&id);
    let turn_msg = response["error"]["message"].as_str().unwrap();
    assert!(turn_msg.contains("install Claude Code"), "{turn_msg}");
    assert!(turn_msg.contains("tool_paths"), "{turn_msg}");
    assert!(turn_msg.contains("--claude"), "{turn_msg}");
    assert!(!turn_msg.contains("os error"), "{turn_msg}");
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
        ("name", json!("evil,Bash")),
        ("name", json!("a__b")),
        ("name", json!("")),
        ("command", json!("ruvi-harnessd")),
        ("non_edit_tools", json!([""])),
        ("non_edit_tools", json!(["a__b"])),
        ("non_edit_tools", json!(["bad-tool"])),
        ("non_edit_tools", json!(["read,Bash"])),
        ("non_edit_tools", json!(["café"])),
    ] {
        let mut server = support::harness_server();
        server[key] = value.clone();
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

/// Absent usage and cost figures are omitted on the wire instead of zeroed.
#[test]
fn absent_usage_fields_are_omitted_on_the_wire() {
    let mut daemon = Daemon::start("partial-usage", &[]);
    let session = daemon.open_session();
    let id = prompt(&mut daemon, &session, "SCENARIO:partial-usage", "build");
    let (events, _) = daemon.until_response(&id);
    let usage = events
        .iter()
        .find(|event| event["type"] == "usage")
        .expect("no usage event");
    assert_eq!(usage, &json!({ "type": "usage", "input_tokens": 42 }));
    assert!(daemon.close().success());
}

/// First-turn auth, image, and spawn failures keep `--session-id` and
/// `capsule_context` for retry; turn two after completion uses `--resume`.
#[test]
fn first_turn_failures_preserve_session_state_for_retry() {
    let mut daemon = Daemon::start("retry-login", &[]);
    let session = daemon.open_session_with_capsule("CAPSULE:ctx");
    let id = prompt(&mut daemon, &session, "SCENARIO:not-logged-in", "build");
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32002);
    daemon.assert_retry_then_resume(&session, "CAPSULE:ctx", 1);
    assert!(daemon.close().success());

    let mut daemon = Daemon::start("retry-image", &[]);
    let session = daemon.open_session_with_capsule("CAPSULE:ctx");
    let bad_img = daemon.dir.join("not-an-image.txt");
    std::fs::write(&bad_img, "plain text").unwrap();
    let params = json!({
        "sessionId": session, "prompt": "SCENARIO:text", "mode": "build", "images": [bad_img],
    });
    let id = daemon.request("driver/prompt", &params);
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32000);
    assert_eq!(daemon.claude_runs(), Vec::<String>::new());
    daemon.assert_retry_then_resume(&session, "CAPSULE:ctx", 0);
    assert!(daemon.close().success());

    let late = std::env::temp_dir().join(format!("ruvi-late-claude-{}.sh", std::process::id()));
    let _ = std::fs::remove_file(&late);
    let mut daemon = Daemon::start_with_claude("retry-spawn", &late, &[], &[], None);
    let session = daemon.open_session_with_capsule("CAPSULE:ctx");
    let id = prompt(&mut daemon, &session, "SCENARIO:text", "build");
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32000);
    std::fs::copy(support::fake_claude(), &late).unwrap();
    daemon.assert_retry_then_resume(&session, "CAPSULE:ctx", 0);
    assert!(daemon.close().success());
    let _ = std::fs::remove_file(&late);
}
