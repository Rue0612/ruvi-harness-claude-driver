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
    sign_in_with(dir, &[], step)
}

fn sign_in_with(dir: &Path, extra: &[&str], step: &str) -> Output {
    let claude = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude-auth.sh");
    Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
        .arg("--claude")
        .arg(claude)
        .args(extra)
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

#[test]
fn a_failed_or_ineffective_logout_is_an_error() {
    for (flag, why) in [
        ("fail-logout", "keychain is locked"),
        ("sticky-login", "still signed in"),
    ] {
        let dir = new_dir(flag);
        std::fs::write(dir.join("login"), "").unwrap();
        std::fs::write(dir.join(flag), "").unwrap();
        let output = sign_in(&dir, "end");
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(why), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn a_sign_in_that_hangs_is_stopped_and_cleaned_up() {
    for (flag, why, lines) in [
        ("hang", "did not provide a sign-in URL", 0),
        ("hang-after-open", "timed out", 1),
    ] {
        let dir = new_dir(flag);
        std::fs::write(dir.join(flag), "").unwrap();
        let output = sign_in_with(&dir, &["--sign-in-timeout", "2"], "start");
        assert!(!output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.lines().count(), lines, "{stdout}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(why), "{stderr}");
        let pid = std::fs::read_to_string(dir.join("child.pid")).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap();
        assert!(!alive.status.success(), "child {pid} still alive");
        let left = std::fs::read_dir(&dir).unwrap().any(|entry| {
            let name = entry.unwrap().file_name();
            name.to_string_lossy().starts_with("ruvi-sign-in-")
        });
        assert!(!left, "handoff directory left behind");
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
    use std::time::{Duration, Instant};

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

#[cfg(unix)]
fn paste(dir: &Path, lines: &[&str], close_stdin: bool, timeout_secs: u64) -> Output {
    use std::io::Write as _;
    use std::process::Stdio;

    std::fs::write(dir.join("paste"), "").unwrap();
    let claude = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude-auth.sh");
    let timeout = timeout_secs.to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ruvi-harness-claude-driver"))
        .arg("--claude")
        .arg(claude)
        .args(["--sign-in-timeout", &timeout, "sign-in", "start-code"])
        .env("CLAUDE_CONFIG_DIR", dir)
        .env("TMPDIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for line in lines {
        writeln!(stdin, "{line}").unwrap();
    }
    stdin.flush().unwrap();
    if close_stdin {
        drop(stdin);
        child.wait_with_output().unwrap()
    } else {
        // Held open, as the daemon does.
        let output = child.wait_with_output().unwrap();
        drop(stdin);
        output
    }
}

#[cfg(unix)]
fn assert_child_reaped(dir: &Path, label: &str) {
    let pid = std::fs::read_to_string(dir.join("child.pid")).unwrap();
    let alive = Command::new("kill")
        .args(["-0", pid.trim()])
        .output()
        .unwrap();
    assert!(!alive.status.success(), "{label}: child {pid} still alive");
}

#[cfg(unix)]
#[test]
fn signs_in_with_a_pasted_code() {
    let oversized = format!("SECRET#{}TAIL", "x".repeat(4200));
    for (name, lines, close_stdin, expect_retry_hint) in [
        ("open", vec!["good#state"], false, false),
        ("piped-eof", vec!["good#state"], true, false),
        (
            "blank-then-valid",
            vec!["", "   ", "good#state"],
            true,
            false,
        ),
        (
            "malformed-then-valid",
            vec!["SECRETonly", "SECRET # part", &oversized, "good#state"],
            true,
            true,
        ),
    ] {
        let dir = new_dir(&format!("paste-{name}"));
        let output = paste(&dir, &lines, close_stdin, 5);
        let parsed = reports(&output);
        assert_eq!(parsed[0], json!({ "open": "https://example.com/manual" }));
        assert_eq!(parsed[1]["account"]["plan"], "max");
        let printed = format!("{output:?}");
        assert!(!printed.contains("SECRET"), "{name}: {printed}");
        assert!(!printed.contains("TAIL"), "{name}: {printed}");
        assert!(!printed.contains("good#state"), "{name}: {printed}");
        if expect_retry_hint {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("including the #"), "{name}: {stderr}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_pasted_code_is_never_printed_and_a_missing_one_stops_waiting() {
    for (name, lines, why) in [
        ("wrong", &["SECRET#part"][..], "Login failed"),
        ("none", &[][..], "timed out"),
    ] {
        let dir = new_dir(name);
        let output = paste(&dir, lines, false, 3);
        assert!(!output.status.success(), "{name}: {output:?}");
        let printed = format!("{output:?}");
        assert!(printed.contains(why), "{name}: {printed}");
        assert!(!printed.contains("SECRET"), "{name}: {printed}");
        assert_child_reaped(&dir, name);
    }
}

#[cfg(unix)]
#[test]
fn eof_before_valid_code_cancels_promptly_and_reaps_child() {
    use std::time::{Duration, Instant};

    for (name, lines, why) in [
        ("eof-immediate", &[][..], "input closed"),
        ("eof-after-blank", &["", "  "][..], "input closed"),
        ("eof-after-short", &["SECRETonly"][..], "including the #"),
        (
            "eof-after-spaces",
            &["SECRET # part"][..],
            "including the #",
        ),
    ] {
        let dir = new_dir(name);
        let started = Instant::now();
        let output = paste(&dir, lines, true, 30);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "{name}: EOF took {elapsed:?}"
        );
        assert!(!output.status.success(), "{name}: {output:?}");
        let printed = format!("{output:?}");
        assert!(printed.contains(why), "{name}: {printed}");
        assert!(!printed.contains("SECRET"), "{name}: {printed}");
        assert_child_reaped(&dir, name);
    }
}
