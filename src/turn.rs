//! One prompt turn: a Claude Code process from the user message to `result`.
//!
//! Each turn starts a fresh `claude -p` process on the session (`--session-id`
//! the first time, `--resume` after), so a crash or a stuck process never
//! outlives its turn. While it runs, the driver keeps serving the daemon:
//! `driver/cancel` interrupts Claude Code, and each permission prompt becomes
//! a `driver/request_permission` request to the daemon. Any answer other than
//! an explicit allow, including an error, denies the tool (fail closed).

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::claude_cmd::{self, Mode, TurnSpec};
use crate::content;
use crate::cost::CostMeter;
use crate::events::{AgentEvent, QuotaExhausted};
use crate::inbox::{self, Input};
use crate::options::Options;
use crate::rpc::{Line, Outbox};
use crate::stderr_capture::{
    STDERR_DRAIN_TIMEOUT, StderrCapture, format_unexpected_exit, spawn_error,
};
use crate::tools::{self, McpServer};
use crate::translate::{self, Output, TurnResult};

#[path = "turn_daemon.rs"]
mod daemon;

/// Time Claude Code gets to stop after an interrupt before it is killed.
const INTERRUPT_GRACE: Duration = Duration::from_secs(10);
/// Time Claude Code gets to exit after its `result` before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// Poll step while waiting for the process to exit.
const EXIT_POLL: Duration = Duration::from_millis(20);
/// Stop reason reported for a cancelled turn.
pub(crate) const STOP_CANCELLED: &str = "cancelled";
/// Stop reason reported when a limit ended the turn.
const STOP_QUOTA: &str = "quota_exhausted";
/// Stop reason used when Claude Code reports none.
const STOP_DEFAULT: &str = "end_turn";

/// Tags each turn's process output; starts above the probe's tag.
static NEXT_TURN: AtomicU64 = AtomicU64::new(1);

/// Shared handles a turn needs from the driver.
pub struct TurnCtx<'a, W: Write> {
    /// Driver settings.
    pub options: &'a Options,
    /// Writer toward the daemon.
    pub out: &'a mut Outbox<W>,
    /// The driver's single input queue.
    pub inbox: &'a Receiver<Input>,
    /// Sender for the Claude Code reader thread.
    pub inbox_tx: &'a SyncSender<Input>,
    /// What this session has already reported as spent.
    pub cost: &'a mut CostMeter,
}

/// What to run.
pub struct TurnRequest<'a> {
    /// Session id, shared by the daemon and Claude Code.
    pub session_id: &'a str,
    /// Working directory (the agent's worktree).
    pub cwd: &'a Path,
    /// Command-line choices for this turn.
    pub spec: TurnSpec<'a>,
    /// User message text.
    pub prompt: &'a str,
    /// Image files sent with it.
    pub images: &'a [PathBuf],
    /// The user said yes to extra usage, which costs money.
    pub extra_usage: bool,
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnEnd {
    /// Answer `driver/prompt` with this stop reason.
    Finished(String),
    /// Answer `driver/prompt` with this error message.
    Failed(String),
    /// The same, because the user must sign in first.
    NotSignedIn(String),
    /// The same: Claude Code lost the conversation. It read and spent nothing.
    ConversationLost(String),
    /// The daemon closed or asked for shutdown; exit after cleanup.
    Shutdown,
}

/// A permission question forwarded to the daemon.
struct Pending {
    claude_request_id: String,
    tool: String,
    input: Value,
}

/// Whether the Claude Code process was stopped early, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Still running; the turn ends when its output closes.
    Running,
    /// Killed by the driver; the turn ends now.
    Killed,
    /// Killed because the daemon is going away; the driver exits after.
    Shutdown,
}

/// Whether Claude Code could use its login.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Login {
    Works,
    /// It ended, or nobody is signed in.
    Ended,
}

/// Who had Claude Code interrupted.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Interrupt {
    Nobody,
    /// The driver: going on costs money, and nobody said yes.
    ForMoney,
    User,
}

struct Turn<'a, 'w, W: Write> {
    ctx: &'a mut TurnCtx<'w, W>,
    session_id: &'a str,
    /// Where Claude Code runs.
    cwd: &'a Path,
    mode: Mode,
    servers: &'a [McpServer],
    /// Claude Code reported its tools and all are on the list.
    tools_checked: bool,
    id: u64,
    child: Child,
    stdin: Option<ChildStdin>,
    stderr: Option<StderrCapture>,
    exit_status: Option<ExitStatus>,
    pending: HashMap<String, Pending>,
    result: Option<TurnResult>,
    /// The plan ran out during the turn.
    quota: Option<QuotaExhausted>,
    extra_usage: bool,
    login: Login,
    interrupt: Interrupt,
    stop: Stop,
    failure: Option<String>,
    deadline: Option<Instant>,
    /// Claude Code's release, from `system/init`.
    version: Option<String>,
    /// The last event was text.
    after_text: bool,
}

/// Runs one turn to its end.
pub fn run<W: Write>(ctx: &mut TurnCtx<'_, W>, request: &TurnRequest<'_>) -> TurnEnd {
    let content = match content::of_turn(request.prompt, request.spec.mode, request.images) {
        Ok(content) => content,
        Err(err) => {
            return TurnEnd::Failed(format!("could not send the prompt to Claude Code: {err}"));
        }
    };
    let args = claude_cmd::turn_args(ctx.options, &request.spec);
    let mut cmd = claude_cmd::command(ctx.options, &args, request.cwd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return TurnEnd::Failed(spawn_error(&ctx.options.claude, &err)),
    };
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return TurnEnd::Failed("Claude Code started without pipes".into());
    };
    let stderr = StderrCapture::spawn(stderr);
    let id = NEXT_TURN.fetch_add(1, Ordering::Relaxed);
    inbox::spawn_claude_reader(stdout, ctx.inbox_tx.clone(), id);
    let mut turn = Turn {
        ctx,
        session_id: request.session_id,
        cwd: request.cwd,
        mode: request.spec.mode,
        servers: request.spec.servers,
        tools_checked: false,
        id,
        child,
        stdin: Some(stdin),
        stderr: Some(stderr),
        exit_status: None,
        pending: HashMap::new(),
        result: None,
        quota: None,
        extra_usage: request.extra_usage,
        login: Login::Works,
        interrupt: Interrupt::Nobody,
        stop: Stop::Running,
        failure: None,
        deadline: None,
        version: None,
        after_text: false,
    };
    let sent = turn.send_to_claude(&json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
        "session_id": request.session_id,
    }));
    if let Err(err) = sent {
        turn.failure = Some(format!("could not send the prompt to Claude Code: {err}"));
        turn.stop_now();
    }
    turn.pump();
    turn.reap();
    turn.finish()
}

impl<W: Write> Turn<'_, '_, W> {
    /// Handles input until Claude Code's stdout closes or it was killed.
    fn pump(&mut self) {
        while self.stop == Stop::Running {
            let next = match self.deadline {
                Some(deadline) => {
                    match self
                        .ctx
                        .inbox
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(input) => input,
                        Err(RecvTimeoutError::Timeout) => {
                            self.stop_now();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match self.ctx.inbox.recv() {
                    Ok(input) => input,
                    Err(_) => return,
                },
            };
            match next {
                Input::Claude { turn, .. } if turn != self.id => {}
                Input::Claude {
                    line: Line::Eof, ..
                } => return,
                Input::Claude {
                    line: Line::TooLarge,
                    ..
                } => {
                    eprintln!(
                        "ruvi-harness-claude-driver: skipped an oversized line from Claude Code"
                    );
                }
                Input::Claude {
                    line: Line::Text(text),
                    ..
                } => self.on_claude_line(&text),
                Input::Daemon(line) => self.on_daemon(line),
            }
        }
    }

    fn on_claude_line(&mut self, text: &str) {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            eprintln!("ruvi-harness-claude-driver: Claude Code wrote a line that is not JSON");
            return;
        };
        match translate::translate(&value, &self.ctx.options.provider_id, self.cwd) {
            Output::Init {
                session_id,
                tools,
                version,
            } => {
                self.version = version;
                self.on_init(&session_id, tools.as_deref());
            }
            Output::Events(_) | Output::PermissionRequest { .. } if !self.tools_checked => {
                self.fail(tools::NOT_REPORTED.to_owned());
            }
            Output::PermissionRequest { tool, .. } if !tools::is_allowed(&tool, self.servers) => {
                self.fail(tools::outside_the_list(&tool));
            }
            Output::Events(events) => self.show(events),
            Output::NotSignedIn => self.login = Login::Ended,
            Output::Quota { paid, .. } if paid && self.extra_usage => {}
            Output::Quota { quota, paid } => {
                self.quota.get_or_insert(quota);
                if paid {
                    // Only the user may choose to spend money.
                    self.interrupt(Interrupt::ForMoney);
                }
            }
            Output::PermissionRequest {
                request_id,
                tool,
                input,
                tool_use_id,
            } => {
                self.ask_daemon(request_id, tool, input, tool_use_id.as_deref());
            }
            Output::UnsupportedRequest {
                request_id,
                subtype,
            } => {
                let reply = control_error(&request_id, &format!("unsupported request `{subtype}`"));
                let _ = self.send_to_claude(&reply);
            }
            Output::CancelRequest { request_id } => {
                self.pending
                    .retain(|_, p| p.claude_request_id != request_id);
            }
            Output::Result(result) => {
                self.result = Some(result);
                // Closing stdin lets Claude Code exit; kill it if it lingers.
                self.stdin = None;
                self.deadline.get_or_insert(Instant::now() + EXIT_GRACE);
            }
            Output::Ignored => {}
        }
    }

    fn on_init(&mut self, session_id: &str, reported: Option<&[String]>) {
        if session_id != self.session_id {
            eprintln!(
                "ruvi-harness-claude-driver: Claude Code reports session {session_id}, expected {}",
                self.session_id
            );
        }
        match tools::check(reported, self.servers) {
            Ok(()) => self.tools_checked = true,
            Err(reason) => self.fail(reason),
        }
    }

    /// Stops the turn at once and answers the prompt with `reason`.
    fn fail(&mut self, reason: String) {
        self.failure = Some(reason);
        self.stop_now();
    }

    /// Writes one JSON line to Claude Code, if its stdin is still open.
    fn send_to_claude(&mut self, value: &Value) -> io::Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Ok(());
        };
        writeln!(stdin, "{value}")?;
        stdin.flush()
    }

    /// Interrupts Claude Code because the user asked for it.
    fn cancel(&mut self) {
        self.interrupt(Interrupt::User);
    }

    /// Interrupts Claude Code once, then gives it [`INTERRUPT_GRACE`].
    fn interrupt(&mut self, by: Interrupt) {
        let before = self.interrupt;
        if by > before {
            self.interrupt = by;
        }
        if before != Interrupt::Nobody {
            return;
        }
        let request = json!({
            "type": "control_request",
            "request_id": format!("interrupt-{}", self.session_id),
            "request": { "subtype": "interrupt" },
        });
        if self.send_to_claude(&request).is_err() {
            self.stop_now();
            return;
        }
        let deadline = Instant::now() + INTERRUPT_GRACE;
        self.deadline = Some(self.deadline.map_or(deadline, |d| d.min(deadline)));
    }

    /// Kills Claude Code and ends the turn without waiting for its output
    /// to close (a tool process it started may still hold the pipe).
    fn stop_now(&mut self) {
        if self.stop == Stop::Running {
            self.stop = Stop::Killed;
        }
        self.stdin = None;
        self.deadline = None;
        let _ = self.child.kill();
    }

    /// Waits for the process to exit, killing it after [`EXIT_GRACE`], and
    /// records its exit status.
    fn reap(&mut self) {
        let give_up = Instant::now() + EXIT_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.exit_status = Some(status);
                    return;
                }
                Ok(None) => {
                    if Instant::now() >= give_up {
                        let _ = self.child.kill();
                        self.exit_status = self.child.wait().ok();
                        return;
                    }
                    std::thread::sleep(EXIT_POLL);
                }
                Err(_) => return,
            }
        }
    }

    fn finish(mut self) -> TurnEnd {
        if self.stop == Stop::Shutdown {
            return TurnEnd::Shutdown;
        }
        if let Some(failure) = self.failure.take() {
            return TurnEnd::Failed(failure);
        }
        let Some(result) = self.result.take() else {
            if self.interrupt == Interrupt::User {
                return self.complete(STOP_CANCELLED);
            }
            if let Some(quota) = self
                .quota
                .take_if(|_| self.interrupt == Interrupt::ForMoney)
            {
                self.emit(&AgentEvent::QuotaExhausted(quota));
                return self.complete(STOP_QUOTA);
            }
            let stderr = self
                .stderr
                .take()
                .map(|capture| capture.finish(STDERR_DRAIN_TIMEOUT))
                .unwrap_or_default();
            return TurnEnd::Failed(format_unexpected_exit(
                "Claude Code exited without finishing the turn",
                self.exit_status,
                &stderr,
            ));
        };
        if result.conversation_lost && self.interrupt != Interrupt::User {
            return TurnEnd::ConversationLost(format!("Claude Code: {}", result.text));
        }
        let ran_out = translate::is_plan_over(&result);
        // Told also when the turn ended before the interrupt: the next one
        // would cost money. A limit that stopped nothing is no news.
        let quota = self.quota.take().filter(|q| ran_out || q.extra_usage);
        let quota =
            quota.or_else(|| translate::quota_from_result(&result, &self.ctx.options.provider_id));
        let cut = quota.is_some() && (ran_out || result.was_aborted());
        if let Some(quota) = quota {
            self.emit(&AgentEvent::QuotaExhausted(quota));
        }
        if let Some(mut usage) = result.usage.clone() {
            if let AgentEvent::Usage { cost_micros, .. } = &mut usage {
                *cost_micros = self
                    .ctx
                    .cost
                    .turn_cost(*cost_micros, self.version.as_deref());
            }
            self.emit(&usage);
        }
        if self.interrupt == Interrupt::User {
            self.complete(STOP_CANCELLED)
        } else if cut {
            self.complete(STOP_QUOTA)
        } else if result.is_error && self.login == Login::Ended {
            TurnEnd::NotSignedIn(format!("Claude Code: {}", result.text))
        } else if result.is_error {
            TurnEnd::Failed(format!("Claude Code: {}", result.text))
        } else {
            let stop = result
                .stop_reason
                .unwrap_or_else(|| STOP_DEFAULT.to_owned());
            self.complete(&stop)
        }
    }

    fn complete(&mut self, stop_reason: &str) -> TurnEnd {
        self.emit(&AgentEvent::Completed {
            stop_reason: stop_reason.to_owned(),
        });
        TurnEnd::Finished(stop_reason.to_owned())
    }
}

/// A `control_response` that answers a Claude Code request with an error.
fn control_error(request_id: &str, message: &str) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request_id, "error": message },
    })
}
