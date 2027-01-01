//! What a first turn that fails leaves behind: the session is created once,
//! and its context reaches Claude Code once.

use std::path::Path;

use serde_json::{Value, json};

use super::prompt;
use super::support::{Daemon, fake_claude, harness_server};

const CONTEXT: &str = "CONTEXT of the chat";

fn open(daemon: &mut Daemon) -> String {
    let params = json!({
        "taskId": "t1",
        "cwd": daemon.dir,
        "capsuleContext": CONTEXT,
        "mcp_servers": [harness_server()],
    });
    let id = daemon.request("driver/session_open", &params);
    let (_, response) = daemon.until_response(&id);
    let session = response["result"]["sessionId"].as_str();
    session.unwrap_or_else(|| panic!("{response}")).to_owned()
}

/// The answer to `text`.
fn answer(daemon: &mut Daemon, session: &str, text: &str) -> Value {
    let id = prompt(daemon, session, text, "build");
    daemon.until_response(&id).1
}

/// The last run of Claude Code: the flag that named `session`, and whether it
/// got the context.
fn last_run(daemon: &Daemon, session: &str) -> (&'static str, bool) {
    let runs = daemon.claude_runs();
    let run = runs.last().expect("a run");
    let flags = ["--session-id", "--resume"];
    let flag = flags
        .into_iter()
        .find(|flag| run.contains(&format!("{flag} {session}")))
        .unwrap_or_else(|| panic!("{run}"));
    let prompts = daemon.claude_prompts();
    (flag, prompts.last().expect("a message").contains(CONTEXT))
}

/// The next message creates the session with its context, and the one after it
/// resumes it.
fn assert_created_then_resumed(daemon: &mut Daemon, session: &str) {
    for expected in [("--session-id", true), ("--resume", false)] {
        let response = answer(daemon, session, "SCENARIO:text");
        assert_eq!(response["result"]["stopReason"], "completed", "{response}");
        assert_eq!(last_run(daemon, session), expected);
    }
}

/// Claude Code stores the session, context and all, before it refuses for the
/// lack of a login. So the message sent after signing in resumes it.
#[test]
fn a_message_sent_again_after_signing_in_resumes_the_session() {
    let mut daemon = Daemon::start("first-login", &[]);
    let session = open(&mut daemon);
    let refused = answer(&mut daemon, &session, "SCENARIO:not-logged-in");
    assert_eq!(refused["error"]["code"], -32002);
    assert_eq!(last_run(&daemon, &session), ("--session-id", true));
    let response = answer(&mut daemon, &session, "SCENARIO:text");
    assert_eq!(response["result"]["stopReason"], "completed", "{response}");
    assert_eq!(last_run(&daemon, &session), ("--resume", false));
    assert!(daemon.close().success());
}

/// An image that can't be read fails before Claude Code starts.
#[test]
fn a_bad_image_keeps_the_first_turn() {
    let mut daemon = Daemon::start("first-image", &[]);
    let session = open(&mut daemon);
    let image = daemon.dir.join("not-an-image.txt");
    std::fs::write(&image, "plain text").unwrap();
    let id = daemon.request(
        "driver/prompt",
        &json!({
            "sessionId": session, "prompt": "SCENARIO:text", "mode": "build", "images": [image],
        }),
    );
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32000);
    assert_eq!(daemon.claude_runs(), Vec::<String>::new());
    assert_created_then_resumed(&mut daemon, &session);
    assert!(daemon.close().success());
}

/// Claude Code is not there at the first message, for example in the middle
/// of an update.
#[test]
fn a_failed_start_keeps_the_first_turn() {
    let name = format!("ruvi-late-claude-{}.sh", std::process::id());
    let late = std::env::temp_dir().join(name);
    let _ = std::fs::remove_file(&late);
    let mut daemon = Daemon::start_with_claude("first-start", &late, &[], &[], None);
    let session = open(&mut daemon);
    let failed = answer(&mut daemon, &session, "SCENARIO:text");
    assert_eq!(failed["error"]["code"], -32000);
    link(&fake_claude(), &late);
    assert_created_then_resumed(&mut daemon, &session);
    assert!(daemon.close().success());
    std::fs::remove_file(&late).unwrap();
}

/// A link, since a program that was just written may still be busy.
fn link(to: &Path, at: &Path) {
    std::os::unix::fs::symlink(to, at).unwrap();
}

/// The user stops the first turn before Claude Code stored anything.
#[test]
fn a_first_turn_cancelled_early_is_created_again() {
    let mut daemon = Daemon::start("first-cancel", &[]);
    let session = open(&mut daemon);
    let id = prompt(&mut daemon, &session, "SCENARIO:early-cancel", "build");
    daemon.notify("driver/cancel", &json!({ "sessionId": session }));
    let (_, response) = daemon.until_response(&id);
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert_created_then_resumed(&mut daemon, &session);
    assert!(daemon.close().success());
}

/// Claude Code 2.1.358 killed as it starts leaves a file without a
/// conversation: the id is taken, and there is nothing to resume. The harness
/// is told, and asks the user.
#[test]
fn a_first_turn_killed_at_its_start_says_that_it_is_lost() {
    let mut daemon = Daemon::start("first-killed", &[]);
    let session = open(&mut daemon);
    let killed = answer(&mut daemon, &session, "SCENARIO:crash-signal");
    assert_eq!(killed["error"]["code"], -32000);
    let lost = answer(&mut daemon, &session, "SCENARIO:lost");
    assert_eq!(last_run(&daemon, &session), ("--resume", false));
    assert_eq!(lost["error"]["code"], -32003);
    assert!(daemon.close().success());
}
