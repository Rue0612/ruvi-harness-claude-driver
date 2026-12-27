//! Translation of Claude Code's stream-json output into driver events.
//!
//! Claude Code adds message types and fields between versions, so unknown
//! types and fields are ignored rather than treated as errors.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::events::{AgentEvent, QuotaExhausted};

/// Longest tool-call summary sent to the daemon, in characters.
const MAX_SUMMARY_CHARS: usize = 120;
/// Tool input fields tried, in order, to summarize a tool call.
const SUMMARY_FIELDS: &[&str] = &[
    "command",
    "file_path",
    "notebook_path",
    "path",
    "pattern",
    "url",
    "query",
    "description",
];
/// HTTP status that means a rate or usage limit.
const HTTP_TOO_MANY_REQUESTS: u16 = 429;
/// Microdollars per US dollar.
const MICROS_PER_DOLLAR: f64 = 1_000_000.0;
/// `error` of the message Claude Code writes in the agent's place when nobody
/// is signed in, or the login ended.
const NOT_SIGNED_IN: &str = "authentication_failed";
/// `rate_limit_event` status that means the limit was hit.
const RATE_LIMIT_REJECTED: &str = "rejected";

/// The parts of a `result` message the driver acts on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnResult {
    /// Claude Code reported an error.
    pub is_error: bool,
    /// Final text or error message.
    pub text: String,
    /// HTTP status of a failed API call, when reported.
    pub api_error_status: Option<u16>,
    /// Why the turn ended (`terminal_reason`, falling back to `stop_reason`).
    pub stop_reason: Option<String>,
    /// Token and cost accounting.
    pub usage: Option<AgentEvent>,
}

/// One understood line from Claude Code.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// `system/init`: the session and tool list in effect.
    Init {
        /// Session id Claude Code is writing to.
        session_id: String,
        /// Tools offered to the model, when reported.
        tools: Option<Vec<String>>,
        /// Claude Code's release, when reported.
        version: Option<String>,
    },
    /// Events to forward to the daemon.
    Events(Vec<AgentEvent>),
    /// Anthropic takes no login that Claude Code has.
    NotSignedIn,
    /// A limit was hit.
    Quota(QuotaExhausted),
    /// Claude Code asks whether a tool may run.
    PermissionRequest {
        /// Control request id to answer.
        request_id: String,
        /// Tool name.
        tool: String,
        /// Tool input as Claude Code will run it.
        input: Value,
        /// Tool use id, when given.
        tool_use_id: Option<String>,
    },
    /// Another control request the driver does not serve.
    UnsupportedRequest {
        /// Control request id to answer with an error.
        request_id: String,
        /// Its subtype, for the error message.
        subtype: String,
    },
    /// Claude Code withdrew a control request.
    CancelRequest {
        /// Control request id that no longer needs an answer.
        request_id: String,
    },
    /// The turn's final message.
    Result(TurnResult),
    /// Nothing the driver acts on.
    Ignored,
}

/// Translates one stream-json value.
#[must_use]
pub fn translate(message: &Value, provider_id: &str) -> Output {
    match str_at(message, "type") {
        Some("system") if str_at(message, "subtype") == Some("init") => Output::Init {
            session_id: str_at(message, "session_id").unwrap_or_default().to_owned(),
            tools: message["tools"].as_array().and_then(|list| {
                list.iter()
                    .map(|tool| tool.as_str().map(str::to_owned))
                    .collect()
            }),
            version: str_at(message, "claude_code_version").map(str::to_owned),
        },
        Some("assistant") if str_at(message, "error") == Some(NOT_SIGNED_IN) => Output::NotSignedIn,
        Some("assistant") => Output::Events(assistant_events(&message["message"]["content"])),
        Some("rate_limit_event") => rate_limit(&message["rate_limit_info"], provider_id),
        Some("control_request") => control_request(message),
        Some("control_cancel_request") => {
            str_at(message, "request_id").map_or(Output::Ignored, |id| Output::CancelRequest {
                request_id: id.to_owned(),
            })
        }
        Some("result") => Output::Result(turn_result(message)),
        _ => Output::Ignored,
    }
}

/// The quota event for a failed result, if its status says a limit was hit.
#[must_use]
pub fn quota_from_result(result: &TurnResult, provider_id: &str) -> Option<QuotaExhausted> {
    (result.is_error && result.api_error_status == Some(HTTP_TOO_MANY_REQUESTS)).then(|| {
        QuotaExhausted {
            provider_id: provider_id.to_owned(),
            reason: result.text.clone(),
            retry_after_secs: None,
            http_status: result.api_error_status,
            recoverable: true,
        }
    })
}

fn assistant_events(content: &Value) -> Vec<AgentEvent> {
    let Some(blocks) = content.as_array() else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| match str_at(block, "type") {
            Some("text") => str_at(block, "text")
                .filter(|text| !text.is_empty())
                .map(|text| AgentEvent::TextDelta {
                    text: text.to_owned(),
                }),
            Some("tool_use") => Some(AgentEvent::ToolCall {
                tool: sanitize(str_at(block, "name").unwrap_or("tool")),
                summary: summarize(&block["input"]),
            }),
            _ => None,
        })
        .collect()
}

fn rate_limit(info: &Value, provider_id: &str) -> Output {
    if str_at(info, "status") != Some(RATE_LIMIT_REJECTED) {
        return Output::Ignored;
    }
    let kind = str_at(info, "rateLimitType").unwrap_or("usage");
    let retry_after_secs = info["resetsAt"].as_u64().map(|reset| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        reset.saturating_sub(now)
    });
    Output::Quota(QuotaExhausted {
        provider_id: provider_id.to_owned(),
        reason: format!("Claude Code {kind} limit reached"),
        retry_after_secs,
        http_status: None,
        recoverable: true,
    })
}

fn control_request(message: &Value) -> Output {
    let Some(request_id) = str_at(message, "request_id") else {
        return Output::Ignored;
    };
    let request = &message["request"];
    let subtype = str_at(request, "subtype").unwrap_or_default();
    if subtype == "can_use_tool" {
        Output::PermissionRequest {
            request_id: request_id.to_owned(),
            tool: str_at(request, "tool_name").unwrap_or_default().to_owned(),
            input: request["input"].clone(),
            tool_use_id: str_at(request, "tool_use_id").map(str::to_owned),
        }
    } else {
        Output::UnsupportedRequest {
            request_id: request_id.to_owned(),
            subtype: subtype.to_owned(),
        }
    }
}

fn turn_result(message: &Value) -> TurnResult {
    let usage = &message["usage"];
    let input_tokens = sum_tokens(
        usage,
        &[
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ],
    );
    let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
    let cost_micros = cost_micros(message["total_cost_usd"].as_f64());
    let usage_event = (input_tokens.is_some() || output_tokens.is_some() || cost_micros.is_some())
        .then_some(AgentEvent::Usage {
            input_tokens,
            output_tokens,
            cost_micros,
        });
    TurnResult {
        is_error: message["is_error"].as_bool().unwrap_or(false),
        text: str_at(message, "result").unwrap_or_default().to_owned(),
        api_error_status: message["api_error_status"]
            .as_u64()
            .and_then(|s| u16::try_from(s).ok()),
        stop_reason: str_at(message, "terminal_reason")
            .or_else(|| str_at(message, "stop_reason"))
            .map(str::to_owned),
        usage: usage_event,
    }
}

fn sum_tokens(usage: &Value, keys: &[&str]) -> Option<u64> {
    let mut total: Option<u64> = None;
    for key in keys {
        if let Some(n) = usage.get(*key).and_then(Value::as_u64) {
            total = Some(total.unwrap_or(0).saturating_add(n));
        }
    }
    total
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is finite, non-negative and rounded; u64 microdollars cannot overflow for any real cost"
)]
fn cost_micros(dollars: Option<f64>) -> Option<u64> {
    match dollars {
        Some(d) if d.is_finite() && d >= 0.0 => Some((d * MICROS_PER_DOLLAR).round() as u64),
        _ => None,
    }
}

/// A one-line summary of a tool call's input.
#[must_use]
pub fn summarize(input: &Value) -> String {
    SUMMARY_FIELDS
        .iter()
        .find_map(|key| str_at(input, key))
        .map(sanitize)
        .unwrap_or_default()
}

/// Replaces control characters with spaces and caps the length.
fn sanitize(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_SUMMARY_CHARS)
        .collect();
    if text.chars().count() > MAX_SUMMARY_CHARS {
        out.push('…');
    }
    out
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
