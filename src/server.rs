//! The driver's main loop: serves `driver/*` requests from `ruvi-harnessd`.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::claude_cmd::{self, Mode, SessionFlag, TurnSpec};
use crate::cost::CostMeter;
use crate::inbox::Input;
use crate::options::Options;
use crate::rpc::{self, DecodeError, Incoming, Line, Outbox, codes};
use crate::tools::McpServer;
use crate::turn::{self, TurnCtx, TurnEnd, TurnRequest};
use crate::{plan_usage, probe, protocol, session_id};

/// A session the daemon opened.
struct Session {
    cwd: PathBuf,
    model: Option<String>,
    /// Claude Code already has this session on disk (resume, not create).
    started: bool,
    /// `TaskCapsule` text to put before the first prompt.
    capsule_context: Option<String>,
    /// The harness's MCP servers.
    servers: Vec<McpServer>,
    cost: CostMeter,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitializeParams {
    pub(crate) protocol_version: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionOpenParams {
    pub(crate) cwd: PathBuf,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) resume_session_id: Option<String>,
    #[serde(default)]
    pub(crate) capsule_context: Option<String>,
    /// The daemon writes this one in snake case.
    #[serde(default, rename = "mcp_servers")]
    pub(crate) servers: Vec<McpServer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PromptParams {
    pub(crate) session_id: String,
    pub(crate) prompt: String,
    pub(crate) mode: PromptMode,
    /// Image files sent with the prompt, where the sandbox can read them.
    #[serde(default)]
    pub(crate) images: Vec<PathBuf>,
    /// The user said yes to extra usage, which costs money.
    #[serde(default)]
    pub(crate) extra_usage: bool,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PromptMode {
    Plan,
    Build,
}

/// Whether the loop should keep going after a message.
enum Flow {
    Continue,
    Exit,
}

/// The driver state.
pub struct Driver<W: Write> {
    options: Options,
    out: Outbox<W>,
    inbox: Receiver<Input>,
    inbox_tx: SyncSender<Input>,
    sessions: HashMap<String, Session>,
}

impl<W: Write> Driver<W> {
    /// Creates a driver writing to `out` and reading from `inbox`, whose
    /// sender the daemon reader thread already holds a clone of.
    pub fn new(
        options: Options,
        out: W,
        inbox: Receiver<Input>,
        inbox_tx: SyncSender<Input>,
    ) -> Self {
        Self {
            options,
            out: Outbox::new(out),
            inbox,
            inbox_tx,
            sessions: HashMap::new(),
        }
    }

    /// Serves until the daemon closes stdin or sends `driver/shutdown`.
    pub fn run(&mut self) {
        while let Ok(input) = self.inbox.recv() {
            let Input::Daemon(line) = input else {
                // Leftover output of a finished turn's process.
                continue;
            };
            let text = match line {
                Ok(Line::Text(text)) => text,
                Ok(Line::TooLarge) => continue,
                Ok(Line::Eof) | Err(_) => return,
            };
            if matches!(self.on_line(&text), Flow::Exit) {
                return;
            }
        }
    }

    fn on_line(&mut self, text: &str) -> Flow {
        match rpc::decode(text) {
            Ok(Incoming::Request { id, method, params }) => self.on_request(&id, &method, params),
            Ok(Incoming::Notification { method, .. }) if method == protocol::SHUTDOWN => Flow::Exit,
            // A cancel with no turn running, or a late permission answer.
            Ok(Incoming::Notification { .. } | Incoming::Response { .. }) => Flow::Continue,
            Err(DecodeError::Parse(msg)) => {
                self.reply_error(&Value::Null, codes::PARSE_ERROR, &msg)
            }
            Err(DecodeError::Invalid(msg)) => {
                self.reply_error(&Value::Null, codes::INVALID_REQUEST, &msg)
            }
        }
    }

    fn on_request(&mut self, id: &Value, method: &str, params: Value) -> Flow {
        let answer = match method {
            protocol::INITIALIZE => parse(params).and_then(|p| self.initialize(&p)),
            protocol::SESSION_OPEN => parse(params).and_then(|p| self.session_open(p)),
            protocol::PROMPT => match parse(params) {
                Ok(p) => return self.prompt(id, p),
                Err(err) => Err(err),
            },
            protocol::PLAN_USAGE => self.plan_usage(),
            protocol::FORK => Err((
                codes::METHOD_NOT_FOUND,
                "this driver does not fork sessions".into(),
            )),
            _ => Err((
                codes::METHOD_NOT_FOUND,
                format!("unknown method `{method}`"),
            )),
        };
        match answer {
            Ok(result) => {
                let _ = self.out.respond(id, &result);
                Flow::Continue
            }
            Err((code, message)) => self.reply_error(id, code, &message),
        }
    }

    fn initialize(&self, params: &InitializeParams) -> Result<Value, (i64, String)> {
        if params.protocol_version != protocol::PROTOCOL_VERSION {
            return Err((
                codes::INVALID_PARAMS,
                format!(
                    "protocol version {} (this driver speaks {})",
                    params.protocol_version,
                    protocol::PROTOCOL_VERSION
                ),
            ));
        }
        let cwd = std::env::current_dir().map_err(|err| (codes::CLAUDE_ERROR, err.to_string()))?;
        let caps = probe::run(&self.options, &cwd).map_err(|err| (codes::CLAUDE_ERROR, err))?;
        eprintln!(
            "ruvi-harness-claude-driver: using Claude Code {}",
            caps.version
        );
        Ok(json!({
            "protocolVersion": protocol::PROTOCOL_VERSION,
            "models": caps.models,
            "supportsFork": false,
            "supportsRollback": false,
            "supportsQuotaSignals": true,
            "supportsImages": true,
            "supportsPlanUsage": true,
        }))
    }

    fn plan_usage(&self) -> Result<Value, (i64, String)> {
        let cwd = std::env::current_dir().map_err(|err| (codes::CLAUDE_ERROR, err.to_string()))?;
        let plan =
            plan_usage::ask(&self.options, &cwd).map_err(|err| (codes::CLAUDE_ERROR, err))?;
        Ok(json!({ "plan": plan }))
    }

    fn session_open(&mut self, params: SessionOpenParams) -> Result<Value, (i64, String)> {
        if !params.cwd.is_dir() {
            return Err((
                codes::INVALID_PARAMS,
                format!("cwd {} is not a directory", params.cwd.display()),
            ));
        }
        if let Some(model) = params.model.as_deref()
            && !claude_cmd::valid_model_name(model)
        {
            return Err((
                codes::INVALID_PARAMS,
                "model must be a valid model identifier".into(),
            ));
        }
        if !params.servers.iter().all(McpServer::is_valid) {
            return Err((
                codes::INVALID_PARAMS,
                "an MCP server needs a plain name, an absolute command, and plain tool names"
                    .into(),
            ));
        }
        let (id, started) = match params.resume_session_id {
            Some(id) if session_id::is_uuid(&id) => (id, true),
            Some(_) => {
                return Err((
                    codes::INVALID_PARAMS,
                    "resumeSessionId must be a UUID".into(),
                ));
            }
            None => (
                session_id::new_v4().map_err(|err| (codes::CLAUDE_ERROR, err.to_string()))?,
                false,
            ),
        };
        // A session opened again, as for another model, keeps what it already
        // counted: Claude Code restores the total it had spent.
        let cost = self.sessions.get(&id).map(|open| open.cost.clone());
        let session = Session {
            cwd: params.cwd,
            model: params.model,
            started,
            capsule_context: params.capsule_context.filter(|c| !c.trim().is_empty()),
            servers: params.servers,
            cost: cost
                .unwrap_or_else(|| CostMeter::of_session(&id, std::env::home_dir().as_deref())),
        };
        self.sessions.insert(id.clone(), session);
        Ok(json!({ "sessionId": id }))
    }

    fn prompt(&mut self, id: &Value, params: PromptParams) -> Flow {
        let Some(session) = self.sessions.get_mut(&params.session_id) else {
            return self.reply_error(id, codes::INVALID_PARAMS, "unknown sessionId");
        };
        let prompt = match session.capsule_context.as_deref() {
            Some(context) => format!("{context}\n\n{}", params.prompt),
            None => params.prompt,
        };
        let session_flag = if session.started {
            SessionFlag::Resume(&params.session_id)
        } else {
            SessionFlag::Create(&params.session_id)
        };
        let request = TurnRequest {
            session_id: &params.session_id,
            cwd: &session.cwd,
            spec: TurnSpec {
                session: session_flag,
                model: session.model.as_deref(),
                mode: match params.mode {
                    PromptMode::Plan => Mode::Plan,
                    PromptMode::Build => Mode::Build,
                },
                servers: &session.servers,
            },
            prompt: &prompt,
            images: &params.images,
            extra_usage: params.extra_usage,
        };
        let mut ctx = TurnCtx {
            options: &self.options,
            out: &mut self.out,
            inbox: &self.inbox,
            inbox_tx: &self.inbox_tx,
            cost: &mut session.cost,
        };
        let end = turn::run(&mut ctx, &request);
        // Claude Code stores a session as soon as its turn starts, and then
        // refuses to create that id again, also when the turn failed or was
        // cancelled. A turn that ended before that is created again.
        let answered = matches!(&end, TurnEnd::Finished(reason) if reason != turn::STOP_CANCELLED);
        if !session.started
            && (answered
                || session_id::may_be_stored(&params.session_id, std::env::home_dir().as_deref()))
        {
            session.started = true;
            session.capsule_context = None;
        }
        match end {
            TurnEnd::Finished(stop_reason) => {
                let _ = self.out.respond(id, &json!({ "stopReason": stop_reason }));
                Flow::Continue
            }
            TurnEnd::Failed(message) => self.reply_error(id, codes::CLAUDE_ERROR, &message),
            TurnEnd::NotSignedIn(message) => self.reply_error(id, codes::NOT_SIGNED_IN, &message),
            TurnEnd::ConversationLost(message) => {
                self.reply_error(id, codes::CONVERSATION_LOST, &message)
            }
            TurnEnd::Shutdown => Flow::Exit,
        }
    }

    fn reply_error(&mut self, id: &Value, code: i64, message: &str) -> Flow {
        let _ = self.out.respond_error(id, code, message);
        Flow::Continue
    }
}

fn parse<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, (i64, String)> {
    serde_json::from_value(params).map_err(|err| (codes::INVALID_PARAMS, err.to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::inbox::MAX_PENDING_RPC_FRAMES;

    fn test_driver() -> Driver<Vec<u8>> {
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING_RPC_FRAMES);
        Driver::new(Options::default(), Vec::new(), rx, tx)
    }

    fn open_with_model(
        driver: &mut Driver<Vec<u8>>,
        model: Option<&str>,
    ) -> Result<Value, (i64, String)> {
        driver.session_open(SessionOpenParams {
            cwd: std::env::temp_dir(),
            model: model.map(str::to_owned),
            resume_session_id: None,
            capsule_context: None,
            servers: Vec::new(),
        })
    }

    /// Invalid `--model` values (flag injection, empty string, whitespace,
    /// control chars) are rejected at `session_open` with `INVALID_PARAMS`.
    #[test]
    fn session_open_rejects_invalid_model_names() {
        let mut driver = test_driver();
        for bad in [
            "--dangerously-skip-permissions",
            "-x",
            "",
            "sonnet --help",
            "sonnet\n",
            "sonnet\0",
        ] {
            let err = open_with_model(&mut driver, Some(bad));
            assert!(
                matches!(err, Err((codes::INVALID_PARAMS, _))),
                "expected INVALID_PARAMS for model {bad:?}, got {err:?}",
            );
        }
        assert!(driver.sessions.is_empty());
    }

    #[test]
    fn session_open_accepts_valid_or_omitted_model() {
        let mut driver = test_driver();
        assert!(open_with_model(&mut driver, None).is_ok());
        assert!(open_with_model(&mut driver, Some("claude-sonnet-4-5-20250929")).is_ok());
        assert_eq!(driver.sessions.len(), 2);
    }

    /// Opening a session again, as for another model, must not count what it
    /// had spent a second time.
    #[test]
    fn a_session_opened_again_keeps_its_cost() {
        let mut driver = test_driver();
        let opened = open_with_model(&mut driver, Some("sonnet")).unwrap();
        let id = opened["sessionId"].as_str().unwrap().to_owned();
        let version = Some("2.1.346");
        let meter = |driver: &mut Driver<Vec<u8>>, total| {
            let session = driver.sessions.get_mut(&id).unwrap();
            session.cost.turn_cost(total, version)
        };
        assert_eq!(meter(&mut driver, Some(100)), Some(100));

        let again = driver.session_open(SessionOpenParams {
            cwd: std::env::temp_dir(),
            model: Some("opus".to_owned()),
            resume_session_id: Some(id.clone()),
            capsule_context: None,
            servers: Vec::new(),
        });
        assert!(again.is_ok());
        assert_eq!(meter(&mut driver, Some(130)), Some(30));
    }
}
