//! Contract tests locking `ruvi-harness-claude-driver` to the versioned
//! `ruvi-harness-driver` v1 JSON fixtures shared with `ruvi-harnessd`.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::claude_cmd::Mode;
use crate::events::{AgentEvent, QuotaExhausted};
use crate::options::BuildPermissionMode;
use crate::plan_usage::{Limit, PlanUsage};
use crate::probe::Model;
use crate::protocol;
use crate::rpc::codes;
use crate::server::{InitializeParams, PromptMode, PromptParams, SessionOpenParams};
use crate::tools::{self, McpServer};

const FIXTURE: &str = include_str!("../tests/fixtures/driver_protocol_v1.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("valid driver_protocol_v1.json")
}

#[test]
fn protocol_version_and_methods_match_contract() {
    let f = fixture();
    assert_eq!(f["protocol_version"], json!(protocol::PROTOCOL_VERSION));
    assert_eq!(f["methods"]["initialize"], protocol::INITIALIZE);
    assert_eq!(f["methods"]["session_open"], protocol::SESSION_OPEN);
    assert_eq!(f["methods"]["prompt"], protocol::PROMPT);
    assert_eq!(f["methods"]["cancel"], protocol::CANCEL);
    assert_eq!(f["methods"]["fork"], protocol::FORK);
    assert_eq!(f["methods"]["plan_usage"], protocol::PLAN_USAGE);
    assert_eq!(f["methods"]["shutdown"], protocol::SHUTDOWN);
    assert_eq!(f["methods"]["event"], protocol::EVENT);
    assert_eq!(
        f["methods"]["request_permission"],
        protocol::REQUEST_PERMISSION
    );
}

#[test]
fn prompt_error_codes_match_contract() {
    let errors = &fixture()["prompt_errors"];
    assert_eq!(errors["not_signed_in"], codes::NOT_SIGNED_IN);
    assert_eq!(errors["conversation_lost"], codes::CONVERSATION_LOST);
}

#[test]
fn initialize_contract_decodes_params_and_encodes_models() {
    let f = fixture();
    let params: InitializeParams =
        serde_json::from_value(f["initialize"]["request"].clone()).unwrap();
    assert_eq!(params.protocol_version, protocol::PROTOCOL_VERSION);

    let models = vec![Model {
        id: "sonnet".to_owned(),
        label: "Sonnet".to_owned(),
        context_window: None,
        resolved: Some("claude-sonnet-5".to_owned()),
    }];
    assert_eq!(
        serde_json::to_value(&models).unwrap(),
        f["initialize"]["response"]["models"]
    );
}

#[test]
fn plan_usage_contract_encodes_the_plan() {
    let f = fixture();
    let limit = |name: &str, used_percent, renews_at| Limit {
        name: name.to_owned(),
        used_percent,
        renews_at,
    };
    let plan = PlanUsage {
        name: "Max plan".to_owned(),
        limits: vec![
            limit("5 hours", 38, Some(1_798_839_600)),
            limit("Week", 62, None),
        ],
    };
    assert_eq!(
        serde_json::to_value(plan).unwrap(),
        f["plan_usage"]["response"]["plan"]
    );
}

#[test]
fn session_open_contract_decodes_mcp_servers_and_non_edit_tools() {
    let f = fixture();
    let params: SessionOpenParams =
        serde_json::from_value(f["session_open"]["request"].clone()).unwrap();
    assert_eq!(params.cwd, PathBuf::from("/work/task-1"));
    assert_eq!(params.model.as_deref(), Some("sonnet"));
    assert_eq!(params.resume_session_id, None);
    assert_eq!(
        params.capsule_context.as_deref(),
        Some("Goal: inspect repository")
    );
    assert_eq!(params.servers.len(), 1);
    assert!(params.servers.iter().all(McpServer::is_valid));

    let plan_rules = tools::unasked(
        &params.servers,
        Mode::Plan,
        BuildPermissionMode::AcceptEdits,
    );
    let plan_rules: Vec<&str> = plan_rules.split(',').collect();
    assert_eq!(plan_rules.len(), 14);
    for tool in ["list_files", "search_text", "propose_team"] {
        let expected = format!("mcp__ruvi-harness__{tool}");
        assert!(
            plan_rules.contains(&expected.as_str()),
            "missing {expected}"
        );
    }
    for edit in ["edit_slice", "edit_symbol", "create_file"] {
        let forbidden = format!("mcp__ruvi-harness__{edit}");
        assert!(
            !plan_rules.contains(&forbidden.as_str()),
            "unexpected {forbidden}"
        );
    }

    let without_mcp: SessionOpenParams =
        serde_json::from_value(f["session_open"]["request_without_mcp"].clone()).unwrap();
    assert_eq!(without_mcp.servers, Vec::new());

    let empty_tools: SessionOpenParams =
        serde_json::from_value(f["session_open"]["request_empty_non_edit_tools"].clone()).unwrap();
    assert_eq!(empty_tools.servers.len(), 1);
    assert!(empty_tools.servers[0].is_valid());
    assert_eq!(
        tools::unasked(
            &empty_tools.servers,
            Mode::Plan,
            BuildPermissionMode::AcceptEdits
        ),
        ""
    );
}

#[test]
fn prompt_contract_decodes_plan_and_build_params() {
    let f = fixture();
    let plan: PromptParams = serde_json::from_value(f["prompt"]["request_plan"].clone()).unwrap();
    assert_eq!(plan.session_id, "00000000-0000-4000-8000-000000000001");
    assert_eq!(plan.prompt, "Inspect the crate layout.");
    assert_eq!(plan.mode, PromptMode::Plan);

    let build: PromptParams = serde_json::from_value(f["prompt"]["request_build"].clone()).unwrap();
    assert_eq!(build.mode, PromptMode::Build);
    assert!(!build.extra_usage, "never without a yes");
    let paid = f["prompt"]["request_extra_usage"].clone();
    assert!(
        serde_json::from_value::<PromptParams>(paid)
            .unwrap()
            .extra_usage
    );
    assert_eq!(f["prompt"]["response"]["stopReason"], "end_turn");
}

#[test]
fn driver_events_contract_round_trips_present_and_absent_usage_and_quota() {
    let f = fixture();
    let expected = [
        (
            "text_delta",
            AgentEvent::TextDelta {
                text: "hello".to_owned(),
            },
        ),
        (
            "tool_call",
            AgentEvent::ToolCall {
                tool: "Read".to_owned(),
                summary: "src/main.rs".to_owned(),
            },
        ),
        (
            "usage_full",
            AgentEvent::Usage {
                input_tokens: Some(115),
                cached_input_tokens: None,
                output_tokens: Some(7),
                cost_micros: Some(12_346),
            },
        ),
        (
            "usage_partial",
            AgentEvent::Usage {
                input_tokens: Some(42),
                cached_input_tokens: None,
                output_tokens: None,
                cost_micros: None,
            },
        ),
        (
            "usage_cached",
            AgentEvent::Usage {
                input_tokens: Some(115),
                cached_input_tokens: Some(100),
                output_tokens: Some(7),
                cost_micros: Some(12_346),
            },
        ),
        (
            "usage_cost_only",
            AgentEvent::Usage {
                input_tokens: None,
                cached_input_tokens: None,
                output_tokens: None,
                cost_micros: Some(50_000),
            },
        ),
        (
            "usage_empty",
            AgentEvent::Usage {
                input_tokens: None,
                cached_input_tokens: None,
                output_tokens: None,
                cost_micros: None,
            },
        ),
        (
            "quota_exhausted",
            AgentEvent::QuotaExhausted(QuotaExhausted {
                provider_id: "claude".to_owned(),
                reason: "Claude Code five_hour limit reached".to_owned(),
                retry_after_secs: Some(300),
                http_status: Some(429),
                recoverable: true,
                extra_usage: true,
            }),
        ),
        (
            "completed",
            AgentEvent::Completed {
                stop_reason: "end_turn".to_owned(),
            },
        ),
    ];

    for (key, expected_event) in expected {
        let raw = f["events"][key].clone();
        let decoded: AgentEvent = serde_json::from_value(raw.clone())
            .unwrap_or_else(|err| panic!("failed to decode event {key}: {err}"));
        assert_eq!(decoded, expected_event, "mismatch for event {key}");
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            raw,
            "re-serialization mismatch for event {key}"
        );
    }
}

#[test]
fn request_permission_contract_has_expected_wire_fields() {
    let f = fixture();
    let req = &f["request_permission"]["request"];
    assert_eq!(req["sessionId"], "00000000-0000-4000-8000-000000000001");
    assert_eq!(req["tool"], "Edit");
    assert_eq!(req["summary"], "src/main.rs");
    assert_eq!(req["input"], json!({ "file_path": "src/main.rs" }));
    assert_eq!(req["toolUseId"], "tu-1");
    assert_eq!(
        f["request_permission"]["response_allow"]["decision"],
        "allow"
    );
    assert_eq!(f["request_permission"]["response_deny"]["decision"], "deny");
}
