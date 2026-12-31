use serde_json::json;

use super::*;

const PROVIDER: &str = "claude";
const CWD: &str = "/work";

/// Shape taken from Claude Code 2.1 `system/init`.
#[test]
fn reads_session_and_tools_from_init() {
    let init = json!({
        "type": "system", "subtype": "init", "session_id": "abc",
        "tools": ["Read", "Glob"], "permissionMode": "default"
    });
    assert_eq!(
        translate(&init, PROVIDER, Path::new(CWD)),
        Output::Init {
            session_id: "abc".into(),
            tools: Some(vec!["Read".into(), "Glob".into()]),
            version: None,
        }
    );
}

#[test]
fn turns_assistant_blocks_into_text_and_tool_events() {
    let msg = json!({
        "type": "assistant",
        "message": { "content": [
            { "type": "thinking", "thinking": "hidden" },
            { "type": "text", "text": "Looking." },
            { "type": "tool_use", "name": "Bash", "input": { "command": "ls\n-la" } }
        ]}
    });
    assert_eq!(
        translate(&msg, PROVIDER, Path::new(CWD)),
        Output::Events(vec![
            AgentEvent::TextDelta {
                text: "Looking.".into()
            },
            AgentEvent::ToolCall {
                tool: "Bash".into(),
                summary: "ls -la".into()
            },
        ])
    );
}

/// Shape taken from Claude Code 2.1.358 once its login could not be renewed.
/// Its text names a command that the user can't type here, so it isn't shown.
#[test]
fn an_ended_login_is_not_the_agents_text() {
    let msg = json!({
        "type": "assistant", "error": "authentication_failed",
        "message": { "model": "<synthetic>", "content": [
            { "type": "text", "text": "Not logged in · Please run /login" }
        ]}
    });
    assert_eq!(
        translate(&msg, PROVIDER, Path::new(CWD)),
        Output::NotSignedIn
    );
}

#[test]
fn long_summaries_are_cut() {
    let summary = summarize(&json!({ "command": "x".repeat(500) }), Path::new(CWD));
    assert_eq!(summary.chars().count(), MAX_SUMMARY_CHARS + 1);
    assert!(summary.ends_with('…'));
}

/// A worktree's path takes most of a summary, and the name comes last.
#[test]
fn files_of_the_worktree_are_named_from_there() {
    let deep = format!("/{}", "d".repeat(MAX_SUMMARY_CHARS));
    let named = |field: &str, path: &str| summarize(&json!({ field: path }), Path::new(&deep));
    for field in PATH_FIELDS {
        assert_eq!(named(field, &format!("{deep}/src/lib.rs")), "src/lib.rs");
    }
    assert_eq!(named("file_path", "/etc/passwd"), "/etc/passwd");
    assert_eq!(named("command", "/bin/ls"), "/bin/ls");
    let beside = format!("{deep}er/a.rs");
    assert!(named("file_path", &beside).starts_with(&deep[..MAX_SUMMARY_CHARS]));
}

/// Shape from the Agent SDK's control protocol (`can_use_tool`).
#[test]
fn reads_permission_requests() {
    let msg = json!({
        "type": "control_request", "request_id": "r7",
        "request": { "subtype": "can_use_tool", "tool_name": "Bash",
                     "input": { "command": "cargo test" }, "tool_use_id": "tu1" }
    });
    assert_eq!(
        translate(&msg, PROVIDER, Path::new(CWD)),
        Output::PermissionRequest {
            request_id: "r7".into(),
            tool: "Bash".into(),
            input: json!({ "command": "cargo test" }),
            tool_use_id: Some("tu1".into()),
        }
    );
    let other = json!({ "type": "control_request", "request_id": "r8",
                        "request": { "subtype": "hook_callback" } });
    assert_eq!(
        translate(&other, PROVIDER, Path::new(CWD)),
        Output::UnsupportedRequest {
            request_id: "r8".into(),
            subtype: "hook_callback".into()
        }
    );
}

#[test]
fn rejected_rate_limit_is_a_quota_event() {
    let msg = json!({ "type": "rate_limit_event",
                      "rate_limit_info": { "status": "rejected", "rateLimitType": "five_hour" } });
    let Output::Quota { quota, paid } = translate(&msg, PROVIDER, Path::new(CWD)) else {
        panic!("expected quota")
    };
    assert!(!paid && !quota.extra_usage);
    assert_eq!(quota.reason, "Claude Code five_hour limit reached");
    assert!(quota.recoverable);
    let warning = json!({ "type": "rate_limit_event",
                          "rate_limit_info": { "status": "allowed_warning" } });
    assert_eq!(
        translate(&warning, PROVIDER, Path::new(CWD)),
        Output::Ignored
    );
}

/// Shapes taken from Claude Code 2.1.358 against a stand-in for the API.
#[test]
fn tells_extra_usage_and_a_busy_server_apart_from_the_plan() {
    let paid = json!({ "type": "rate_limit_event", "rate_limit_info": {
        "status": "rejected", "resetsAt": 1_798_385_080_u64, "rateLimitType": "five_hour",
        "overageStatus": "allowed", "isUsingOverage": true } });
    let Output::Quota { quota, paid } = translate(&paid, PROVIDER, Path::new(CWD)) else {
        panic!("expected quota")
    };
    assert!(paid && quota.extra_usage);
    let busy = json!({ "type": "rate_limit_event",
                       "rate_limit_info": { "status": "rejected", "isUsingOverage": false } });
    assert_eq!(translate(&busy, PROVIDER, Path::new(CWD)), Output::Ignored);
    let words = json!({ "type": "assistant", "error": "rate_limit",
        "message": { "content": [{ "type": "text", "text": "You've hit your 5-hour limit" }] } });
    assert_eq!(
        translate(&words, PROVIDER, Path::new(CWD)),
        Output::Ignored,
        "not the agent's"
    );
}

/// Shape taken from Claude Code 2.1 with no credentials.
#[test]
fn reads_an_error_result() {
    let msg = json!({
        "type": "result", "subtype": "success", "is_error": true,
        "result": "Not logged in · Please run /login", "api_error": "no_credential",
        "api_error_status": null, "terminal_reason": "api_error", "total_cost_usd": 0,
        "usage": { "input_tokens": 0, "output_tokens": 0 }
    });
    let Output::Result(result) = translate(&msg, PROVIDER, Path::new(CWD)) else {
        panic!("expected result")
    };
    assert!(result.is_error);
    assert_eq!(result.stop_reason.as_deref(), Some("api_error"));
    assert_eq!(quota_from_result(&result, PROVIDER), None);
}

/// Shape taken from Claude Code 2.1.358, asked to continue a conversation that
/// is not on disk: there is no `result`.
#[test]
fn reads_why_a_turn_did_not_start() {
    let why = "No conversation found with session ID: 11111111-2222-4333-8444-555555555555";
    let msg = json!({
        "type": "result", "subtype": "error_during_execution", "is_error": true,
        "stop_reason": null, "total_cost_usd": 0, "errors": [why],
        "startup_failure_reason": "resume_target_not_found"
    });
    let Output::Result(result) = translate(&msg, PROVIDER, Path::new(CWD)) else {
        panic!("expected result")
    };
    assert!(result.is_error);
    assert_eq!(result.text, why);
    assert!(result.conversation_lost);
}

#[test]
fn counts_cache_tokens_and_cost() {
    let msg = json!({
        "type": "result", "is_error": false, "result": "done", "stop_reason": "end_turn",
        "total_cost_usd": 0.012_345_6,
        "usage": { "input_tokens": 10, "cache_read_input_tokens": 100,
                   "cache_creation_input_tokens": 5, "output_tokens": 7 }
    });
    let Output::Result(result) = translate(&msg, PROVIDER, Path::new(CWD)) else {
        panic!("expected result")
    };
    assert_eq!(result.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(
        result.usage,
        Some(AgentEvent::Usage {
            input_tokens: Some(115),
            cached_input_tokens: Some(100),
            output_tokens: Some(7),
            cost_micros: Some(12_346),
        })
    );
}

#[test]
fn absent_usage_and_cost_fields_stay_none() {
    let partial = json!({
        "type": "result", "is_error": false, "result": "done", "stop_reason": "end_turn",
        "usage": { "input_tokens": 42 }
    });
    let Output::Result(result) = translate(&partial, PROVIDER, Path::new(CWD)) else {
        panic!("expected result")
    };
    assert_eq!(
        result.usage,
        Some(AgentEvent::Usage {
            input_tokens: Some(42),
            cached_input_tokens: None,
            output_tokens: None,
            cost_micros: None,
        })
    );

    let cost_only = json!({
        "type": "result", "is_error": false, "result": "done",
        "total_cost_usd": 0.05
    });
    let Output::Result(result) = translate(&cost_only, PROVIDER, Path::new(CWD)) else {
        panic!("expected result")
    };
    assert_eq!(
        result.usage,
        Some(AgentEvent::Usage {
            input_tokens: None,
            cached_input_tokens: None,
            output_tokens: None,
            cost_micros: Some(50_000),
        })
    );

    let empty = json!({
        "type": "result", "is_error": false, "result": "done",
        "usage": {}
    });
    let Output::Result(result) = translate(&empty, PROVIDER, Path::new(CWD)) else {
        panic!("expected result")
    };
    assert_eq!(result.usage, None);
}

#[test]
fn http_429_result_is_a_quota_event() {
    let result = TurnResult {
        is_error: true,
        text: "rate limited".into(),
        api_error_status: Some(429),
        ..TurnResult::default()
    };
    let quota = quota_from_result(&result, PROVIDER).unwrap();
    assert_eq!(quota.http_status, Some(429));
    let busy = TurnResult {
        api_error: Some("overloaded".into()),
        ..result
    };
    assert_eq!(quota_from_result(&busy, PROVIDER), None);
}

#[test]
fn unknown_types_are_ignored() {
    assert_eq!(
        translate(&json!({ "type": "future_thing" }), PROVIDER, Path::new(CWD)),
        Output::Ignored
    );
    assert_eq!(
        translate(
            &json!({ "type": "control_response" }),
            PROVIDER,
            Path::new(CWD)
        ),
        Output::Ignored
    );
}
