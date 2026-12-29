//! Command-line options.
//!
//! The daemon starts the driver with the `args` or `command` array of its agent
//! entry in `~/.config/ruvi/config.toml`, so these flags are where the driver's
//! settings live. Every flag has a documented default (README, `--help`).

use std::ffi::OsString;
use std::fmt;
use std::time::Duration;

use crate::sign_in::Step;

/// Default Claude Code executable, looked up on `PATH`.
pub const DEFAULT_CLAUDE: &str = "claude";
/// Default provider id reported in quota events.
pub const DEFAULT_PROVIDER_ID: &str = "claude";
/// Default permission mode for `build` turns.
pub const DEFAULT_BUILD_PERMISSION_MODE: BuildPermissionMode = BuildPermissionMode::AcceptEdits;

/// Default limit for the whole of `sign-in start`.
pub const DEFAULT_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(9 * 60);

/// Usage text printed by `--help`.
pub const USAGE: &str = "\
ruvi-harness-claude-driver: runs the unmodified Claude Code CLI headless for ruvi-harnessd.

Speaks the ruvi-harness-driver v1 protocol on stdin/stdout. Started by ruvi-harnessd
from [plugin.ruvi-harness.config.agents.<id>] in ~/.config/ruvi/config.toml.

`sign-in status`, `sign-in start` and `sign-in end`, after the options, check, start and
end the agents' login with Claude Code's own commands. `sign-in start-code` starts it
with a code that the user pastes on stdin. ruvi-harnessd runs them.

Options:
  --claude <path>                  Claude Code executable (default: claude, from PATH)
  --provider-id <id>               Provider id in quota events (default: claude)
  --build-permission-mode <mode>   Permission mode for build turns: acceptEdits or default
                                   (default: acceptEdits)
  --sign-in-timeout <seconds>      Time limit to sign in (default: 540)
  -h, --help                       Print this help
  -V, --version                    Print the version
";

/// What Claude Code may do without asking during a `build` turn. Anything
/// else is asked through the harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildPermissionMode {
    /// File edits inside the working directory need no prompt.
    AcceptEdits,
    /// Every edit is asked through the harness.
    Default,
}

impl BuildPermissionMode {
    /// The value Claude Code's `--permission-mode` flag takes.
    #[must_use]
    pub const fn as_flag(self) -> &'static str {
        match self {
            Self::AcceptEdits => "acceptEdits",
            Self::Default => "default",
        }
    }
}

/// Parsed driver settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Claude Code executable.
    pub claude: OsString,
    /// Provider id reported in quota events.
    pub provider_id: String,
    /// Permission mode for `build` turns.
    pub build_permission_mode: BuildPermissionMode,
    /// Time limit for `sign-in start`.
    pub sign_in_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            claude: OsString::from(DEFAULT_CLAUDE),
            provider_id: DEFAULT_PROVIDER_ID.to_owned(),
            build_permission_mode: DEFAULT_BUILD_PERMISSION_MODE,
            sign_in_timeout: DEFAULT_SIGN_IN_TIMEOUT,
        }
    }
}

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Serve the driver protocol.
    Run(Options),
    /// Check, start or end the agents' login.
    SignIn(Options, Step),
    /// Print help.
    Help,
    /// Print the version.
    Version,
}

/// A command line the driver cannot use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (see --help)", self.0)
    }
}

/// Parses the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, UsageError> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let name = arg.to_string_lossy().into_owned();
        match name.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--claude" => options.claude = value(&name, args.next())?,
            "--provider-id" => options.provider_id = text_value(&name, args.next())?,
            "--build-permission-mode" => {
                options.build_permission_mode = match text_value(&name, args.next())?.as_str() {
                    "acceptEdits" => BuildPermissionMode::AcceptEdits,
                    "default" => BuildPermissionMode::Default,
                    other => {
                        return Err(UsageError(format!(
                            "unknown --build-permission-mode `{other}`"
                        )));
                    }
                };
            }
            "--sign-in-timeout" => {
                options.sign_in_timeout = parse_seconds(&name, args.next())?;
            }
            "sign-in" => {
                let step = step(&text_value(&name, args.next())?)?;
                return match args.next() {
                    None => Ok(Command::SignIn(options, step)),
                    Some(_) => Err(UsageError("`sign-in` goes last".into())),
                };
            }
            other => return Err(UsageError(format!("unknown argument `{other}`"))),
        }
    }
    Ok(Command::Run(options))
}

fn step(name: &str) -> Result<Step, UsageError> {
    match name {
        "status" => Ok(Step::Status),
        "start" => Ok(Step::Start),
        "start-code" => Ok(Step::StartCode),
        "end" => Ok(Step::End),
        other => Err(UsageError(format!("unknown sign-in step `{other}`"))),
    }
}

fn value(flag: &str, next: Option<OsString>) -> Result<OsString, UsageError> {
    match next {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err(UsageError(format!("{flag} needs a value"))),
    }
}

fn text_value(flag: &str, next: Option<OsString>) -> Result<String, UsageError> {
    value(flag, next)?
        .into_string()
        .map_err(|_| UsageError(format!("{flag} must be valid UTF-8")))
}

fn parse_seconds(flag: &str, next: Option<OsString>) -> Result<Duration, UsageError> {
    // `u32` keeps any deadline within what the clock can hold.
    text_value(flag, next)?
        .parse::<u32>()
        .ok()
        .filter(|&secs| secs > 0)
        .map(|secs| Duration::from_secs(secs.into()))
        .ok_or_else(|| UsageError(format!("{flag} must be a positive number of seconds")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn defaults_apply_without_flags() {
        assert_eq!(parse(args(&[])), Ok(Command::Run(Options::default())));
    }

    #[test]
    fn flags_override_defaults() {
        let parsed = parse(args(&[
            "--claude",
            "/opt/claude",
            "--provider-id",
            "claude-work",
            "--build-permission-mode",
            "default",
            "--sign-in-timeout",
            "45",
        ]));
        assert_eq!(
            parsed,
            Ok(Command::Run(Options {
                claude: OsString::from("/opt/claude"),
                provider_id: "claude-work".into(),
                build_permission_mode: BuildPermissionMode::Default,
                sign_in_timeout: Duration::from_secs(45),
            }))
        );
    }

    #[test]
    fn rejects_invalid_sign_in_timeout() {
        for bad in [
            &["--sign-in-timeout"][..],
            &["--sign-in-timeout", "0"],
            &["--sign-in-timeout", "-5"],
            &["--sign-in-timeout", "abc"],
            &["--sign-in-timeout", "18446744073709551615"],
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sign_in_takes_one_step_and_the_options_before_it() {
        let options = Options {
            claude: OsString::from("/opt/claude"),
            ..Options::default()
        };
        assert_eq!(
            parse(args(&["--claude", "/opt/claude", "sign-in", "end"])),
            Ok(Command::SignIn(options, Step::End))
        );
        for bad in [
            &["sign-in"][..],
            &["sign-in", "token"],
            &["sign-in", "end", "x"],
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
    }

    /// `bypassPermissions` would let the agent skip the harness entirely.
    #[test]
    fn refuses_modes_that_skip_the_harness() {
        assert!(parse(args(&["--build-permission-mode", "bypassPermissions"])).is_err());
        assert!(parse(args(&["--claude"])).is_err());
        assert!(parse(args(&["--nope"])).is_err());
    }
}
