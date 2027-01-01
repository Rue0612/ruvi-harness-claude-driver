//! `ruvi-harness-claude-driver`: a `ruvi-harness-driver` v1 driver that runs
//! the unmodified Claude Code CLI headless.
//!
//! `ruvi-harnessd` starts it inside the agent sandbox (Zone A) and talks to it
//! over stdin/stdout. Diagnostics go to stderr, which the daemon writes to the
//! agent log; stdout carries protocol messages only.

mod claude_cmd;
mod content;
#[cfg(test)]
mod contract_tests;
mod cost;
mod events;
mod inbox;
mod options;
mod plan_usage;
mod probe;
mod protocol;
mod rpc;
mod server;
mod session_id;
mod sign_in;
mod sign_in_code;
mod stderr_capture;
mod tools;
mod translate;
mod turn;

use std::fmt::Display;
use std::io;
use std::process::ExitCode;
use std::sync::mpsc;

use options::Command;

/// Exit code for a command line the driver cannot use.
const EXIT_USAGE: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(left) = sign_in::act_as_browser(&args) {
        return finish(left);
    }
    let options = match options::parse(args) {
        Ok(Command::Run(options)) => options,
        Ok(Command::SignIn(options, step)) => {
            return finish(sign_in::run(&options, step, &mut io::stdout()));
        }
        Ok(Command::Help) => {
            print!("{}", options::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("ruvi-harness-claude-driver: {err}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let (tx, rx) = mpsc::sync_channel(inbox::MAX_PENDING_RPC_FRAMES);
    inbox::spawn_daemon_reader(io::stdin(), tx.clone());
    server::Driver::new(options, io::stdout(), rx, tx).run();
    ExitCode::SUCCESS
}

fn finish(done: Result<(), impl Display>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ruvi-harness-claude-driver: {err}");
            ExitCode::FAILURE
        }
    }
}
