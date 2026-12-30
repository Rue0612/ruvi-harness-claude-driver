//! Plays `ruvi-harnessd` against the driver binary, with a fake Claude Code.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// Longest wait for one message from the driver.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// The driver under test, speaking the protocol over pipes.
pub struct Daemon {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    next_id: u64,
    /// Working directory handed to sessions.
    pub dir: PathBuf,
    /// File where the fake Claude Code records its arguments.
    pub claude_log: PathBuf,
    /// File where the fake Claude Code records the first stdin line.
    pub prompt_log: PathBuf,
}

pub fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude.sh")
}

/// The MCP server `ruvi-harnessd` names in `driver/session_open`.
pub fn harness_server() -> Value {
    json!({
        "args": ["mcp-bridge"],
        "command": "/opt/ruvi-harnessd",
        "name": "ruvi-harness",
        "non_edit_tools": [
            "collective_read_capsule",
            "output_read",
            "shell_cargo",
            "shell_git",
            "shell",
            "verify",
            "lsp_diagnostics",
            "chat_read",
            "read_slice",
            "read_symbol",
            "repo_map",
            "list_files",
            "search_text",
            "propose_team"
        ]
    })
}

impl Daemon {
    /// Starts the driver with the fake Claude Code and extra `args`.
    pub fn start(name: &str, args: &[&str]) -> Self {
        Self::start_with_env(name, args, &[])
    }

    /// Like [`Self::start`], with extra environment variables.
    pub fn start_with_env(name: &str, args: &[&str], env: &[(&str, &str)]) -> Self {
        Self::start_with_claude(name, &fake_claude(), args, env, None)
    }

    /// Starts the driver with a specific `--claude` executable and optional
    /// file path to capture the driver's stderr.
    pub fn start_with_claude(
        name: &str,
        claude: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        stderr_file: Option<&Path>,
    ) -> Self {
        let dir =
            std::env::temp_dir().join(format!("ruvi-claude-driver-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let claude_log = dir.join("claude-args.log");
        let prompt_log = dir.join("claude-prompts.log");
        let stderr = match stderr_file {
            Some(path) => Stdio::from(std::fs::File::create(path).unwrap()),
            None => Stdio::inherit(),
        };
        let mut child = Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
            .arg("--claude")
            .arg(claude)
            .args(args)
            .current_dir(&dir)
            .env("FAKE_CLAUDE_LOG", &claude_log)
            .env("FAKE_CLAUDE_PROMPT_LOG", &prompt_log)
            .env("HOME", &dir)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx
                    .send(serde_json::from_str(&line).expect("driver wrote non-JSON"))
                    .is_err()
                {
                    return;
                }
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            next_id: 0,
            dir,
            claude_log,
            prompt_log,
        }
    }

    /// Sends a raw JSON value.
    pub fn send(&mut self, value: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{value}").unwrap();
        stdin.flush().unwrap();
    }

    /// Sends a request and returns its id.
    pub fn request(&mut self, method: &str, params: &Value) -> Value {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// Sends a notification.
    pub fn notify(&mut self, method: &str, params: &Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Next message from the driver.
    pub fn next(&self) -> Value {
        self.lines
            .recv_timeout(READ_TIMEOUT)
            .expect("driver went quiet")
    }

    /// Reads until the response to `id`, collecting `driver/event` params.
    pub fn until_response(&self, id: &Value) -> (Vec<Value>, Value) {
        let mut events = Vec::new();
        loop {
            let msg = self.next();
            if msg["method"] == "driver/event" {
                events.push(msg["params"].clone());
            } else if &msg["id"] == id && msg.get("method").is_none() {
                return (events, msg);
            } else {
                panic!("unexpected message: {msg}");
            }
        }
    }

    /// Opens a session in [`Daemon::dir`] and returns its id.
    pub fn open_session(&mut self) -> String {
        let id = self.request(
            "driver/session_open",
            &json!({ "taskId": "t1", "cwd": self.dir, "mcp_servers": [harness_server()] }),
        );
        let (_, response) = self.until_response(&id);
        response["result"]["sessionId"]
            .as_str()
            .expect("no sessionId")
            .to_owned()
    }

    /// Opens a session in [`Daemon::dir`] with `capsule_context` and returns its id.
    pub fn open_session_with_capsule(&mut self, capsule: &str) -> String {
        let id = self.request(
            "driver/session_open",
            &json!({
                "taskId": "t1",
                "cwd": self.dir,
                "capsuleContext": capsule,
                "mcp_servers": [harness_server()],
            }),
        );
        let (_, response) = self.until_response(&id);
        response["result"]["sessionId"]
            .as_str()
            .expect("no sessionId")
            .to_owned()
    }

    /// Arguments of every fake Claude Code run so far.
    pub fn claude_runs(&self) -> Vec<String> {
        std::fs::read_to_string(&self.claude_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// First stdin line of every fake Claude Code run so far.
    pub fn claude_prompts(&self) -> Vec<String> {
        std::fs::read_to_string(&self.prompt_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Retries a failed first turn and runs turn two, asserting `--session-id`
    /// with `capsule` on the retry and `--resume` without `capsule` on turn two.
    pub fn assert_retry_then_resume(&mut self, session: &str, capsule: &str, prior_runs: usize) {
        let retry = self.request(
            "driver/prompt",
            &json!({ "sessionId": session, "prompt": "SCENARIO:text", "mode": "build" }),
        );
        assert_eq!(
            self.until_response(&retry).1["result"]["stopReason"],
            "completed"
        );
        let next = self.request(
            "driver/prompt",
            &json!({ "sessionId": session, "prompt": "SCENARIO:text", "mode": "build" }),
        );
        assert_eq!(
            self.until_response(&next).1["result"]["stopReason"],
            "completed"
        );
        let runs = self.claude_runs();
        assert_eq!(runs.len(), prior_runs + 2);
        assert!(runs[prior_runs].contains(&format!("--session-id {session}")));
        assert!(runs[prior_runs + 1].contains(&format!("--resume {session}")));
        let prompts = self.claude_prompts();
        assert!(prompts[prior_runs].contains(capsule));
        assert!(!prompts[prior_runs + 1].contains(capsule));
    }

    /// Closes stdin and waits for the driver to exit.
    pub fn close(mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        self.child.wait().unwrap()
    }
}
