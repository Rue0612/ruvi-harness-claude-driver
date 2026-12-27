//! `sign-in` against a scripted fake `claude auth`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn new_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ruvi-sign-in-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sign_in_with_args(dir: &Path, extra_args: &[&str], step: &str) -> Output {
    let claude = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude-auth.sh");
    Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
        .arg("--claude")
        .arg(claude)
        .args(extra_args)
        .args(["sign-in", step])
        .env("CLAUDE_CONFIG_DIR", dir)
        .env("TMPDIR", dir)
        .output()
        .unwrap()
}

fn sign_in(dir: &Path, step: &str) -> Output {
    sign_in_with_args(dir, &[], step)
}

fn reports(output: &Output) -> Vec<Value> {
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn has_link_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("sign-in-link-")
    })
}

#[cfg(unix)]
fn process_is_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .output()
        .is_ok_and(|output| output.status.success())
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

#[test]
fn failed_logout_exits_non_zero_with_stderr() {
    let dir = new_dir("failed-logout");
    std::fs::write(dir.join("login"), "").unwrap();
    std::fs::write(dir.join("fail-logout"), "").unwrap();
    let output = sign_in(&dir, "end");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("keychain is locked"), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn logout_leaving_account_signed_in_exits_non_zero() {
    let dir = new_dir("sticky-logout");
    std::fs::write(dir.join("login"), "").unwrap();
    std::fs::write(dir.join("sticky-login"), "").unwrap();
    let output = sign_in(&dir, "end");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("still signed in"), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn falls_back_to_stdout_url_when_browser_hook_does_not_fire() {
    let dir = new_dir("stdout-fallback");
    std::fs::write(dir.join("no-browser"), "").unwrap();
    let output = sign_in(&dir, "start");
    let open = json!({ "open": "https://example.com/manual" });
    let account = json!({ "account": {
        "name": "someone@example.com", "plan": "max", "endsAt": "2027-01-01T00:00:00Z",
    }});
    assert_eq!(reports(&output), [open, account]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("visit https://example.com/manual"),
        "{stderr}"
    );
}

#[test]
fn sign_in_timeout_before_url_kills_child_and_cleans_up_link_file() {
    let dir = new_dir("timeout-before-url");
    std::fs::write(dir.join("hang"), "").unwrap();
    let started = Instant::now();
    let output = sign_in_with_args(&dir, &["--sign-in-timeout", "1"], "start");
    assert!(!output.status.success(), "{output:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "timed out too slowly: {:?}",
        started.elapsed()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("did not provide a sign-in URL"), "{stderr}");
    assert!(!has_link_files(&dir));
    #[cfg(unix)]
    {
        let pid = std::fs::read_to_string(dir.join("child.pid")).unwrap();
        assert!(!process_is_alive(pid.trim()), "child {pid} still alive");
    }
}

#[test]
fn sign_in_timeout_after_open_kills_child_and_cleans_up_link_file() {
    let dir = new_dir("timeout-after-open");
    std::fs::write(dir.join("hang-after-open"), "").unwrap();
    let started = Instant::now();
    let output = sign_in_with_args(&dir, &["--sign-in-timeout", "1"], "start");
    assert!(!output.status.success(), "{output:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "timed out too slowly: {:?}",
        started.elapsed()
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines,
        [json!({ "open": "https://example.com/sign-in?a=b&c=d" })]
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("timed out"), "{stderr}");
    assert!(!has_link_files(&dir));
    #[cfg(unix)]
    {
        let pid = std::fs::read_to_string(dir.join("child.pid")).unwrap();
        assert!(!process_is_alive(pid.trim()), "child {pid} still alive");
    }
}
