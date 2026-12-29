//! `sign-in start-code`: the sign-in for when the browser's answer can't reach
//! this computer. Claude Code's page then shows a code, which the user pastes
//! and the driver hands to Claude Code. The code is never printed.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Instant;
use std::{env, thread};

use crate::options::Options;
use crate::sign_in::{self, BROWSER_ENV, LINK_ENV, MAX_LINK_BYTES, POLL, URL_TIMEOUT};
use crate::stderr_capture::{
    STDERR_DRAIN_TIMEOUT, StderrCapture, format_unexpected_exit, spawn_error,
};

/// Longest code the driver takes.
const MAX_CODE_BYTES: u64 = 4096;
/// What joins the two parts of Claude's code.
const CODE_JOINT: char = '#';

enum Event {
    /// The page whose answer is a code.
    Page(String),
    /// The line the user pasted.
    Typed(String),
}

/// Runs Claude Code's sign-in, reports the page that shows a code, and gives
/// Claude Code the line read from `typed`.
pub fn start(
    options: &Options,
    typed: impl BufRead + Send + 'static,
    out: &mut impl Write,
) -> Result<(), String> {
    // Claude Code opens its own page too; the address is left here, unused.
    let dir = sign_in::create_link_dir().map_err(|err| err.to_string())?;
    let result = start_in_dir(options, &dir, typed, out);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn start_in_dir(
    options: &Options,
    dir: &Path,
    typed: impl BufRead + Send + 'static,
    out: &mut impl Write,
) -> Result<(), String> {
    let this = env::current_exe().map_err(|err| err.to_string())?;
    let mut child = Command::new(&options.claude)
        .args(["auth", "login", "--claudeai"])
        .env(BROWSER_ENV, this)
        .env(LINK_ENV, dir.join("link"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| spawn_error(&options.claude, &err))?;
    // Not forwarded: it goes to the log, and it may repeat the code.
    let stderr = child.stderr.take().map(StderrCapture::spawn_quiet);
    let mut code = None;
    let ended = follow(&mut child, options, typed, &mut code, out);
    if ended.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if ended.as_ref().is_ok_and(ExitStatus::success) {
        return Ok(());
    }
    let stderr = stderr.map_or_else(String::new, |s| s.finish(STDERR_DRAIN_TIMEOUT));
    let stderr = hide(&stderr, code.as_deref());
    match ended {
        Ok(status) => Err(format_unexpected_exit(
            "Claude Code could not sign in",
            Some(status),
            &stderr,
        )),
        Err(err) => Err(format_unexpected_exit(&err, None, &stderr)),
    }
}

/// `text` without the code or either of its parts, should Claude Code repeat
/// them.
fn hide(text: &str, code: Option<&str>) -> String {
    let parts = code.into_iter().flat_map(|code| code.split(CODE_JOINT));
    parts
        .filter(|part| !part.is_empty())
        .fold(text.to_owned(), |text, part| text.replace(part, "…"))
}

fn follow(
    child: &mut Child,
    options: &Options,
    typed: impl BufRead + Send + 'static,
    code: &mut Option<String>,
    out: &mut impl Write,
) -> Result<ExitStatus, String> {
    let (tx, rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        read_page(stdout, tx.clone());
    }
    let mut stdin = child.stdin.take();
    let mut typed = Some(typed);
    let started = Instant::now();
    let timeout = options.sign_in_timeout;
    let url_timeout = URL_TIMEOUT.min(timeout);
    let mut told = false;
    loop {
        match rx.recv_timeout(POLL) {
            Ok(Event::Page(url)) if !told => {
                sign_in::say_open(out, url)?;
                told = true;
                if let Some(typed) = typed.take() {
                    read_code(typed, tx.clone());
                }
            }
            Ok(Event::Typed(line)) => {
                let line = line.trim().to_owned();
                *code = Some(line.clone());
                give(stdin.take(), &line)?;
            }
            Ok(Event::Page(_)) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => thread::sleep(POLL),
        }
        if let Some(status) = child.try_wait().map_err(|err| err.to_string())? {
            return Ok(status);
        }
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
    }
}

/// Sends the first address Claude Code prints, and drains the rest.
fn read_page(stdout: impl Read + Send + 'static, tx: Sender<Event>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            let taken = (&mut reader)
                .take(MAX_LINK_BYTES + 1)
                .read_until(b'\n', &mut line);
            if !matches!(taken, Ok(1..)) {
                return;
            }
            let text = String::from_utf8_lossy(&line);
            let url = text.trim();
            if sign_in::validate_link_url(url).is_ok() {
                let _ = tx.send(Event::Page(url.to_owned()));
                break;
            }
        }
        let _ = io::copy(&mut reader, &mut io::sink());
    });
}

fn read_code(typed: impl BufRead + Send + 'static, tx: Sender<Event>) {
    thread::spawn(move || {
        let mut line = String::new();
        if matches!(typed.take(MAX_CODE_BYTES).read_line(&mut line), Ok(1..)) {
            let _ = tx.send(Event::Typed(line));
        }
    });
}

/// Writes the code to Claude Code, whose input then ends.
fn give(stdin: Option<ChildStdin>, code: &str) -> Result<(), String> {
    let whole = code
        .split_once(CODE_JOINT)
        .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty());
    if !whole || !code.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(
            "that is not the whole code: copy all of it, including the # in the middle".into(),
        );
    }
    let Some(mut stdin) = stdin else {
        return Err("Claude Code takes only one code".into());
    };
    writeln!(stdin, "{code}").map_err(|err| format!("could not give the code: {err}"))
}
