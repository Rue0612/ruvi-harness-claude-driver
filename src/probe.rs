//! Capability probe: asks the installed Claude Code what it supports.
//!
//! `driver/initialize` starts Claude Code once with only an `initialize`
//! control request on stdin. That needs no login and makes no API call. The
//! answer carries the model catalog and version; a Claude Code that does not
//! answer is too old for the stream-json control protocol the driver needs.

use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::claude_cmd;
use crate::inbox::{self, Input};
use crate::options::Options;
use crate::rpc::Line;
use crate::stderr_capture::{
    STDERR_DRAIN_TIMEOUT, StderrCapture, format_unexpected_exit, spawn_error,
};

/// Longest wait for the probe's answer (the daemon allows 30 s per call).
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// Grace period to reap the probe process after stdout closes.
const REAP_GRACE: Duration = Duration::from_secs(2);
/// Poll step while waiting for the probe process to exit.
const REAP_POLL: Duration = Duration::from_millis(10);
/// Reader tag for the probe's process (it has its own queue).
const PROBE_TURN: u64 = 0;
/// Control request id used by the probe.
const PROBE_REQUEST_ID: &str = "ruvi-probe";

/// Oldest Claude Code the driver starts: from this one on, `--tools` also
/// covers tools that load late.
const MIN_VERSION: [u64; 3] = [2, 1, 295];

/// A model from Claude Code's catalog, in the daemon's `ModelDescriptor` shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Model {
    /// Value for `--model` (an alias such as `sonnet`, or a full id).
    pub id: String,
    /// Display name.
    pub label: String,
    /// Context window in tokens; Claude Code does not report it.
    pub context_window: Option<u64>,
    /// The exact model behind the id, such as `claude-sonnet-5` for `sonnet`.
    #[serde(rename = "resolved_model", skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
}

/// What the probe learned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Claude Code version.
    pub version: String,
    /// Model catalog.
    pub models: Vec<Model>,
}

enum WaitError {
    Timeout,
    Closed,
    Write(io::Error),
}

/// Runs the probe in `cwd`.
pub fn run(options: &Options, cwd: &Path) -> Result<Capabilities, String> {
    let command = claude_cmd::command(options, &claude_cmd::probe_args(), cwd);
    parse(&ask(options, command, &json!({ "subtype": "initialize" }))?)
}

/// Starts `command`, a Claude Code that gets no prompt, and answers what it
/// says to the one control request `request`.
pub fn ask(options: &Options, mut command: Command, request: &Value) -> Result<Value, String> {
    let mut child = command
        .spawn()
        .map_err(|err| spawn_error(&options.claude, &err))?;
    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Claude Code started without pipes".into());
    };
    let stderr_capture = StderrCapture::spawn(stderr);
    let (tx, rx) = mpsc::sync_channel(inbox::MAX_PENDING_RPC_FRAMES);
    inbox::spawn_claude_reader(stdout, tx, PROBE_TURN);
    let request = json!({
        "type": "control_request",
        "request_id": PROBE_REQUEST_ID,
        "request": request,
    });
    let sent = writeln!(stdin, "{request}").and_then(|()| stdin.flush());
    // Closing stdin lets Claude Code exit after it answers.
    drop(stdin);
    let outcome = match sent {
        Ok(()) => wait_for_answer(&rx),
        Err(err) => Err(WaitError::Write(err)),
    };
    drop(rx);
    match outcome {
        Ok(response) => {
            let _ = child.kill();
            let _ = child.wait();
            Ok(response)
        }
        Err(err) => Err(classify_wait_error(err, &mut child, stderr_capture)),
    }
}

fn classify_wait_error(err: WaitError, child: &mut Child, stderr_capture: StderrCapture) -> String {
    match err {
        WaitError::Timeout => {
            let _ = child.kill();
            let status = child.wait().ok();
            let stderr = stderr_capture.finish(STDERR_DRAIN_TIMEOUT);
            format_unexpected_exit(
                "Claude Code did not answer the capability probe",
                status,
                &stderr,
            )
        }
        WaitError::Closed => {
            let status = reap_child(child);
            let stderr = stderr_capture.finish(STDERR_DRAIN_TIMEOUT);
            if status.is_some_and(|s| s.success()) {
                too_old()
            } else {
                format_unexpected_exit(
                    "Claude Code failed during the capability probe",
                    status,
                    &stderr,
                )
            }
        }
        WaitError::Write(io_err) => {
            let status = reap_child(child);
            let stderr = stderr_capture.finish(STDERR_DRAIN_TIMEOUT);
            if status.is_some_and(|s| !s.success()) {
                format_unexpected_exit(
                    "Claude Code failed during the capability probe",
                    status,
                    &stderr,
                )
            } else {
                format!("could not talk to Claude Code: {io_err}")
            }
        }
    }
}

fn reap_child(child: &mut Child) -> Option<ExitStatus> {
    let give_up = Instant::now() + REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= give_up {
                    let _ = child.kill();
                    return child.wait().ok();
                }
                std::thread::sleep(REAP_POLL);
            }
            Err(_) => return None,
        }
    }
}

fn wait_for_answer(rx: &mpsc::Receiver<Input>) -> Result<Value, WaitError> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        let input = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(input) => input,
            Err(RecvTimeoutError::Timeout) => return Err(WaitError::Timeout),
            Err(RecvTimeoutError::Disconnected) => return Err(WaitError::Closed),
        };
        match input {
            Input::Claude {
                line: Line::Text(text),
                ..
            } => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if value["type"] == "control_response"
                    && value["response"]["request_id"] == PROBE_REQUEST_ID
                {
                    return Ok(value["response"].clone());
                }
            }
            Input::Claude {
                line: Line::Eof, ..
            } => return Err(WaitError::Closed),
            Input::Claude {
                line: Line::TooLarge,
                ..
            }
            | Input::Daemon(_) => {}
        }
    }
}

fn too_old() -> String {
    "Claude Code closed without answering the capability probe; it may be too old for \
     headless stream-json control (run `ruvi --sync` to update Claude Code)"
        .into()
}

/// Reads the `initialize` answer. A catalog is required: it is how the driver
/// tells a Claude Code with the control protocol from one without it.
fn parse(response: &Value) -> Result<Capabilities, String> {
    if response["subtype"] != "success" {
        let error = response["error"].as_str().unwrap_or("unknown error");
        return Err(format!("Claude Code refused the capability probe: {error}"));
    }
    let body = &response["response"];
    let Some(list) = body["models"].as_array() else {
        return Err(too_old());
    };
    let version = body["claude_code_version"].as_str().unwrap_or_default();
    if !is_supported(version) {
        let [major, minor, patch] = MIN_VERSION;
        return Err(format!(
            "Claude Code {major}.{minor}.{patch} or later is needed, and this one is \
             `{version}` (run `ruvi --sync` to update Claude Code)"
        ));
    }
    let models = list
        .iter()
        .filter_map(|m| {
            let id = m["value"].as_str()?;
            let label = m["displayName"].as_str().unwrap_or(id);
            Some(Model {
                id: id.to_owned(),
                label: label.to_owned(),
                context_window: None,
                resolved: m["resolvedModel"].as_str().map(str::to_owned),
            })
        })
        .collect();
    Ok(Capabilities {
        version: version.to_owned(),
        models,
    })
}

/// Whether `version` is a plain `x.y.z` from [`MIN_VERSION`] on.
fn is_supported(version: &str) -> bool {
    let parts: Option<Vec<u64>> = version.split('.').map(|part| part.parse().ok()).collect();
    parts.is_some_and(|parts| parts.len() == MIN_VERSION.len() && parts[..] >= MIN_VERSION[..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shape taken from Claude Code 2.1's `initialize` answer.
    #[test]
    fn reads_the_model_catalog() {
        let response = json!({
            "subtype": "success", "request_id": PROBE_REQUEST_ID,
            "response": {
                "claude_code_version": "2.1.347",
                "models": [
                    { "value": "default", "displayName": "Default (recommended)" },
                    { "value": "sonnet", "displayName": "Sonnet", "resolvedModel": "claude-sonnet-5" },
                    { "displayName": "no value, skipped" }
                ]
            }
        });
        let caps = parse(&response).unwrap();
        assert_eq!(caps.version, "2.1.347");
        assert_eq!(caps.models.len(), 2);
        assert_eq!(
            caps.models[1],
            Model {
                id: "sonnet".into(),
                label: "Sonnet".into(),
                context_window: None,
                resolved: Some("claude-sonnet-5".into()),
            }
        );
        assert_eq!(caps.models[0].resolved, None);
    }

    #[test]
    fn missing_catalog_means_too_old() {
        let response = json!({ "subtype": "success", "response": {} });
        let err = parse(&response).unwrap_err();
        assert!(err.contains("too old"), "{err}");
        assert!(err.contains("ruvi --sync"), "{err}");
        let refused = json!({ "subtype": "error", "error": "nope" });
        assert!(parse(&refused).unwrap_err().contains("nope"));
    }

    #[test]
    fn outdated_version_advises_ruvi_sync() {
        let response = json!({
            "subtype": "success",
            "response": { "claude_code_version": "2.1.100", "models": [] }
        });
        let err = parse(&response).unwrap_err();
        assert!(err.contains("2.1.100"), "{err}");
        assert!(err.contains("ruvi --sync"), "{err}");
    }
}
