//! Events the driver streams to `ruvi-harnessd` during `driver/prompt`.
//!
//! These mirror `AgentEvent` and `QuotaExhaustedEvent` in
//! `ruvi-harnessd::backend` (driver protocol v1): the same serde tag, field
//! names and casing, so the daemon can decode them unchanged.

use serde::Serialize;

/// Structured quota or rate-limit signal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QuotaExhausted {
    /// Provider whose quota ran out.
    pub provider_id: String,
    /// Human-readable explanation.
    pub reason: String,
    /// Seconds to wait before retrying, when known.
    pub retry_after_secs: Option<u64>,
    /// Upstream HTTP status, when known.
    pub http_status: Option<u16>,
    /// Whether waiting on the same provider can recover.
    pub recoverable: bool,
}

/// One streamed or terminal event of a prompt turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Assistant output text.
    TextDelta {
        /// Emitted text fragment.
        text: String,
    },
    /// Tool invocation observed during the turn.
    ToolCall {
        /// Tool name.
        tool: String,
        /// Short, sanitized summary of the call.
        summary: String,
    },
    /// Token and cost accounting for the turn.
    Usage {
        /// Input tokens consumed.
        input_tokens: u64,
        /// Output tokens generated.
        output_tokens: u64,
        /// Estimated cost in USD microdollars.
        cost_micros: u64,
    },
    /// Provider quota or rate limit was hit.
    QuotaExhausted(QuotaExhausted),
    /// Turn finished.
    Completed {
        /// Stop reason reported for the turn.
        stop_reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The daemon decodes events with `#[serde(tag = "type")]`; a newtype
    /// variant must flatten its fields next to the tag.
    #[test]
    fn quota_event_flattens_next_to_its_tag() {
        let event = AgentEvent::QuotaExhausted(QuotaExhausted {
            provider_id: "claude".into(),
            reason: "limit".into(),
            retry_after_secs: Some(5),
            http_status: Some(429),
            recoverable: true,
        });
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({
                "type": "quota_exhausted",
                "provider_id": "claude",
                "reason": "limit",
                "retry_after_secs": 5,
                "http_status": 429,
                "recoverable": true,
            })
        );
    }

    #[test]
    fn text_delta_uses_snake_case_tag() {
        let event = AgentEvent::TextDelta { text: "hi".into() };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({ "type": "text_delta", "text": "hi" })
        );
    }
}
