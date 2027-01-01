//! Bounded stderr forwarding and process error classification for Claude Code.
//!
//! Claude Code's stderr is piped so the driver can keep a small ring buffer in
//! memory for error messages while forwarding every byte to the driver's own
//! stderr (which `ruvi-harnessd` writes to `agent.log`).

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::{Child, ChildStderr, ExitStatus};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum stderr bytes retained in memory per Claude Code process.
pub const MAX_CAPTURE_BYTES: usize = 4096;
/// Maximum non-empty lines included in inline error messages.
const MAX_SUMMARY_LINES: usize = 3;
/// Maximum characters included in inline error messages.
const MAX_SUMMARY_CHARS: usize = 240;
/// Grace period for the stderr forwarder thread to drain after process exit.
pub const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

struct SharedState {
    buf: VecDeque<u8>,
    done: bool,
}

/// Captures a bounded tail of a child's stderr while forwarding all bytes to
/// the driver's stderr.
pub struct StderrCapture {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
}

impl StderrCapture {
    /// Starts a background thread reading `stderr`, forwarding bytes to
    /// [`io::stderr`], and keeping the last [`MAX_CAPTURE_BYTES`] bytes.
    #[must_use]
    pub fn spawn(stderr: ChildStderr) -> Self {
        Self::spawn_with_sink(stderr, io::stderr())
    }

    /// Keeps the tail without forwarding anything, for a child that may
    /// repeat a secret.
    #[must_use]
    pub fn spawn_quiet(stderr: ChildStderr) -> Self {
        Self::spawn_with_sink(stderr, io::sink())
    }

    fn spawn_with_sink(
        mut reader: impl Read + Send + 'static,
        mut sink: impl Write + Send + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(SharedState {
                buf: VecDeque::with_capacity(MAX_CAPTURE_BYTES),
                done: false,
            }),
            Condvar::new(),
        ));
        let worker = Arc::clone(&shared);
        thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let bytes = &chunk[..n];
                        let _ = sink.write_all(bytes);
                        let _ = sink.flush();
                        let mut state = worker.0.lock().unwrap_or_else(PoisonError::into_inner);
                        push_bounded(&mut state.buf, bytes, MAX_CAPTURE_BYTES);
                    }
                }
            }
            let mut state = worker.0.lock().unwrap_or_else(PoisonError::into_inner);
            state.done = true;
            worker.1.notify_all();
        });
        Self { shared }
    }

    /// Waits up to `timeout` for stderr EOF, then returns the captured tail as
    /// UTF-8 (lossy).
    #[must_use]
    pub fn finish(self, timeout: Duration) -> String {
        let (lock, condvar) = &*self.shared;
        let deadline = Instant::now() + timeout;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.done {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next, wait) = condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
            if wait.timed_out() {
                break;
            }
        }
        let bytes: Vec<u8> = state.buf.iter().copied().collect();
        drop(state);
        decode_tail(&bytes)
    }
}

fn push_bounded(buf: &mut VecDeque<u8>, bytes: &[u8], cap: usize) {
    if bytes.len() >= cap {
        buf.clear();
        buf.extend(&bytes[bytes.len() - cap..]);
        return;
    }
    let overflow = (buf.len() + bytes.len()).saturating_sub(cap);
    if overflow > 0 {
        buf.drain(..overflow);
    }
    buf.extend(bytes);
}

fn decode_tail(bytes: &[u8]) -> String {
    let start = bytes
        .iter()
        .position(|&b| (b & 0b1100_0000) != 0b1000_0000)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// Waits up to `grace` for `child` to exit, polling every `poll`, then kills
/// and reaps it. Returns `None` if `try_wait` fails.
pub fn reap_child(child: &mut Child, grace: Duration, poll: Duration) -> Option<ExitStatus> {
    let give_up = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= give_up {
                    let _ = child.kill();
                    return child.wait().ok();
                }
                thread::sleep(poll);
            }
            Err(_) => return None,
        }
    }
}

/// Formats a process spawn error, giving actionable guidance when the `claude`
/// executable cannot be found.
#[must_use]
pub fn spawn_error(claude: &OsStr, err: &io::Error) -> String {
    let program = claude.to_string_lossy();
    if err.kind() == io::ErrorKind::NotFound {
        format!(
            "Claude Code executable `{program}` was not found; run `ruvi --sync` to install \
             Claude Code, or install Claude Code manually, set `tool_paths` in your agent \
             config, or pass `--claude <path>`"
        )
    } else {
        format!("could not start Claude Code `{program}`: {err}")
    }
}

/// Formats an unexpected Claude Code exit with its exit code or Unix signal and
/// a compact stderr tail when available.
#[must_use]
pub fn format_unexpected_exit(prefix: &str, status: Option<ExitStatus>, stderr: &str) -> String {
    let base = match status {
        Some(status) => format!("{prefix} ({})", format_exit_status(status)),
        None => prefix.to_owned(),
    };
    match summarize_stderr(stderr) {
        Some(snippet) => format!("{base}: {snippet}"),
        None => base,
    }
}

fn format_exit_status(status: ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exit code {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return format!("signal {sig}");
        }
    }
    status.to_string()
}

/// Returns a bounded single-line summary of the last few non-empty lines of
/// `raw`, or `None` if `raw` contains no printable text.
#[must_use]
pub fn summarize_stderr(raw: &str) -> Option<String> {
    let lines: Vec<String> = raw
        .lines()
        .map(sanitize_line)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(MAX_SUMMARY_LINES);
    let joined = lines[start..].join(" | ");
    Some(truncate_chars(&joined, MAX_SUMMARY_CHARS))
}

fn sanitize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for ch in line.chars() {
        if ch.is_control() {
            if ch == '\t' {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    out.trim().to_owned()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let skip = count - keep;
    let tail: String = text.chars().skip(skip).collect();
    format!("...{tail}")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct SharedSink(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn forwards_all_bytes_while_bounding_memory_buffer() {
        let payload = format!("{}final-error-line\n", "x".repeat(MAX_CAPTURE_BYTES * 2));
        let sink = SharedSink::default();
        let capture =
            StderrCapture::spawn_with_sink(Cursor::new(payload.as_bytes().to_vec()), sink.clone());
        let tail = capture.finish(Duration::from_secs(2));
        let forwarded = sink.0.lock().unwrap().clone();
        assert_eq!(forwarded, payload.as_bytes());
        assert_eq!(tail.len(), MAX_CAPTURE_BYTES);
        assert!(tail.ends_with("final-error-line\n"));
    }

    #[test]
    fn summarizes_last_three_non_empty_lines_and_bounds_length() {
        let raw = "first\n\nsecond\nthird\nfourth\n";
        assert_eq!(
            summarize_stderr(raw).as_deref(),
            Some("second | third | fourth")
        );
        let huge = "a".repeat(MAX_SUMMARY_CHARS * 2);
        let summary = summarize_stderr(&huge).unwrap();
        assert_eq!(summary.chars().count(), MAX_SUMMARY_CHARS);
        assert!(summary.starts_with("..."));
    }

    #[test]
    fn classifies_missing_binary_with_install_and_config_guidance() {
        let err = io::Error::new(io::ErrorKind::NotFound, "No such file or directory");
        let msg = spawn_error(OsStr::new("claude"), &err);
        assert!(msg.contains("claude"), "{msg}");
        assert!(msg.contains("ruvi --sync"), "{msg}");
        assert!(msg.contains("install Claude Code"), "{msg}");
        assert!(msg.contains("tool_paths"), "{msg}");
        assert!(msg.contains("--claude"), "{msg}");
        assert!(!msg.contains("os error"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn reap_child_collects_immediate_exit() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let status = reap_child(
            &mut child,
            Duration::from_secs(2),
            Duration::from_millis(10),
        );
        assert!(status.is_some_and(|s| s.success()));
    }

    #[cfg(unix)]
    #[test]
    fn reap_child_kills_after_grace_period() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .spawn()
            .unwrap();
        let status = reap_child(
            &mut child,
            Duration::from_millis(30),
            Duration::from_millis(10),
        );
        assert!(status.is_some_and(|s| !s.success()));
    }
}
