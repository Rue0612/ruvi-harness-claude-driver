//! The daemon side of a running turn: cancel, shutdown and permission answers.

use std::io::Write;

use serde_json::{Value, json};

use super::{Pending, Turn};
use crate::events::AgentEvent;
use crate::rpc::{self, DecodeError, Incoming, Line, codes};
use crate::{protocol, tools, translate};

/// Decision value that allows a tool; anything else denies it.
const DECISION_ALLOW: &str = "allow";

/// Between two texts of the agent.
const PARAGRAPH: &str = "\n\n";

impl<W: Write> Turn<'_, '_, W> {
    pub(super) fn on_daemon(&mut self, line: Result<Line, String>) {
        let text = match line {
            Ok(Line::Text(text)) => text,
            Ok(Line::TooLarge) => return,
            Ok(Line::Eof) | Err(_) => {
                self.shut_down();
                return;
            }
        };
        match rpc::decode(&text) {
            Ok(Incoming::Response { id, outcome }) => self.on_permission_answer(&id, outcome),
            Ok(Incoming::Notification { method, params }) => match method.as_str() {
                protocol::CANCEL if targets(&params, self.session_id) => self.cancel(),
                protocol::SHUTDOWN => self.shut_down(),
                _ => {}
            },
            Ok(Incoming::Request { id, .. }) => {
                let _ = self
                    .ctx
                    .out
                    .respond_error(&id, codes::BUSY, "a prompt turn is running");
            }
            Err(DecodeError::Parse(msg)) => {
                let _ = self
                    .ctx
                    .out
                    .respond_error(&Value::Null, codes::PARSE_ERROR, &msg);
            }
            Err(DecodeError::Invalid(msg)) => {
                let _ = self
                    .ctx
                    .out
                    .respond_error(&Value::Null, codes::INVALID_REQUEST, &msg);
            }
        }
    }

    /// Kills Claude Code because the daemon is going away.
    fn shut_down(&mut self) {
        self.stop_now();
        self.stop = super::Stop::Shutdown;
    }

    /// Forwards a Claude Code permission prompt to the daemon, or refuses an
    /// edit of a Plan turn at once.
    pub(super) fn ask_daemon(
        &mut self,
        claude_request_id: String,
        tool: String,
        input: Value,
        tool_use_id: Option<&str>,
    ) {
        if tools::is_refused(&tool, self.mode) {
            let pending = Pending {
                claude_request_id,
                tool,
                input,
            };
            self.answer_claude(&pending, Err(tools::PLAN_REFUSAL.to_owned()));
            return;
        }
        let params = json!({
            "sessionId": self.session_id,
            "tool": tool,
            "summary": translate::summarize(&input, self.cwd),
            "input": input,
            "toolUseId": tool_use_id,
        });
        let pending = Pending {
            claude_request_id,
            tool,
            input,
        };
        if let Ok(id) = self.ctx.out.request(protocol::REQUEST_PERMISSION, &params) {
            self.pending.insert(id.to_string(), pending);
        } else {
            self.answer_claude(&pending, Err("the harness could not be asked".into()));
        }
    }

    fn on_permission_answer(&mut self, id: &Value, outcome: Result<Value, Value>) {
        let Some(pending) = self.pending.remove(&id.to_string()) else {
            return;
        };
        let decision = match outcome {
            Ok(result) if result["decision"].as_str() == Some(DECISION_ALLOW) => Ok(()),
            Ok(result) => Err(result["message"]
                .as_str()
                .unwrap_or("denied by the harness")
                .to_owned()),
            Err(error) => Err(error["message"].as_str().map_or_else(
                || "the harness gave no answer".to_owned(),
                |m| format!("the harness refused: {m}"),
            )),
        };
        self.answer_claude(&pending, decision);
    }

    /// Allows or denies a pending prompt in Claude Code.
    fn answer_claude(&mut self, pending: &Pending, decision: Result<(), String>) {
        let response = match decision {
            Ok(()) => json!({ "behavior": "allow", "updatedInput": pending.input }),
            Err(reason) => json!({
                "behavior": "deny",
                "message": format!("Permission to use {} was denied: {reason}", pending.tool),
            }),
        };
        let reply = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": pending.claude_request_id,
                "response": response,
            },
        });
        if self.send_to_claude(&reply).is_err() {
            self.stop_now();
        }
    }

    /// Tells the daemon what the agent did. Claude Code gives each text whole,
    /// and the daemon joins the ones that follow each other: a text right
    /// after another starts a new paragraph.
    pub(super) fn show(&mut self, events: Vec<AgentEvent>) {
        for mut event in events {
            let after_text = self.after_text;
            self.after_text = false;
            if let AgentEvent::TextDelta { text } = &mut event {
                self.after_text = true;
                if after_text {
                    text.insert_str(0, PARAGRAPH);
                }
            }
            self.emit(&event);
        }
    }

    pub(super) fn emit(&mut self, event: &AgentEvent) {
        if let Ok(params) = serde_json::to_value(event) {
            let _ = self.ctx.out.notify(protocol::EVENT, &params);
        }
    }
}

/// Whether a cancel names this session (or names none).
fn targets(params: &Value, session_id: &str) -> bool {
    params["sessionId"]
        .as_str()
        .is_none_or(|id| id == session_id)
}
