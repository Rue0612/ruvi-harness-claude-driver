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
/// Guidance shown when a pasted line is not a complete code.
const INVALID_CODE_MESSAGE: &str =
    "that is not the whole code: copy all of it, including the # in the middle";
/// Error reported when standard input closes before a valid code arrives.
const INPUT_CLOSED_MESSAGE: &str = "sign-in cancelled: input closed before a code was received";

enum Event {
    /// The page whose answer is a code.
    Page(String),
    /// A line read from standard input.
    Typed(String),
    /// Standard input reached EOF.
    InputClosed,
    /// Reading from standard input failed.
    InputError(String),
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
    let mut tx = Some(tx);
    let mut stdin = child.stdin.take();
    let mut typed = Some(typed);
    let mut last_error: Option<String> = None;
    let started = Instant::now();
    let timeout = options.sign_in_timeout;
    let url_timeout = URL_TIMEOUT.min(timeout);
    let mut told = false;
    loop {
        match rx.recv_timeout(POLL) {
            Ok(Event::Page(url)) if !told => {
                sign_in::say_open(out, url)?;
                told = true;
                if let (Some(typed), Some(tx)) = (typed.take(), tx.take()) {
                    read_code(typed, tx);
                }
            }
            Ok(Event::Typed(line)) if stdin.is_some() => {
                handle_typed(&line, &mut stdin, code, &mut last_error)?;
            }
            Ok(Event::InputClosed) if stdin.is_some() => {
                return Err(last_error.unwrap_or_else(|| INPUT_CLOSED_MESSAGE.to_owned()));
            }
            Ok(Event::InputError(err)) if stdin.is_some() => {
                return Err(format!("could not read the code: {err}"));
            }
            Ok(Event::Page(_) | Event::Typed(_) | Event::InputClosed | Event::InputError(_))
            | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if stdin.is_some() {
                    return Err(last_error.unwrap_or_else(|| INPUT_CLOSED_MESSAGE.to_owned()));
                }
                thread::sleep(POLL);
            }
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

fn handle_typed(
    line: &str,
    stdin: &mut Option<ChildStdin>,
    code: &mut Option<String>,
    last_error: &mut Option<String>,
) -> Result<(), String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Err(err) = validate_code(trimmed) {
        let _ = writeln!(io::stderr(), "{err}");
        *last_error = Some(err.to_owned());
        return Ok(());
    }
    if let Some(child_stdin) = stdin.take() {
        *code = Some(trimmed.to_owned());
        give(child_stdin, trimmed)?;
    }
    Ok(())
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

fn read_code(mut typed: impl BufRead + Send + 'static, tx: Sender<Event>) {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let limit = MAX_CODE_BYTES + 2;
        loop {
            buf.clear();
            match (&mut typed).take(limit).read_until(b'\n', &mut buf) {
                Ok(0) => {
                    let _ = tx.send(Event::InputClosed);
                    return;
                }
                Ok(_) => {
                    let line = if buf.len() as u64 == limit && !buf.ends_with(b"\n") {
                        if let Err(err) = drain_line(&mut typed) {
                            let _ = tx.send(Event::InputError(err.to_string()));
                            return;
                        }
                        "\u{fffd}".to_owned()
                    } else {
                        let content = buf.strip_suffix(b"\n").unwrap_or(&buf);
                        let content = content.strip_suffix(b"\r").unwrap_or(content);
                        if content.len() as u64 > MAX_CODE_BYTES {
                            "\u{fffd}".to_owned()
                        } else {
                            String::from_utf8_lossy(content).into_owned()
                        }
                    };
                    if tx.send(Event::Typed(line)).is_err() {
                        return;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Event::InputError(err.to_string()));
                    return;
                }
            }
        }
    });
}

fn drain_line(reader: &mut impl BufRead) -> io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            reader.consume(pos + 1);
            return Ok(());
        }
        let len = available.len();
        reader.consume(len);
    }
}

/// Checks that `code` looks like a complete Claude sign-in code.
fn validate_code(code: &str) -> Result<(), &'static str> {
    let whole = code
        .split_once(CODE_JOINT)
        .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty());
    if !whole
        || code.len() as u64 > MAX_CODE_BYTES
        || !code.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(INVALID_CODE_MESSAGE);
    }
    Ok(())
}

/// Writes the validated code to Claude Code, whose input then ends.
fn give(mut stdin: ChildStdin, code: &str) -> Result<(), String> {
    writeln!(stdin, "{code}").map_err(|err| format!("could not give the code: {err}"))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin broken"))
        }
    }

    #[test]
    fn validate_code_checks_shape_characters_and_length() {
        assert!(validate_code("left#right").is_ok());
        let max_code = format!(
            "a#{}",
            "b".repeat(usize::try_from(MAX_CODE_BYTES).unwrap() - 2)
        );
        assert!(validate_code(&max_code).is_ok());

        assert!(validate_code(&format!("{max_code}c")).is_err());
        assert!(validate_code("").is_err());
        assert!(validate_code("nohash").is_err());
        assert!(validate_code("#right").is_err());
        assert!(validate_code("left#").is_err());
        assert!(validate_code("left # right").is_err());
        assert!(validate_code("left#right\u{fffd}").is_err());
    }

    #[test]
    fn read_code_drains_oversized_lines_and_emits_eof() {
        let oversized = format!(
            "SECRET#{}TAIL\ngood#state\n",
            "x".repeat(usize::try_from(MAX_CODE_BYTES).unwrap() + 100)
        );
        let (tx, rx) = mpsc::channel();
        read_code(Cursor::new(oversized.into_bytes()), tx);

        let events: Vec<_> = rx.iter().collect();
        assert_eq!(events.len(), 3);
        assert!(
            matches!(&events[0], Event::Typed(line) if validate_code(line).is_err() && !line.contains("SECRET") && !line.contains("TAIL"))
        );
        assert!(matches!(&events[1], Event::Typed(line) if line == "good#state"));
        assert!(matches!(&events[2], Event::InputClosed));
    }

    #[test]
    fn read_code_emits_input_error() {
        let (tx, rx) = mpsc::channel();
        read_code(BufReader::new(FailingReader), tx);

        let events: Vec<_> = rx.iter().collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Event::InputError(msg) if msg.contains("stdin broken")));
    }
}
