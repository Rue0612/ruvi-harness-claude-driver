//! Command lines for the unmodified Claude Code CLI in headless mode.
//!
//! Every run uses `-p` with stream-json on both stdin and stdout. Settings
//! and MCP servers from the repository are never loaded, so a repository
//! cannot grant itself permissions, hooks or servers (zero-trust rule: the
//! worktree is untrusted input).

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::options::{BuildPermissionMode, Options};
use crate::tools::{self, McpServer};

/// Flags shared by every run.
const BASE_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    // Only the user's own settings; never `project` or `local` from the worktree.
    "--setting-sources",
    "user",
    // Only the harness's MCP server, given on the command line; never the
    // worktree's `.mcp.json`.
    "--strict-mcp-config",
];

/// The login is for Claude Code itself. Its file tools, and files named with
/// `@` in a prompt, never open it, not even if the user says yes. The rule
/// also covers links to the file and what they lead to.
const NEVER_THE_LOGIN: &[&str] = &[
    "Read(~/.claude/.credentials.json)",
    "Grep(~/.claude/.credentials.json)",
    "Glob(~/.claude/.credentials.json)",
];

/// Routes every permission prompt to the driver as a `can_use_tool` control
/// request on stdout.
const PERMISSION_PROMPT_ARGS: &[&str] = &["--permission-prompt-tool", "stdio"];

/// Maximum byte length accepted for a `--model` identifier.
pub const MAX_MODEL_NAME_BYTES: usize = 128;

/// Environment of every run.
const ENV: &[(&str, &str)] = &[
    // No telemetry, error reporting or update checks, so the only egress host
    // it needs is the model API.
    (ONLY_THE_MODEL, "1"),
    // The harness's tools are listed up front: loading them on demand needs a
    // tool that is not on the list.
    ("ENABLE_TOOL_SEARCH", "false"),
    // A harness tool may wait for the user. Claude Code would move the call
    // to the background, end the turn and lose the answer.
    ("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "0"),
    // No memory files of its own: they would stay with this one chat, which
    // the session already remembers, and how to write them is 2 KB in every
    // request.
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
];

/// Keeps Claude Code from reading the plan's usage, among much else.
const ONLY_THE_MODEL: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";

/// What takes its place when the plan's usage is asked: the switches it
/// stands for, one by one. So there is still no telemetry, error report,
/// feedback or update check, and nothing goes to another site.
const PLAN_USAGE_ENV: &[(&str, &str)] = &[
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("DISABLE_AUTOUPDATER", "1"),
    ("DISABLE_FEEDBACK_COMMAND", "1"),
];

/// How a turn attaches to Claude Code's session store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionFlag<'a> {
    /// First turn: create the session under this id.
    Create(&'a str),
    /// Later turns: continue the session with this id.
    Resume(&'a str),
}

/// Whether a turn may change files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Read-only: every edit is refused.
    Plan,
    /// Edits allowed as the build permission mode says.
    Build,
}

/// Everything a turn's command line depends on.
#[derive(Clone, Copy, Debug)]
pub struct TurnSpec<'a> {
    /// Session to create or resume.
    pub session: SessionFlag<'a>,
    /// Model override, if the session chose one.
    pub model: Option<&'a str>,
    /// Plan or build.
    pub mode: Mode,
    /// The harness's MCP servers.
    pub servers: &'a [McpServer],
}

/// Whether `model` is a safe identifier for Claude Code's `--model` flag.
///
/// Rejects empty values, values longer than [`MAX_MODEL_NAME_BYTES`], leading
/// `-` (CLI flag injection), whitespace, control characters, and anything
/// outside ASCII alphanumerics plus `-`, `_`, `.`, `:`, and `/`.
#[must_use]
pub fn valid_model_name(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_MODEL_NAME_BYTES
        && !model.starts_with('-')
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
}

/// [`BASE_ARGS`], and what Claude Code may never use, all in one flag.
fn base_args(servers: &[McpServer], mode: Mode) -> Vec<OsString> {
    let mut never: Vec<String> = NEVER_THE_LOGIN
        .iter()
        .map(|rule| (*rule).to_owned())
        .collect();
    never.extend(tools::twins(servers));
    if mode == Mode::Plan {
        never.push(tools::NO_EDITS.to_owned());
    }
    BASE_ARGS
        .iter()
        .map(OsString::from)
        .chain(["--disallowedTools".into(), never.join(",").into()])
        .collect()
}

/// Arguments for the capability probe (`initialize` control request only).
#[must_use]
pub fn probe_args() -> Vec<OsString> {
    base_args(&[], Mode::Plan)
}

/// Arguments for one prompt turn.
#[must_use]
pub fn turn_args(options: &Options, spec: &TurnSpec<'_>) -> Vec<OsString> {
    let mut args = base_args(spec.servers, spec.mode);
    args.extend(PERMISSION_PROMPT_ARGS.iter().map(OsString::from));
    let (flag, id) = match spec.session {
        SessionFlag::Create(id) => ("--session-id", id),
        SessionFlag::Resume(id) => ("--resume", id),
    };
    args.extend([OsString::from(flag), OsString::from(id)]);
    if let Some(model) = spec.model.filter(|m| valid_model_name(m)) {
        args.extend([OsString::from("--model"), OsString::from(model)]);
    }
    if !spec.servers.is_empty() {
        let unasked = tools::unasked(spec.servers, spec.mode, options.build_permission_mode);
        args.extend([
            "--mcp-config".into(),
            tools::mcp_config(spec.servers).into(),
        ]);
        if !unasked.is_empty() {
            args.extend(["--allowedTools".into(), unasked.into()]);
        }
    }
    args.extend(["--tools".into(), tools::BUILT_IN.join(",").into()]);
    let permission_mode = match spec.mode {
        Mode::Plan => BuildPermissionMode::Default,
        Mode::Build => options.build_permission_mode,
    };
    args.extend(["--permission-mode".into(), permission_mode.as_flag().into()]);
    args
}

/// The command that is asked how much of the plan is used. It gets no prompt.
#[must_use]
pub fn plan_usage_command(options: &Options, cwd: &Path) -> Command {
    let mut cmd = command(options, &probe_args(), cwd);
    cmd.env_remove(ONLY_THE_MODEL)
        .envs(PLAN_USAGE_ENV.iter().copied());
    cmd
}

/// Builds a piped command running `options.claude` with `args` in `cwd`.
/// Claude Code's stderr is piped so the driver can retain a bounded diagnostic
/// tail while forwarding all bytes to its own stderr (`agent.log`).
#[must_use]
pub fn command(options: &Options, args: &[OsString], cwd: &Path) -> Command {
    let mut cmd = Command::new(&options.claude);
    cmd.args(args)
        .current_dir(cwd)
        .envs(ENV.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn window(args: &[String], pair: [&str; 2]) -> bool {
        args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
    }

    #[test]
    fn first_build_turn_creates_the_session_and_accepts_edits() {
        let spec = TurnSpec {
            session: SessionFlag::Create("id-1"),
            model: Some("opus"),
            mode: Mode::Build,
            servers: &[],
        };
        let args = strings(&turn_args(&Options::default(), &spec));
        assert!(window(&args, ["--session-id", "id-1"]));
        assert!(window(&args, ["--model", "opus"]));
        assert!(window(&args, ["--permission-mode", "acceptEdits"]));
        assert!(window(&args, ["--permission-prompt-tool", "stdio"]));
        assert!(window(&args, ["--setting-sources", "user"]));
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        assert!(window(
            &args,
            ["--tools", "Read,Grep,Glob,Edit,Write,NotebookEdit"]
        ));
    }

    #[test]
    fn a_plan_turn_has_the_same_tools_and_refuses_edits() {
        let options = Options {
            build_permission_mode: BuildPermissionMode::Default,
            ..Options::default()
        };
        let spec = TurnSpec {
            session: SessionFlag::Resume("id-1"),
            model: None,
            mode: Mode::Plan,
            servers: &[],
        };
        let args = strings(&turn_args(&options, &spec));
        assert!(window(&args, ["--resume", "id-1"]));
        assert!(window(
            &args,
            ["--tools", "Read,Grep,Glob,Edit,Write,NotebookEdit"]
        ));
        let never = "Read(~/.claude/.credentials.json),Grep(~/.claude/.credentials.json),Glob(~/.claude/.credentials.json),Edit(//**)";
        assert!(window(&args, ["--disallowedTools", never]));
        assert!(window(&args, ["--permission-mode", "default"]));
    }

    /// Every run, whatever the mode, keeps the login from the file tools. The
    /// file is the one the sidecar names as the agent's login.
    #[test]
    fn no_run_opens_the_login() {
        let sidecar = include_str!("../ruvi-sidecar.toml");
        assert!(sidecar.contains("target = \".claude/.credentials.json\""));
        let mut runs = vec![strings(&probe_args())];
        for mode in [Mode::Plan, Mode::Build] {
            let spec = TurnSpec {
                session: SessionFlag::Resume("x"),
                model: None,
                mode,
                servers: &[],
            };
            runs.push(strings(&turn_args(&Options::default(), &spec)));
        }
        for args in runs {
            let flag = args.iter().position(|arg| arg == "--disallowedTools");
            let never = &args[flag.unwrap() + 1];
            for rule in NEVER_THE_LOGIN {
                assert!(never.split(',').any(|named| named == *rule), "{args:?}");
            }
        }
    }

    /// With the harness's tools too, the login stays first in the one list of
    /// what is never used.
    #[test]
    fn a_turn_has_one_tool_for_each_file_job() {
        let server: McpServer = serde_json::from_value(serde_json::json!({
            "name": "ruvi-harness",
            "command": "/opt/ruvi-harnessd",
        }))
        .unwrap();
        for mode in [Mode::Plan, Mode::Build] {
            let spec = TurnSpec {
                session: SessionFlag::Create("id-1"),
                model: None,
                mode,
                servers: std::slice::from_ref(&server),
            };
            let args = strings(&turn_args(&Options::default(), &spec));
            let mut never = "Read(~/.claude/.credentials.json),Grep(~/.claude/.credentials.json),\
                             Glob(~/.claude/.credentials.json),mcp__ruvi-harness__list_files,\
                             mcp__ruvi-harness__search_text,mcp__ruvi-harness__create_file"
                .to_owned();
            if mode == Mode::Plan {
                never.push_str(",Edit(//**)");
            }
            assert!(window(&args, ["--disallowedTools", &never]), "{args:?}");
            let flags = args.iter().filter(|arg| *arg == "--disallowedTools");
            assert_eq!(flags.count(), 1);
        }
    }

    #[test]
    fn claude_code_keeps_no_memory_files() {
        let cmd = command(&Options::default(), &[], Path::new("/"));
        let off = (
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY".as_ref(),
            Some("1".as_ref()),
        );
        assert!(cmd.get_envs().any(|env| env == off));
    }

    /// Only the question about the plan goes without the one switch, and then
    /// with each of the others.
    #[test]
    fn telemetry_is_off_in_every_run() {
        let set = |cmd: &Command, name: &str| {
            cmd.get_envs()
                .any(|(key, value)| key == name && value == Some("1".as_ref()))
        };
        let turn = command(&Options::default(), &[], Path::new("/"));
        assert!(set(&turn, ONLY_THE_MODEL));
        let usage = plan_usage_command(&Options::default(), Path::new("/"));
        assert!(!set(&usage, ONLY_THE_MODEL));
        for (name, _) in PLAN_USAGE_ENV {
            assert!(set(&usage, name), "{name}");
        }
    }

    /// No turn may skip the harness's permission prompts.
    #[test]
    fn never_bypasses_permissions() {
        for mode in [Mode::Plan, Mode::Build] {
            let spec = TurnSpec {
                session: SessionFlag::Create("x"),
                model: Some("--dangerously-skip-permissions"),
                mode,
                servers: &[],
            };
            let args = strings(&turn_args(&Options::default(), &spec));
            assert!(
                !args
                    .iter()
                    .any(|a| a.contains("bypass") || a.contains("skip-permissions"))
            );
            assert!(!args.contains(&"--model".to_owned()));
        }
    }

    /// Valid model aliases and provider-qualified identifiers are accepted;
    /// flags, empty strings, oversized names, whitespace, and control bytes
    /// are rejected.
    #[test]
    fn validates_model_names_against_flag_injection() {
        let max_len = "a".repeat(MAX_MODEL_NAME_BYTES);
        let too_long = "a".repeat(MAX_MODEL_NAME_BYTES + 1);
        for ok in [
            "default",
            "sonnet",
            "opus",
            "claude-sonnet-4-5-20250929",
            "us.anthropic.claude-3-7-sonnet-20250219-v1:0",
            "anthropic/claude_opus.4",
            max_len.as_str(),
        ] {
            assert!(valid_model_name(ok), "expected valid model: {ok}");
        }
        for bad in [
            "",
            "-",
            "-x",
            "--dangerously-skip-permissions",
            "--model=opus",
            "opus --dangerously-skip-permissions",
            "opus\n",
            "opus\0",
            "opus\t",
            "opus;sh",
            "opüs",
            too_long.as_str(),
        ] {
            assert!(!valid_model_name(bad), "expected rejected model: {bad:?}");
        }
    }

    /// When a server lists no `non_edit_tools`, plan mode omits `--allowedTools`
    /// rather than passing an empty flag value.
    #[test]
    fn empty_non_edit_tools_omits_allowed_tools_flag() {
        let server: McpServer = serde_json::from_value(serde_json::json!({
            "name": "ruvi-harness",
            "command": "/opt/ruvi-harnessd",
            "args": ["mcp-bridge"],
        }))
        .unwrap();
        let servers = [server];
        let spec = TurnSpec {
            session: SessionFlag::Create("id-1"),
            model: None,
            mode: Mode::Plan,
            servers: &servers,
        };
        let args = strings(&turn_args(&Options::default(), &spec));
        assert!(args.contains(&"--mcp-config".to_owned()));
        assert!(!args.contains(&"--allowedTools".to_owned()));
    }
}
