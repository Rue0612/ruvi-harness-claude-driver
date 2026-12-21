//! One queue for everything the driver waits on.
//!
//! The daemon's stdin and, during a turn, Claude Code's stdout each get a
//! reader thread that forwards bounded lines here, so the driver's single
//! loop can answer a cancel or a permission while Claude Code is working.

use std::io::{BufRead, BufReader, Read};
use std::sync::mpsc::SyncSender;
use std::thread;

use crate::rpc::{self, Line};

/// Largest accepted line from Claude Code. Tool results can be large; a
/// longer line is skipped, never buffered.
pub const CLAUDE_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum unread frames buffered in a driver inbox channel before pipe
/// backpressure pauses the reader thread.
pub const MAX_PENDING_RPC_FRAMES: usize = 64;

/// A line from one of the two peers.
#[derive(Debug)]
pub enum Input {
    /// From the daemon (stdin). `Err` carries a read error.
    Daemon(Result<Line, String>),
    /// From the stdout of the Claude Code process of turn `turn`.
    /// [`Line::Eof`] means it closed.
    Claude {
        /// Which process wrote it; a stopped turn's late lines are dropped.
        turn: u64,
        /// The line.
        line: Line,
    },
}

/// Forwards the daemon's lines until end of input or a read error.
pub fn spawn_daemon_reader(input: impl Read + Send + 'static, tx: SyncSender<Input>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(input);
        loop {
            let line = rpc::read_line(&mut reader, rpc::MAX_LINE_BYTES).map_err(|e| e.to_string());
            let last = matches!(line, Ok(Line::Eof) | Err(_));
            if tx.send(Input::Daemon(line)).is_err() || last {
                return;
            }
        }
    });
}

/// Forwards Claude Code's stdout lines, tagged with `turn`, then one
/// [`Line::Eof`].
pub fn spawn_claude_reader(output: impl Read + Send + 'static, tx: SyncSender<Input>, turn: u64) {
    thread::spawn(move || {
        let mut reader = BufReader::new(output);
        loop {
            let line = read_claude_line(&mut reader);
            let last = line == Line::Eof;
            if tx.send(Input::Claude { turn, line }).is_err() || last {
                return;
            }
        }
    });
}

fn read_claude_line(reader: &mut impl BufRead) -> Line {
    rpc::read_line(reader, CLAUDE_MAX_LINE_BYTES).unwrap_or(Line::Eof)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::io::Cursor;
    use std::sync::mpsc::{self, TrySendError};

    use super::*;

    /// A bounded inbox rejects additional non-blocking sends once
    /// [`MAX_PENDING_RPC_FRAMES`] frames are queued, and accepts again as soon
    /// as the consumer drains one frame.
    #[test]
    fn bounded_channel_enforces_frame_limit() {
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING_RPC_FRAMES);
        for idx in 0..MAX_PENDING_RPC_FRAMES {
            tx.try_send(Input::Claude {
                turn: 1,
                line: Line::Text(format!("frame-{idx}")),
            })
            .expect("channel should accept up to MAX_PENDING_RPC_FRAMES");
        }
        let overflow = tx.try_send(Input::Claude {
            turn: 1,
            line: Line::Text("overflow".into()),
        });
        assert!(matches!(overflow, Err(TrySendError::Full(_))));
        let _ = rx.recv().expect("first frame");
        tx.try_send(Input::Claude {
            turn: 1,
            line: Line::Text("after-drain".into()),
        })
        .expect("slot should be free after one recv");
    }

    /// Streams longer than [`MAX_PENDING_RPC_FRAMES`] flow through the bounded
    /// reader without losing or reordering frames.
    #[test]
    fn claude_reader_streams_beyond_channel_capacity() {
        const EXTRA_FRAMES: usize = 16;
        let total = MAX_PENDING_RPC_FRAMES + EXTRA_FRAMES;
        let mut payload = String::new();
        for idx in 0..total {
            let _ = writeln!(payload, "line-{idx}");
        }
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING_RPC_FRAMES);
        spawn_claude_reader(Cursor::new(payload.into_bytes()), tx, 7);
        for idx in 0..total {
            match rx.recv().expect("expected frame") {
                Input::Claude {
                    turn: 7,
                    line: Line::Text(text),
                } => assert_eq!(text, format!("line-{idx}")),
                other => panic!("unexpected frame {other:?}"),
            }
        }
        assert!(matches!(
            rx.recv().expect("expected eof"),
            Input::Claude {
                turn: 7,
                line: Line::Eof
            }
        ));
    }
}
