//! `sign-in` against a scripted fake `claude auth`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

fn new_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ruvi-sign-in-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sign_in(dir: &Path, step: &str) -> Output {
    let claude = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude-auth.sh");
    Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
        .arg("--claude")
        .arg(claude)
        .args(["sign-in", step])
        .env("CLAUDE_CONFIG_DIR", dir)
        .env("TMPDIR", dir)
        .output()
        .unwrap()
}

fn reports(output: &Output) -> Vec<Value> {
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn signs_in_with_the_browser_shows_the_account_and_signs_out() {
    let dir = new_dir("whole");
    let nobody = json!({ "account": null });
    // Only these fields: anything else Claude Code says stays out.
    let account = json!({ "account": {
        "name": "someone@example.com", "plan": "max", "endsAt": "2027-01-01T00:00:00Z",
    }});
    assert_eq!(
        reports(&sign_in(&dir, "status")),
        std::slice::from_ref(&nobody)
    );
    let open = json!({ "open": "https://example.com/sign-in?a=b&c=d" });
    assert_eq!(reports(&sign_in(&dir, "start")), [open, account.clone()]);
    assert_eq!(reports(&sign_in(&dir, "status")), [account]);
    assert_eq!(reports(&sign_in(&dir, "end")), [nobody]);
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_failed_sign_in_says_why() {
    let dir = new_dir("failed");
    std::fs::write(dir.join("fail"), "").unwrap();
    let output = sign_in(&dir, "start");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the page was closed"), "{stderr}");
}
