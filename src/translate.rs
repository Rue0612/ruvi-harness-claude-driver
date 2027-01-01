//! Translation of Claude Code's stream-json output into driver events.
//!
//! Claude Code adds message types and fields between versions, so unknown
//! types and fields are ignored rather than treated as errors.

use std::time::{SystemTime, UNIX_EPOCH};

use std::path::Path;

use serde_json::Value;

use crate::events::{AgentEvent, QuotaExhausted};

/// Longest tool-call summary sent to the daemon, in characters.
const MAX_SUMMARY_CHARS: usize = 120;
/// The tool input fields that hold one path.
const PATH_FIELDS: [&str; 3] = ["file_path", "notebook_path", "path"];
/// Tool input fields tried, in order, to summarize a tool call.
const SUMMARY_FIELDS: &[&str] = &[
    "command",
    PATH_FIELDS[0],
    PATH_FIELDS[1],
    PATH_FIELDS[2],
    "pattern",
    "url",
    "query",
    "description",
];
/// Claude Code's count of the input tokens read again from the cache.
const CACHE_READ: &str = "cache_read_input_tokens";
/// HTTP status that means a rate or usage limit.
const HTTP_TOO_MANY_REQUESTS: u16 = 429;
/// `api_error` of a failure because the plan ran out. Another failure with
/// that status is a server that is busy for a moment.
const PLAN_RAN_OUT: &str = "usage_limit_reached";
/// `error` of the message Claude Code writes in the agent's place when a
/// limit stopped it.
const LIMITED: &str = "rate_limit";
/// Microdollars per US dollar.
const MICROS_PER_DOLLAR: f64 = 1_000_000.0;
/// `error` of the message Claude Code writes in the agent's place when nobody
/// is signed in, or the login ended.
const NOT_SIGNED_IN: &str = "authentication_failed";
/// `startup_failure_reason` when the conversation to go on with is not on
/// disk, or its file has none in it.
const NOTHING_TO_RESUME: &str = "resume_target_not_found";
/// How the `terminal_reason` of an interrupted turn starts.
const ABORTED_START: &str = "aborted";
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
    /// What kind of failure that was, when reported.
    pub api_error: Option<String>,
    /// Why the turn ended (`terminal_reason`, falling back to `stop_reason`).
    pub stop_reason: Option<String>,
    /// The turn did not start, because the conversation is gone.
    pub conversation_lost: bool,
    /// Token and cost accounting.
    pub usage: Option<AgentEvent>,
}

impl TurnResult {
    /// Whether an interrupt ended the turn before its own end.
    #[must_use]
    pub fn was_aborted(&self) -> bool {
        let reason = self.stop_reason.as_deref().unwrap_or_default();
        self.is_error || reason.starts_with(ABORTED_START)
    }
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
    /// The plan ran out. With `paid`, Claude Code goes on with extra usage.
    Quota {
        /// What the daemon is told.
        quota: QuotaExhausted,
        /// This request already cost money.
        paid: bool,
    },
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

/// Translates one stream-json value of a turn that runs in `cwd`.
#[must_use]
pub fn translate(message: &Value, provider_id: &str, cwd: &Path) -> Output {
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
        // The result says it too, and these are not the agent's words.
        Some("assistant") if str_at(message, "error") == Some(LIMITED) => Output::Ignored,
        Some("assistant") => Output::Events(assistant_events(&message["message"]["content"], cwd)),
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

/// The quota event for a failed result, if it says that the plan ran out.
#[must_use]
pub fn quota_from_result(result: &TurnResult, provider_id: &str) -> Option<QuotaExhausted> {
    is_plan_over(result).then(|| QuotaExhausted {
        provider_id: provider_id.to_owned(),
        reason: result.text.clone(),
        retry_after_secs: None,
        http_status: result.api_error_status,
        recoverable: true,
        extra_usage: false,
    })
}

/// Whether a turn failed because the plan ran out. A release that doesn't say
/// which failure it was counts as such.
#[must_use]
pub fn is_plan_over(result: &TurnResult) -> bool {
    let kind = result.api_error.as_deref();
    result.is_error
        && result.api_error_status == Some(HTTP_TOO_MANY_REQUESTS)
        && kind.is_none_or(|kind| kind == PLAN_RAN_OUT)
}

fn assistant_events(content: &Value, cwd: &Path) -> Vec<AgentEvent> {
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
                summary: summarize(&block["input"], cwd),
            }),
            _ => None,
        })
        .collect()
}

fn rate_limit(info: &Value, provider_id: &str) -> Output {
    if str_at(info, "status") != Some(RATE_LIMIT_REJECTED) {
        return Output::Ignored;
    }
    // Without a limit's name, the server is only busy for a moment.
    let Some(kind) = str_at(info, "rateLimitType") else {
        return Output::Ignored;
    };
    let paid = info["isUsingOverage"] == true;
    let retry_after_secs = info["resetsAt"].as_u64().map(|reset| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        reset.saturating_sub(now)
    });
    Output::Quota {
        quota: QuotaExhausted {
            provider_id: provider_id.to_owned(),
            reason: format!("Claude Code {kind} limit reached"),
            retry_after_secs,
            http_status: None,
            recoverable: true,
            extra_usage: paid,
        },
        paid,
    }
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
        &["input_tokens", "cache_creation_input_tokens", CACHE_READ],
    );
    let cached_input_tokens = usage.get(CACHE_READ).and_then(Value::as_u64);
    let output_tokens = usage.get("output_tokens").and_then(Value::as_u64);
    let cost_micros = cost_micros(message["total_cost_usd"].as_f64());
    let usage_event = (input_tokens.is_some() || output_tokens.is_some() || cost_micros.is_some())
        .then_some(AgentEvent::Usage {
            input_tokens,
            cached_input_tokens,
            output_tokens,
            cost_micros,
        });
    TurnResult {
        is_error: message["is_error"].as_bool().unwrap_or(false),
        text: str_at(message, "result").map_or_else(|| startup_errors(message), str::to_owned),
        api_error_status: message["api_error_status"]
            .as_u64()
            .and_then(|s| u16::try_from(s).ok()),
        api_error: str_at(message, "api_error").map(str::to_owned),
        stop_reason: str_at(message, "terminal_reason")
            .or_else(|| str_at(message, "stop_reason"))
            .map(str::to_owned),
        conversation_lost: str_at(message, "startup_failure_reason") == Some(NOTHING_TO_RESUME),
        usage: usage_event,
    }
}

/// Why Claude Code could not start the turn. It then leaves `result` out, as
/// when the conversation to continue is no longer on disk.
fn startup_errors(message: &Value) -> String {
    let errors = message["errors"].as_array().into_iter().flatten();
    let errors: Vec<&str> = errors.filter_map(Value::as_str).collect();
    errors.join("\n")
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

/// A one-line summary of a tool call's input. A file in `cwd` is named from
/// there: a worktree's own path is so long that the cut would leave no name.
#[must_use]
pub fn summarize(input: &Value, cwd: &Path) -> String {
    let field = SUMMARY_FIELDS
        .iter()
        .find_map(|key| Some((*key, str_at(input, key)?)));
    let Some((key, text)) = field else {
        return String::new();
    };
    let inside = PATH_FIELDS
        .contains(&key)
        .then(|| Path::new(text).strip_prefix(cwd).ok()?.to_str())
        .flatten()
        .filter(|inside| !inside.is_empty());
    sanitize(inside.unwrap_or(text))
}

/// Replaces control characters with spaces and caps the length.
pub(crate) fn sanitize(text: &str) -> String {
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
