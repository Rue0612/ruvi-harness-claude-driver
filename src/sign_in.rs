//! `sign-in`: starts, checks and ends the login of the agents, always through
//! the unmodified Claude Code. The driver never reads the login itself, only
//! what `claude auth status` says about it.
//!
//! `ruvi-harnessd` runs it in a sandbox of its own, never in an agent's, with
//! `CLAUDE_CONFIG_DIR` at the directory where that login is kept. Each line
//! on stdout is one [`Report`].

use std::ffi::OsString;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, process, thread};

use serde::Serialize;
use serde_json::Value;

use crate::options::Options;
use crate::sign_in_code;
use crate::stderr_capture::{
    STDERR_DRAIN_TIMEOUT, StderrCapture, format_unexpected_exit, spawn_error,
};

/// Claude Code opens the sign-in page with the program this names.
const BROWSER_ENV: &str = "BROWSER";
/// Where the driver, started as that program, leaves the page's address.
const LINK_ENV: &str = "RUVI_SIGN_IN_LINK";
/// How often the driver looks for the address and for the end of the login.
pub(crate) const POLL: Duration = Duration::from_millis(50);
/// Longest address the driver passes on.
pub(crate) const MAX_LINK_BYTES: u64 = 4096;
/// Longest wait for Claude Code to ask for the sign-in page.
pub(crate) const URL_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum attempts to create a unique private handoff directory.
const MAX_DIR_ATTEMPTS: u32 = 64;

/// What `sign-in` is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Say who is signed in. Claude Code renews a login about to end.
    Status,
    /// Sign in with the user's browser.
    Start,
    /// Sign in with a code that the user pastes on stdin.
    StartCode,
    /// Sign out.
    End,
}

/// One line for the daemon.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Report {
    /// The page where the user signs in.
    Open(String),
    /// Who is signed in, or nobody.
    Account(Option<Account>),
}

/// The account, as Claude Code describes it.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    /// The account's e-mail address.
    name: Option<String>,
    /// The plan, such as `max`.
    plan: Option<String>,
    /// When the user must sign in again, as Claude Code writes it.
    ends_at: Option<Value>,
}

/// What one short `claude` command left behind.
struct CommandOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    /// How to describe it if that is of no use.
    failure: String,
}

/// Does `step` and reports the account it leaves.
pub fn run(options: &Options, step: Step, out: &mut impl Write) -> Result<(), String> {
    match step {
        Step::Status => {}
        Step::Start => start(options, out)?,
        Step::StartCode => {
            sign_in_code::start(options, io::BufReader::new(io::stdin()), out)?;
        }
        Step::End => end(options)?,
    }
    let account = account(options)?;
    if matches!(step, Step::Start | Step::StartCode) && account.is_none() {
        return Err("Claude Code ended the sign-in without an account".into());
    }
    if step == Step::End && account.is_some() {
        return Err("Claude Code is still signed in after logout".into());
    }
    say(out, &Report::Account(account))
}

fn end(options: &Options) -> Result<(), String> {
    let out = output(options, &["auth", "logout"])?;
    if out.status.success() {
        Ok(())
    } else {
        Err(out.failure)
    }
}

/// Reports the page where the user signs in.
pub(crate) fn say_open(out: &mut impl Write, url: String) -> Result<(), String> {
    say(out, &Report::Open(url))
}

fn say(out: &mut impl Write, report: &Report) -> Result<(), String> {
    let line = serde_json::to_string(report).map_err(|err| err.to_string())?;
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|err| err.to_string())
}

fn account(options: &Options) -> Result<Option<Account>, String> {
    let out = output(options, &["auth", "status", "--json"])?;
    // Nobody signed in is also a failure exit, so the answer decides.
    let status: Value = serde_json::from_slice(&out.stdout).map_err(|_| out.failure)?;
    match status["loggedIn"].as_bool() {
        Some(true) => {}
        Some(false) => return Ok(None),
        None => return Err("Claude Code did not say if someone is signed in".into()),
    }
    let text = |key: &str| status[key].as_str().map(str::to_owned);
    Ok(Some(Account {
        name: text("email"),
        plan: text("subscriptionType"),
        ends_at: Some(status["loginExpiresAt"].clone()).filter(|at| !at.is_null()),
    }))
}

/// Runs `claude args` and collects what it leaves.
fn output(options: &Options, args: &[&str]) -> Result<CommandOutput, String> {
    let out = Command::new(&options.claude)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| spawn_error(&options.claude, &err))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let what = format!("`claude {}` failed", args.join(" "));
    let failure = format_unexpected_exit(&what, Some(out.status), &stderr);
    Ok(CommandOutput {
        status: out.status,
        stdout: out.stdout,
        failure,
    })
}

/// Stdio and stderr forwarding settings for [`run_sign_in_process`].
pub(crate) struct SignInProcess {
    pub(crate) stdin: Stdio,
    pub(crate) stdout: Stdio,
    pub(crate) quiet_stderr: bool,
}

/// Runs Claude Code's own sign-in, and reports its page as soon as it wants
/// to open it. Claude Code gets the answer from the browser by itself.
fn start(options: &Options, out: &mut impl Write) -> Result<(), String> {
    let io = SignInProcess {
        stdin: Stdio::null(),
        // It repeats the address there, with a code to paste by hand.
        stdout: Stdio::null(),
        quiet_stderr: false,
    };
    run_sign_in_process(
        options,
        io,
        |child, link| (follow(child, link, options.sign_in_timeout, out), ()),
        |stderr, ()| stderr,
    )
}

/// Spawns `claude auth login --claudeai` in a temporary private link directory,
/// drives it with `follow`, and cleans up the directory and child on exit.
pub(crate) fn run_sign_in_process<S>(
    options: &Options,
    io: SignInProcess,
    follow: impl FnOnce(&mut Child, &Path) -> (Result<ExitStatus, String>, S),
    redact_stderr: impl FnOnce(String, S) -> String,
) -> Result<(), String> {
    let dir = create_link_dir().map_err(|err| err.to_string())?;
    let result = run_sign_in_process_in_dir(options, &dir, io, follow, redact_stderr);
    let _ = fs::remove_dir_all(&dir);
    result
}

fn run_sign_in_process_in_dir<S>(
    options: &Options,
    dir: &Path,
    io: SignInProcess,
    follow: impl FnOnce(&mut Child, &Path) -> (Result<ExitStatus, String>, S),
    redact_stderr: impl FnOnce(String, S) -> String,
) -> Result<(), String> {
    let this = env::current_exe().map_err(|err| err.to_string())?;
    let link = dir.join("link");
    let mut child = Command::new(&options.claude)
        .args(["auth", "login", "--claudeai"])
        .env(BROWSER_ENV, this)
        .env(LINK_ENV, &link)
        .stdin(io.stdin)
        .stdout(io.stdout)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| spawn_error(&options.claude, &err))?;
    let stderr = child.stderr.take().map(if io.quiet_stderr {
        StderrCapture::spawn_quiet
    } else {
        StderrCapture::spawn
    });
    let (ended, state) = follow(&mut child, &link);
    if ended.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if ended.as_ref().is_ok_and(ExitStatus::success) {
        return Ok(());
    }
    let stderr = stderr.map_or_else(String::new, |s| s.finish(STDERR_DRAIN_TIMEOUT));
    let stderr = redact_stderr(stderr, state);
    let status = ended.map_err(|err| format_unexpected_exit(&err, None, &stderr))?;
    let what = "Claude Code could not sign in";
    Err(format_unexpected_exit(what, Some(status), &stderr))
}

fn create_link_dir() -> io::Result<PathBuf> {
    create_link_dir_in(&env::temp_dir())
}

fn create_link_dir_in(base: &Path) -> io::Result<PathBuf> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    let pid = process::id();
    for attempt in 0..MAX_DIR_ATTEMPTS {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let hi = RandomState::new().hash_one((pid, nanos, attempt, 0_u8));
        let lo = RandomState::new().hash_one((pid, nanos, attempt, 1_u8));
        let path = base.join(format!(
            "ruvi-sign-in-{pid}-{nanos:x}-{hi:016x}{lo:016x}-{attempt}"
        ));
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique sign-in directory",
    ))
}

fn follow(
    child: &mut Child,
    link: &Path,
    timeout: Duration,
    out: &mut impl Write,
) -> Result<ExitStatus, String> {
    let started = Instant::now();
    let url_timeout = URL_TIMEOUT.min(timeout);
    let mut told = false;
    loop {
        // Asked before reading, so an address left just before the exit counts.
        let ended = child.try_wait().map_err(|err| err.to_string())?;
        if !told && let Some(url) = read_link(link).map_err(|err| err.to_string())? {
            say(out, &Report::Open(url))?;
            told = true;
        }
        if let Some(status) = ended {
            return Ok(status);
        }
        check_sign_in_timeout(started, told, url_timeout, timeout)?;
        thread::sleep(POLL);
    }
}

/// Checks whether a running sign-in exceeded its URL or overall timeout.
pub(crate) fn check_sign_in_timeout(
    started: Instant,
    told: bool,
    url_timeout: Duration,
    timeout: Duration,
) -> Result<(), String> {
    let waited = started.elapsed();
    if !told && waited >= url_timeout {
        return Err(format!(
            "Claude Code did not provide a sign-in URL within {}s",
            url_timeout.as_secs()
        ));
    }
    if waited >= timeout {
        return Err(format!(
            "Claude Code sign-in timed out after {}s",
            timeout.as_secs()
        ));
    }
    Ok(())
}

pub(crate) fn validate_link_url(url: &str) -> io::Result<()> {
    let plain = url.bytes().all(|byte| byte.is_ascii_graphic());
    let host = url.strip_prefix("https://").filter(|rest| !rest.is_empty());
    if host.is_none() || !plain || url.len() as u64 > MAX_LINK_BYTES {
        return Err(io::Error::other("not an address to sign in at"));
    }
    Ok(())
}

fn read_link(link: &Path) -> io::Result<Option<String>> {
    let file = match fs::File::open(link) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut buf = Vec::new();
    file.take(MAX_LINK_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_LINK_BYTES {
        return Err(io::Error::other("not an address to sign in at"));
    }
    let url =
        String::from_utf8(buf).map_err(|_| io::Error::other("not an address to sign in at"))?;
    validate_link_url(&url)?;
    Ok(Some(url))
}

/// When Claude Code started this program as its browser, leaves the address
/// for the driver that waits for it and says so.
pub fn act_as_browser(args: &[OsString]) -> Option<io::Result<()>> {
    let link = PathBuf::from(env::var_os(LINK_ENV)?);
    let [url] = args else {
        return Some(Err(io::Error::other("expected one address")));
    };
    Some(leave_link(&link, &url.to_string_lossy()))
}

fn leave_link(link: &Path, url: &str) -> io::Result<()> {
    validate_link_url(url)?;
    // Renamed into place, so the driver never reads half of it.
    let part = link.with_extension("part");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&part)?;
    file.write_all(url.as_bytes())?;
    drop(file);
    fs::rename(&part, link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_link_url_checks_scheme_and_length() {
        assert!(validate_link_url("https://example.com/sign-in").is_ok());
        let max_url = format!(
            "https://{}",
            "a".repeat(usize::try_from(MAX_LINK_BYTES).unwrap() - "https://".len())
        );
        assert!(validate_link_url(&max_url).is_ok());

        let too_long = format!("{max_url}a");
        assert!(validate_link_url(&too_long).is_err());
        assert!(validate_link_url("http://example.com/sign-in").is_err());
        assert!(validate_link_url("file:///etc/passwd").is_err());
        assert!(validate_link_url("").is_err());
        assert!(validate_link_url("https://").is_err());
        assert!(validate_link_url("https://a b").is_err());
        assert!(validate_link_url("https://a\x07b").is_err());
        assert!(validate_link_url("https://a\u{202e}b").is_err());
    }

    #[test]
    fn read_link_handles_missing_valid_and_invalid_files() {
        let dir = create_link_dir().unwrap();
        let link = dir.join("link");

        assert_eq!(read_link(&link).unwrap(), None);

        let legit = "https://example.com/sign-in?state=ok";
        leave_link(&link, legit).unwrap();
        assert_eq!(read_link(&link).unwrap().as_deref(), Some(legit));

        fs::write(&link, "http://marker.invalid/injected").unwrap();
        assert!(read_link(&link).is_err());

        let oversized = format!(
            "https://{}",
            "b".repeat(usize::try_from(MAX_LINK_BYTES).unwrap() + 100)
        );
        fs::write(&link, oversized).unwrap();
        assert!(read_link(&link).is_err());

        fs::write(&link, [0xff_u8, 0xfe, 0xfd]).unwrap();
        assert!(read_link(&link).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn leave_link_refuses_preexisting_part_file() {
        let dir = create_link_dir().unwrap();
        let link = dir.join("link");
        let part = link.with_extension("part");
        fs::write(&part, "preexisting").unwrap();

        let err = leave_link(&link, "https://example.com/sign-in").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_and_link_have_restrictive_modes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = create_link_dir().unwrap();
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "dir mode was {dir_mode:o}");

        let link = dir.join("link");
        leave_link(&link, "https://example.com/sign-in").unwrap();
        let file_mode = fs::metadata(&link).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "file mode was {file_mode:o}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_sign_in_timeout_reports_url_and_total_timeouts() {
        let now = Instant::now();
        let url_timeout = Duration::from_secs(1);
        let timeout = Duration::from_secs(2);

        assert!(check_sign_in_timeout(now, false, url_timeout, timeout).is_ok());

        let past_url = now.checked_sub(Duration::from_secs(1)).unwrap();
        let err = check_sign_in_timeout(past_url, false, url_timeout, timeout).unwrap_err();
        assert_eq!(err, "Claude Code did not provide a sign-in URL within 1s");
        assert!(check_sign_in_timeout(past_url, true, url_timeout, timeout).is_ok());

        let past_total = now.checked_sub(Duration::from_secs(2)).unwrap();
        let err = check_sign_in_timeout(past_total, true, url_timeout, timeout).unwrap_err();
        assert_eq!(err, "Claude Code sign-in timed out after 2s");
    }
}
