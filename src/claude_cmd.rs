//! Command lines for the unmodified Claude Code CLI in headless mode.
//!
//! Every run uses `-p` with stream-json on both stdin and stdout. Settings
//! and MCP servers from the repository are never loaded, so a repository
//! cannot grant itself permissions, hooks or servers (zero-trust rule: the
//! worktree is untrusted input).

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::options::Options;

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
    // Only MCP servers given on the command line (none); never the worktree's `.mcp.json`.
    "--strict-mcp-config",
];

/// Routes every permission prompt to the driver as a `can_use_tool` control
/// request on stdout.
const PERMISSION_PROMPT_ARGS: &[&str] = &["--permission-prompt-tool", "stdio"];

/// Local read-only tools offered in `plan` mode. Network tools (`WebFetch`,
/// `WebSearch`) and mutating tools are left out of the tool schema, and
/// [`plan_tools_ok`] checks Claude Code's own report.
pub const PLAN_TOOLS: &[&str] = &["Read", "Grep", "Glob"];

/// Maximum byte length accepted for a `--model` identifier.
pub const MAX_MODEL_NAME_BYTES: usize = 128;

/// Turns off Claude Code's telemetry, error reporting and update checks, so
/// the only egress host it needs is the model API.
const QUIET_ENV: (&str, &str) = ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");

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
    /// Read-only: mutating tools are not offered.
    Plan,
    /// Full tool set; edits allowed as the build permission mode says.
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

/// Arguments for the capability probe (`initialize` control request only).
#[must_use]
pub fn probe_args() -> Vec<OsString> {
    BASE_ARGS.iter().map(OsString::from).collect()
}

/// Arguments for one prompt turn.
#[must_use]
pub fn turn_args(options: &Options, spec: &TurnSpec<'_>) -> Vec<OsString> {
    let mut args: Vec<OsString> = BASE_ARGS.iter().map(OsString::from).collect();
    args.extend(PERMISSION_PROMPT_ARGS.iter().map(OsString::from));
    let (flag, id) = match spec.session {
        SessionFlag::Create(id) => ("--session-id", id),
        SessionFlag::Resume(id) => ("--resume", id),
    };
    args.extend([OsString::from(flag), OsString::from(id)]);
    if let Some(model) = spec.model.filter(|m| valid_model_name(m)) {
        args.extend([OsString::from("--model"), OsString::from(model)]);
    }
    match spec.mode {
        Mode::Plan => {
            args.extend([
                OsString::from("--tools"),
                OsString::from(PLAN_TOOLS.join(",")),
            ]);
            args.extend([
                OsString::from("--permission-mode"),
                OsString::from("default"),
            ]);
        }
        Mode::Build => {
            args.extend([
                OsString::from("--permission-mode"),
                OsString::from(options.build_permission_mode.as_flag()),
            ]);
        }
    }
    args
}

/// Builds a piped command running `options.claude` with `args` in `cwd`.
/// Claude Code's stderr goes to the driver's stderr, which the daemon writes
/// to the agent log.
#[must_use]
pub fn command(options: &Options, args: &[OsString], cwd: &Path) -> Command {
    let mut cmd = Command::new(&options.claude);
    cmd.args(args)
        .current_dir(cwd)
        .env(QUIET_ENV.0, QUIET_ENV.1)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    cmd
}

/// Whether the tool list Claude Code reported in `system/init` stays inside
/// [`PLAN_TOOLS`]. A `plan` turn that fails this check is stopped.
#[must_use]
pub fn plan_tools_ok(reported: &[String]) -> bool {
    reported
        .iter()
        .all(|tool| PLAN_TOOLS.contains(&tool.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::BuildPermissionMode;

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
        };
        let args = strings(&turn_args(&Options::default(), &spec));
        assert!(window(&args, ["--session-id", "id-1"]));
        assert!(window(&args, ["--model", "opus"]));
        assert!(window(&args, ["--permission-mode", "acceptEdits"]));
        assert!(window(&args, ["--permission-prompt-tool", "stdio"]));
        assert!(window(&args, ["--setting-sources", "user"]));
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        assert!(!args.contains(&"--tools".to_owned()));
    }

    #[test]
    fn plan_turn_offers_only_read_only_tools() {
        let options = Options {
            build_permission_mode: BuildPermissionMode::Default,
            ..Options::default()
        };
        let spec = TurnSpec {
            session: SessionFlag::Resume("id-1"),
            model: None,
            mode: Mode::Plan,
        };
        let args = strings(&turn_args(&options, &spec));
        assert!(window(&args, ["--resume", "id-1"]));
        assert!(window(&args, ["--tools", "Read,Grep,Glob"]));
        assert!(window(&args, ["--permission-mode", "default"]));
    }

    /// Network tools are excluded from Plan mode so a plan turn cannot
    /// exfiltrate repository contents over HTTP.
    #[test]
    fn plan_tools_exclude_network_tools() {
        assert_eq!(PLAN_TOOLS, ["Read", "Grep", "Glob"].as_slice());
        assert!(!PLAN_TOOLS.contains(&"WebFetch"));
        assert!(!PLAN_TOOLS.contains(&"WebSearch"));
        assert!(!plan_tools_ok(&["Read".into(), "WebFetch".into()]));
        assert!(!plan_tools_ok(&["Read".into(), "WebSearch".into()]));
    }

    /// No turn may skip the harness's permission prompts.
    #[test]
    fn never_bypasses_permissions() {
        for mode in [Mode::Plan, Mode::Build] {
            let spec = TurnSpec {
                session: SessionFlag::Create("x"),
                model: Some("--dangerously-skip-permissions"),
                mode,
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

    #[test]
    fn plan_check_rejects_any_unlisted_tool() {
        assert!(plan_tools_ok(&["Read".into(), "Glob".into()]));
        assert!(!plan_tools_ok(&["Read".into(), "Bash".into()]));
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
}
