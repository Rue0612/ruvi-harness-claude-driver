//! Integration tests for first-turn failure retry and session state preservation.

use serde_json::json;

use super::prompt;
use super::support::{self, Daemon};

/// First-turn auth, image, and spawn failures keep `--session-id` and
/// `capsule_context` for retry; turn two after completion uses `--resume`.
#[test]
fn first_turn_failures_preserve_session_state_for_retry() {
    let mut daemon = Daemon::start("retry-login", &[]);
    let session = daemon.open_session_with_capsule("CAPSULE:ctx");
    let id = prompt(&mut daemon, &session, "SCENARIO:not-logged-in", "build");
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32002);
    daemon.assert_retry_then_resume(&session, "CAPSULE:ctx", 1);
    assert!(daemon.close().success());

    let mut daemon = Daemon::start("retry-image", &[]);
    let session = daemon.open_session_with_capsule("CAPSULE:ctx");
    let bad_img = daemon.dir.join("not-an-image.txt");
    std::fs::write(&bad_img, "plain text").unwrap();
    let params = json!({
        "sessionId": session, "prompt": "SCENARIO:text", "mode": "build", "images": [bad_img],
    });
    let id = daemon.request("driver/prompt", &params);
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32000);
    assert_eq!(daemon.claude_runs(), Vec::<String>::new());
    daemon.assert_retry_then_resume(&session, "CAPSULE:ctx", 0);
    assert!(daemon.close().success());

    let late = std::env::temp_dir().join(format!("ruvi-late-claude-{}.sh", std::process::id()));
    let _ = std::fs::remove_file(&late);
    let mut daemon = Daemon::start_with_claude("retry-spawn", &late, &[], &[], None);
    let session = daemon.open_session_with_capsule("CAPSULE:ctx");
    let id = prompt(&mut daemon, &session, "SCENARIO:text", "build");
    assert_eq!(daemon.until_response(&id).1["error"]["code"], -32000);
    std::fs::copy(support::fake_claude(), &late).unwrap();
    daemon.assert_retry_then_resume(&session, "CAPSULE:ctx", 0);
    assert!(daemon.close().success());
    let _ = std::fs::remove_file(&late);
}
