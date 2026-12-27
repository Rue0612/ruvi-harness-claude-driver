//! Bounded stdout capture and `https://` sign-in URL extraction for
//! `claude auth login --claudeai`.
//!
//! Claude Code prints a manual login URL on stdout alongside opening
//! `BROWSER`. This reader keeps memory and forwarded stderr output bounded to
//! [`MAX_CAPTURE_BYTES`] while capturing the first valid `https://` URL as a
//! fallback if the `BROWSER` hook does not fire.

use std::io::{self, Read, Write};
use std::process::ChildStdout;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::stderr_capture::MAX_CAPTURE_BYTES;

/// Longest address the driver passes on.
pub(super) const MAX_LINK_BYTES: usize = 4096;

struct StdoutState {
    fallback_url: Option<String>,
    done: bool,
}

/// Reads `claude auth login` stdout with bounded memory, forwards bounded
/// manual login lines to driver stderr, and records the first valid `https://`
/// sign-in URL.
pub(super) struct StdoutCapture {
    shared: Arc<(Mutex<StdoutState>, Condvar)>,
}

impl StdoutCapture {
    pub(super) fn spawn(stdout: ChildStdout) -> Self {
        Self::spawn_with_sink(stdout, io::stderr())
    }

    fn spawn_with_sink(
        mut reader: impl Read + Send + 'static,
        mut sink: impl Write + Send + 'static,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(StdoutState {
                fallback_url: None,
                done: false,
            }),
            Condvar::new(),
        ));
        let worker = Arc::clone(&shared);
        thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            let mut line_buf = Vec::new();
            let mut discard_rest = false;
            let mut forwarded = 0usize;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for &byte in &chunk[..n] {
                            if byte == b'\n' {
                                handle_line(&line_buf, &worker, &mut sink, &mut forwarded);
                                line_buf.clear();
                                discard_rest = false;
                            } else if !discard_rest {
                                if line_buf.len() < MAX_CAPTURE_BYTES {
                                    line_buf.push(byte);
                                } else {
                                    discard_rest = true;
                                }
                            }
                        }
                    }
                }
            }
            if !line_buf.is_empty() {
                handle_line(&line_buf, &worker, &mut sink, &mut forwarded);
            }
            let mut state = worker.0.lock().unwrap_or_else(PoisonError::into_inner);
            state.done = true;
            worker.1.notify_all();
        });
        Self { shared }
    }

    pub(super) fn fallback_url(&self) -> Option<String> {
        self.shared
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fallback_url
            .clone()
    }

    pub(super) fn wait_done(&self, timeout: Duration) {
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
    }
}

/// Validates a sign-in URL using the same `https://`, ASCII-graphic, and
/// [`MAX_LINK_BYTES`] rules enforced by `ruvi-harnessd`.
pub(super) fn is_valid_link(url: &str) -> bool {
    url.starts_with("https://")
        && url.len() > "https://".len()
        && url.len() <= MAX_LINK_BYTES
        && url.bytes().all(|byte| byte.is_ascii_graphic())
}

fn handle_line(
    raw: &[u8],
    shared: &(Mutex<StdoutState>, Condvar),
    sink: &mut impl Write,
    forwarded: &mut usize,
) {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim_end_matches('\r');
    if let Some(url) = extract_link_from_line(trimmed) {
        let mut state = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.fallback_url.is_none() {
            state.fallback_url = Some(url);
        }
    }
    let clean = sanitize_line(trimmed);
    if clean.is_empty() || *forwarded >= MAX_CAPTURE_BYTES {
        return;
    }
    let remaining = MAX_CAPTURE_BYTES - *forwarded;
    let slice = truncate_utf8_bytes(&clean, remaining);
    if !slice.is_empty() {
        let _ = writeln!(sink, "{slice}");
        let _ = sink.flush();
        *forwarded = forwarded.saturating_add(slice.len() + 1);
    }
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

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn extract_link_from_line(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let Some(start) = token.find("https://") else {
            continue;
        };
        let candidate = token[start..].trim_end_matches(|ch: char| {
            matches!(ch, ')' | ']' | '>' | '"' | '\'' | ',' | '.' | ';')
        });
        if is_valid_link(candidate) {
            return Some(candidate.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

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
    fn validates_and_extracts_only_plain_https_links() {
        assert_eq!(
            extract_link_from_line("Open (https://claude.ai/oauth/authorize?a=1&b=2)."),
            Some("https://claude.ai/oauth/authorize?a=1&b=2".into())
        );
        for bad in [
            "http://claude.ai/oauth",
            "https://",
            "https://a\u{202e}b",
            "https://a\x07b",
            &format!("https://example.com/{}", "a".repeat(MAX_LINK_BYTES)),
        ] {
            assert_eq!(extract_link_from_line(bad), None, "{bad}");
            assert!(!is_valid_link(bad), "{bad}");
        }
    }

    #[test]
    fn stdout_capture_bounds_forwarding_and_keeps_first_valid_url() {
        let noisy = format!(
            "visit https://example.com/first\nhttps://example.com/second\n{}\n",
            "x".repeat(MAX_CAPTURE_BYTES * 2)
        );
        let sink = SharedSink::default();
        let capture = StdoutCapture::spawn_with_sink(Cursor::new(noisy.into_bytes()), sink.clone());
        capture.wait_done(Duration::from_secs(2));
        assert_eq!(
            capture.fallback_url().as_deref(),
            Some("https://example.com/first")
        );
        let forwarded = sink.0.lock().unwrap().clone();
        assert!(
            forwarded.len() <= MAX_CAPTURE_BYTES + 1,
            "{}",
            forwarded.len()
        );
        let text = String::from_utf8(forwarded).unwrap();
        assert!(text.contains("https://example.com/first"), "{text}");
    }
}
