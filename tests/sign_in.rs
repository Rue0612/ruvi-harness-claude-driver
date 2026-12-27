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
        let name = entry.unwrap().file_name();
        let name = name.to_string_lossy();
        name.starts_with("ruvi-sign-in-") || name.starts_with("sign-in-link-")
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

#[cfg(unix)]
fn write_executable(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, script).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
#[test]
fn ignores_raced_predictable_temp_file_and_cleans_up_private_dir() {
    use std::process::Stdio;

    for (label, injected) in [
        ("http", "http://marker.invalid/injected-signin"),
        ("https", "https://marker.invalid/injected-signin"),
    ] {
        let base = new_dir(&format!("race-{label}"));
        let tmp_dir = base.join("tmp");
        let cfg_dir = base.join("cfg");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();

        let started_flag = base.join("started");
        let stub = base.join("stub-claude.sh");
        write_executable(
            &stub,
            &format!(
                r#"#!/bin/sh
login="$CLAUDE_CONFIG_DIR/login"
case "$*" in
  "auth status --json")
    printf '{{"loggedIn":true,"email":"someone@example.com","subscriptionType":"max","loginExpiresAt":"2027-01-01T00:00:00Z"}}\n' ;;
  "auth login --claudeai")
    : > "{}"
    sleep 0.3
    "$BROWSER" 'https://example.com/legit-signin?state=inert-marker' || exit 3
    sleep 0.1
    : > "$login" ;;
  *) exit 9 ;;
esac
"#,
                started_flag.display()
            ),
        );

        let child = Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
            .arg("--claude")
            .arg(&stub)
            .args(["sign-in", "start"])
            .env("CLAUDE_CONFIG_DIR", &cfg_dir)
            .env("TMPDIR", &tmp_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let driver_pid = child.id();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !started_flag.exists() {
            assert!(Instant::now() < deadline, "stub did not start in time");
            std::thread::sleep(Duration::from_millis(10));
        }

        let legacy_path = tmp_dir.join(format!("sign-in-link-{driver_pid}"));
        std::fs::write(&legacy_path, injected).unwrap();

        let output = child.wait_with_output().unwrap();
        let parsed = reports(&output);
        let open = json!({ "open": "https://example.com/legit-signin?state=inert-marker" });
        assert_eq!(parsed[0], open, "{parsed:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains("marker.invalid"), "{stdout}");

        // Remove only the attacker-planted file; TMPDIR must have no leftover
        // driver files or directories.
        std::fs::remove_file(&legacy_path).unwrap();
        let left: Vec<_> = std::fs::read_dir(&tmp_dir).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(unix)]
#[test]
fn handoff_directory_is_0700_and_link_file_is_0600() {
    let base = new_dir("modes");
    let tmp_dir = base.join("tmp");
    let cfg_dir = base.join("cfg");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();

    let report_path = base.join("modes.txt");
    let stub = base.join("stub-claude.sh");
    write_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
umask 022
login="$CLAUDE_CONFIG_DIR/login"
case "$*" in
  "auth status --json")
    printf '{{"loggedIn":true,"email":"someone@example.com","subscriptionType":"max","loginExpiresAt":"2027-01-01T00:00:00Z"}}\n' ;;
  "auth login --claudeai")
    "$BROWSER" 'https://example.com/sign-in?mode=check' || exit 3
    link_dir="$(dirname "$RUVI_SIGN_IN_LINK")"
    printf '%s\n%s\n' "$link_dir" "$RUVI_SIGN_IN_LINK" > "{}"
    dir_mode="$(stat -c '%a' "$link_dir" 2>/dev/null || stat -f '%Lp' "$link_dir")"
    file_mode="$(stat -c '%a' "$RUVI_SIGN_IN_LINK" 2>/dev/null || stat -f '%Lp' "$RUVI_SIGN_IN_LINK")"
    printf '%s %s\n' "$dir_mode" "$file_mode" > "{}"
    sleep 0.1
    : > "$login" ;;
  *) exit 9 ;;
esac
"#,
            base.join("paths.txt").display(),
            report_path.display()
        ),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
        .arg("--claude")
        .arg(&stub)
        .args(["sign-in", "start"])
        .env("CLAUDE_CONFIG_DIR", &cfg_dir)
        .env("TMPDIR", &tmp_dir)
        .output()
        .unwrap();
    let parsed = reports(&output);
    assert_eq!(
        parsed[0],
        json!({ "open": "https://example.com/sign-in?mode=check" })
    );

    let recorded = std::fs::read_to_string(&report_path).unwrap();
    assert_eq!(recorded.trim(), "700 600");

    let left: Vec<_> = std::fs::read_dir(&tmp_dir).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn follow_rejects_non_https_and_oversized_urls() {
    let oversized = format!("https://{}", "x".repeat(4096));
    for (label, payload) in [
        ("non-https", "http://marker.invalid/injected-signin"),
        ("oversized", oversized.as_str()),
    ] {
        let base = new_dir(&format!("invalid-{label}"));
        let tmp_dir = base.join("tmp");
        let cfg_dir = base.join("cfg");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();

        let payload_file = base.join("payload.txt");
        std::fs::write(&payload_file, payload).unwrap();

        let stub = base.join("stub-claude.sh");
        write_executable(
            &stub,
            &format!(
                r#"#!/bin/sh
case "$*" in
  "auth login --claudeai")
    cp "{}" "$RUVI_SIGN_IN_LINK"
    sleep 5 ;;
  *) exit 9 ;;
esac
"#,
                payload_file.display()
            ),
        );

        let output = Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
            .arg("--claude")
            .arg(&stub)
            .args(["sign-in", "start"])
            .env("CLAUDE_CONFIG_DIR", &cfg_dir)
            .env("TMPDIR", &tmp_dir)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{label}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.trim().is_empty(),
            "{label}: unexpected stdout {stdout}"
        );

        let left: Vec<_> = std::fs::read_dir(&tmp_dir).unwrap().collect();
        assert!(left.is_empty(), "{label}: {left:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
