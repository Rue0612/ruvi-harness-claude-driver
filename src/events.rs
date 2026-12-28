//! Events the driver streams to `ruvi-harnessd` during `driver/prompt`.
//!
//! These mirror `AgentEvent` and `QuotaExhaustedEvent` in
//! `ruvi-harnessd::backend` (driver protocol v1): the same serde tag, field
//! names and casing, so the daemon can decode them unchanged.

use serde::{Deserialize, Serialize};

/// Structured quota or rate-limit signal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaExhausted {
    /// Provider whose quota ran out.
    pub provider_id: String,
    /// Human-readable explanation.
    pub reason: String,
    /// Seconds to wait before retrying, when known.
    #[serde(default)]
    pub retry_after_secs: Option<u64>,
    /// Upstream HTTP status, when known.
    #[serde(default)]
    pub http_status: Option<u16>,
    /// Whether waiting on the same provider can recover.
    pub recoverable: bool,
    /// The account can go on now with extra usage, which costs money.
    #[serde(default)]
    pub extra_usage: bool,
}

/// One streamed or terminal event of a prompt turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Token and cost accounting for the turn. An absent figure is unknown,
    /// not zero.
    Usage {
        /// Input tokens consumed, with those read again from a cache.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        /// How many of the input tokens were read again from the cache. The
        /// harness counts them in no token limit (its decision `0094`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cached_input_tokens: Option<u64>,
        /// Output tokens generated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        /// Estimated cost in USD microdollars.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_micros: Option<u64>,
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
            extra_usage: false,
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
                "extra_usage": false,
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

    #[test]
    fn usage_omits_absent_fields_and_round_trips() {
        let partial = AgentEvent::Usage {
            input_tokens: Some(42),
            cached_input_tokens: None,
            output_tokens: None,
            cost_micros: None,
        };
        let wire = serde_json::to_value(&partial).unwrap();
        assert_eq!(wire, json!({ "type": "usage", "input_tokens": 42 }));
        assert_eq!(serde_json::from_value::<AgentEvent>(wire).unwrap(), partial);

        let empty = AgentEvent::Usage {
            input_tokens: None,
            cached_input_tokens: None,
            output_tokens: None,
            cost_micros: None,
        };
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            json!({ "type": "usage" })
        );
    }
}
