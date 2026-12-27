//! Newline-delimited JSON-RPC 2.0 framing toward `ruvi-harnessd`.
//!
//! One JSON value per line on stdin and stdout, as the daemon's bounded stdio
//! transport expects. Lines longer than [`MAX_LINE_BYTES`] are refused so a
//! broken peer cannot make the driver allocate without bound.
//!
//! # Why this module stays self-contained
//!
//! Per `AGENTS.md` Rule 3, `ruvi-harness-claude-driver` forbids git
//! dependencies and depends only on `serde` and `serde_json`, so it does not
//! import `ruvi-plugin-sdk::jsonrpc`. Keep its framing and error codes aligned
//! with the shared protocol while preserving two intentional differences:
//!
//! - **Oversized frames are drained:** [`read_line`] discards bytes up to the
//!   next `\n` and reports [`Line::TooLarge`] so the driver can stay synchronized
//!   on the stream, whereas `ruvi-plugin-sdk::jsonrpc::read_bounded_line` stops
//!   immediately after `max_bytes + 2` bytes for connection-teardown callers.
//! - **Lossy UTF-8 decoding:** [`read_line`] decodes non-UTF-8 bytes via
//!   `String::from_utf8_lossy` so malformed lines become JSON parse errors
//!   instead of terminating the reader with `io::ErrorKind::InvalidData`.

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

/// Largest accepted line, matching the daemon's `MAX_JSONRPC_LINE_BYTES`.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// JSON-RPC version string.
const JSONRPC_VERSION: &str = "2.0";

/// Standard JSON-RPC error codes used by the driver.
pub mod codes {
    /// The line was not valid JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// The value was not a valid request object.
    pub const INVALID_REQUEST: i64 = -32600;
    /// The method is unknown.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// The parameters did not match the method.
    pub const INVALID_PARAMS: i64 = -32602;
    /// Claude Code failed or reported an error (implementation-defined range).
    pub const CLAUDE_ERROR: i64 = -32000;
    /// A request arrived while a turn was still running.
    pub const BUSY: i64 = -32001;
}

/// One decoded line received from the daemon.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// A call that expects a response.
    Request {
        /// Request id to echo in the response.
        id: Value,
        /// Method name.
        method: String,
        /// Parameters (`null` when absent).
        params: Value,
    },
    /// A call without an id.
    Notification {
        /// Method name.
        method: String,
        /// Parameters (`null` when absent).
        params: Value,
    },
    /// The daemon's answer to a request the driver sent.
    Response {
        /// Id of the driver's request.
        id: Value,
        /// `Ok(result)` or `Err(error object)`.
        outcome: Result<Value, Value>,
    },
}

/// Why a received line could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The line is not JSON.
    Parse(String),
    /// The JSON is not a JSON-RPC 2.0 object (batches are refused too).
    Invalid(String),
}

/// Decodes one line into an [`Incoming`] message.
pub fn decode(line: &str) -> Result<Incoming, DecodeError> {
    let value: Value =
        serde_json::from_str(line).map_err(|err| DecodeError::Parse(err.to_string()))?;
    let Value::Object(mut map) = value else {
        return Err(DecodeError::Invalid("expected a JSON object".into()));
    };
    let params = map.remove("params").unwrap_or(Value::Null);
    let id = map.remove("id");
    match (map.remove("method"), id) {
        (Some(Value::String(method)), Some(id)) => Ok(Incoming::Request { id, method, params }),
        (Some(Value::String(method)), None) => Ok(Incoming::Notification { method, params }),
        (Some(_), _) => Err(DecodeError::Invalid("method must be a string".into())),
        (None, Some(id)) => {
            let outcome = match (map.remove("result"), map.remove("error")) {
                (Some(result), None) => Ok(result),
                (None, Some(error)) => Err(error),
                _ => {
                    return Err(DecodeError::Invalid(
                        "response needs result or error".into(),
                    ));
                }
            };
            Ok(Incoming::Response { id, outcome })
        }
        (None, None) => Err(DecodeError::Invalid("missing method and id".into())),
    }
}

/// Result of reading one bounded line.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// A complete line, without its newline.
    Text(String),
    /// A line longer than the limit; it was skipped.
    TooLarge,
    /// End of input.
    Eof,
}

/// Reads one line of at most `limit` bytes; longer lines are drained and
/// reported as [`Line::TooLarge`].
pub fn read_line(reader: &mut impl BufRead, limit: usize) -> io::Result<Line> {
    let mut buf = Vec::new();
    let mut too_large = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if too_large {
                Line::TooLarge
            } else if buf.is_empty() {
                Line::Eof
            } else {
                Line::Text(String::from_utf8_lossy(&buf).into_owned())
            });
        }
        let (taken, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (chunk.len(), false),
        };
        let content = if done { &chunk[..taken - 1] } else { chunk };
        if !too_large && buf.len() + content.len() <= limit {
            buf.extend_from_slice(content);
        } else {
            too_large = true;
            buf.clear();
        }
        reader.consume(taken);
        if done {
            return Ok(if too_large {
                Line::TooLarge
            } else {
                Line::Text(String::from_utf8_lossy(&buf).into_owned())
            });
        }
    }
}

/// Writes JSON-RPC messages, one per line, flushing after each.
pub struct Outbox<W: Write> {
    out: W,
    next_id: u64,
}

impl<W: Write> Outbox<W> {
    /// Wraps a writer (stdout in production).
    pub const fn new(out: W) -> Self {
        Self { out, next_id: 0 }
    }

    /// Sends a successful response.
    pub fn respond(&mut self, id: &Value, result: &Value) -> io::Result<()> {
        self.write(&json!({ "jsonrpc": JSONRPC_VERSION, "id": id, "result": result }))
    }

    /// Sends an error response.
    pub fn respond_error(&mut self, id: &Value, code: i64, message: &str) -> io::Result<()> {
        self.write(&json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "error": { "code": code, "message": message },
        }))
    }

    /// Sends a notification.
    pub fn notify(&mut self, method: &str, params: &Value) -> io::Result<()> {
        self.write(&json!({ "jsonrpc": JSONRPC_VERSION, "method": method, "params": params }))
    }

    /// Sends a request and returns the id it used.
    pub fn request(&mut self, method: &str, params: &Value) -> io::Result<Value> {
        self.next_id += 1;
        let id = Value::String(format!("driver-{}", self.next_id));
        self.write(&json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "method": method,
            "params": params,
        }))?;
        Ok(id)
    }

    /// Gives back the inner writer (used by tests).
    #[cfg(test)]
    pub fn into_inner(self) -> W {
        self.out
    }

    fn write(&mut self, value: &Value) -> io::Result<()> {
        let encoded = serde_json::to_string(value)?;
        writeln!(self.out, "{encoded}")?;
        self.out.flush()
    }
}

#[cfg(test)]
#[path = "rpc_tests.rs"]
mod tests;
