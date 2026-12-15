//! One queue for everything the driver waits on.
//!
//! The daemon's stdin and, during a turn, Claude Code's stdout each get a
//! reader thread that forwards bounded lines here, so the driver's single
//! loop can answer a cancel or a permission while Claude Code is working.

use std::io::{BufRead, BufReader, Read};
use std::sync::mpsc::Sender;
use std::thread;

use crate::rpc::{self, Line};

/// Largest accepted line from Claude Code. Tool results can be large; a
/// longer line is skipped, never buffered.
pub const CLAUDE_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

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
pub fn spawn_daemon_reader(input: impl Read + Send + 'static, tx: Sender<Input>) {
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
pub fn spawn_claude_reader(output: impl Read + Send + 'static, tx: Sender<Input>, turn: u64) {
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
