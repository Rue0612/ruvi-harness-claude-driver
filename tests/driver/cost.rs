//! What each turn cost, told to the daemon.

use serde_json::{Value, json};

use crate::prompt;
use crate::support::Daemon;

/// Claude Code reports the running total of a resumed session, and the daemon
/// adds `usage` events up, so each event must carry only its turn's cost.
#[test]
fn usage_carries_the_cost_of_the_turn_not_of_the_session() {
    let mut daemon = Daemon::start("cost", &[]);
    let session = daemon.open_session();
    let costs: Vec<Value> = (0..3)
        .map(|_| {
            let id = prompt(&mut daemon, &session, "SCENARIO:running-total", "build");
            let (events, _) = daemon.until_response(&id);
            events
                .iter()
                .find(|event| event["type"] == "usage")
                .expect("no usage event")["cost_micros"]
                .clone()
        })
        .collect();
    // Totals are 0.25, 1.00 and 2.25 dollars.
    assert_eq!(costs, [json!(250_000), json!(750_000), json!(1_250_000)]);
    assert!(daemon.close().success());
}

/// A chat goes on in a new driver process each time its agent starts again,
/// and Claude Code reports what the whole session cost.
#[test]
fn a_new_process_does_not_count_the_session_again() {
    let home = std::env::temp_dir().join(format!("ruvi-claude-home-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".claude/projects")).unwrap();
    // The fake counts its runs in the log, which both processes share.
    let log = home.join("runs.log");
    let env = [
        ("HOME", home.to_str().unwrap()),
        ("FAKE_CLAUDE_LOG", log.to_str().unwrap()),
    ];
    let mut session = Value::Null;
    let mut costs = Vec::new();
    for name in ["cost-first", "cost-second"] {
        let mut daemon = Daemon::start_with_env(name, &[], &env);
        let params = json!({ "cwd": daemon.dir, "resumeSessionId": session });
        let id = daemon.request("driver/session_open", &params);
        let (_, opened) = daemon.until_response(&id);
        session = opened["result"]["sessionId"].clone();
        let id = prompt(
            &mut daemon,
            session.as_str().unwrap(),
            "SCENARIO:running-total",
            "build",
        );
        let (events, _) = daemon.until_response(&id);
        let usage = events.iter().find(|event| event["type"] == "usage");
        costs.push(usage.expect("no usage event")["cost_micros"].clone());
        assert!(daemon.close().success());
    }
    std::fs::remove_dir_all(&home).unwrap();
    // Totals are 0.25 and 1.00 dollars.
    assert_eq!(costs, [json!(250_000), json!(750_000)]);
}
