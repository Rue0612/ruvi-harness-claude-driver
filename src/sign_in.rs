//! `sign-in`: starts, checks and ends the login of the agents, always through
//! the unmodified Claude Code. The driver never reads the login itself, only
//! what `claude auth status` says about it.
//!
//! `ruvi-harnessd` runs it in a sandbox of its own, never in an agent's, with
//! `CLAUDE_CONFIG_DIR` at the directory where that login is kept. Each line
//! on stdout is one [`Report`].

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::{env, fs, process, thread};

use serde::Serialize;
use serde_json::Value;

use crate::options::Options;
use crate::stderr_capture::{
    STDERR_DRAIN_TIMEOUT, StderrCapture, format_unexpected_exit, spawn_error,
};

/// Claude Code opens the sign-in page with the program this names.
const BROWSER_ENV: &str = "BROWSER";
/// Where the driver, started as that program, leaves the page's address.
const LINK_ENV: &str = "RUVI_SIGN_IN_LINK";
/// How often the driver looks for the address and for the end of the login.
const POLL: Duration = Duration::from_millis(50);
/// Longest address the driver passes on.
const MAX_LINK_BYTES: u64 = 4096;

/// What `sign-in` is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Say who is signed in. Claude Code renews a login about to end.
    Status,
    /// Sign in with the user's browser.
    Start,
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

/// Does `step` and reports the account it leaves.
pub fn run(options: &Options, step: Step, out: &mut impl Write) -> Result<(), String> {
    match step {
        Step::Status => {}
        Step::Start => start(options, out)?,
        Step::End => drop(output(options, &["auth", "logout"])?),
    }
    let account = account(options)?;
    if step == Step::Start && account.is_none() {
        return Err("Claude Code ended the sign-in without an account".into());
    }
    say(out, &Report::Account(account))
}

fn say(out: &mut impl Write, report: &Report) -> Result<(), String> {
    let line = serde_json::to_string(report).map_err(|err| err.to_string())?;
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|err| err.to_string())
}

fn account(options: &Options) -> Result<Option<Account>, String> {
    let (stdout, failure) = output(options, &["auth", "status", "--json"])?;
    // Nobody signed in is also a failure exit, so the answer decides.
    let status: Value = serde_json::from_slice(&stdout).map_err(|_| failure)?;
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

/// What `claude args` prints, and how to describe it if that is of no use.
fn output(options: &Options, args: &[&str]) -> Result<(Vec<u8>, String), String> {
    let out = Command::new(&options.claude)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| spawn_error(&options.claude, &err))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let what = format!("`claude {}` failed", args.join(" "));
    let failure = format_unexpected_exit(&what, Some(out.status), &stderr);
    Ok((out.stdout, failure))
}

/// Runs Claude Code's own sign-in, and reports its page as soon as it wants
/// to open it. Claude Code gets the answer from the browser by itself.
fn start(options: &Options, out: &mut impl Write) -> Result<(), String> {
    let this = env::current_exe().map_err(|err| err.to_string())?;
    let link = env::temp_dir().join(format!("sign-in-link-{}", process::id()));
    let _ = fs::remove_file(&link);
    let mut child = Command::new(&options.claude)
        .args(["auth", "login", "--claudeai"])
        .env(BROWSER_ENV, this)
        .env(LINK_ENV, &link)
        .stdin(Stdio::null())
        // It repeats the address there, with a code to paste by hand.
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| spawn_error(&options.claude, &err))?;
    let stderr = child.stderr.take().map(StderrCapture::spawn);
    let ended = follow(&mut child, &link, out);
    if ended.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = fs::remove_file(&link);
    let status = ended?;
    if status.success() {
        return Ok(());
    }
    let stderr = stderr.map_or_else(String::new, |s| s.finish(STDERR_DRAIN_TIMEOUT));
    let what = "Claude Code could not sign in";
    Err(format_unexpected_exit(what, Some(status), &stderr))
}

fn follow(
    child: &mut Child,
    link: &Path,
    out: &mut impl Write,
) -> Result<process::ExitStatus, String> {
    let mut told = false;
    loop {
        if !told && let Ok(url) = fs::read_to_string(link) {
            say(out, &Report::Open(url))?;
            told = true;
        }
        if let Some(status) = child.try_wait().map_err(|err| err.to_string())? {
            return Ok(status);
        }
        thread::sleep(POLL);
    }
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
    if !url.starts_with("https://") || url.len() as u64 > MAX_LINK_BYTES {
        return Err(io::Error::other("not an address to sign in at"));
    }
    // Renamed into place, so the driver never reads half of it.
    let part = link.with_extension("part");
    fs::write(&part, url)?;
    fs::rename(&part, link)
}
