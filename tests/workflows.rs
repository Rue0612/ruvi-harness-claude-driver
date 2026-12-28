//! Checks on the GitHub Actions workflows that no pull request run covers.

use std::path::Path;

fn workflow_text(workflow: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".github/workflows")
        .join(workflow);
    std::fs::read_to_string(&path).unwrap()
}

fn concurrency_group(workflow: &str) -> String {
    workflow_text(workflow)
        .lines()
        .find_map(|line| line.trim().strip_prefix("group: "))
        .unwrap()
        .to_owned()
}

fn job_lines<'a>(workflow: &'a str, job: &str) -> Vec<&'a str> {
    let header = format!("  {job}:");
    let mut lines = workflow.lines().skip_while(|line| *line != header);
    assert!(lines.next().is_some(), "missing job `{job}`");
    lines
        .take_while(|line| {
            let is_next_job = line.starts_with("  ")
                && !line.starts_with("   ")
                && !line.trim_start().starts_with('#');
            let is_top_level = !line.is_empty() && !line.starts_with(' ') && !line.starts_with('#');
            !is_next_job && !is_top_level
        })
        .collect()
}

fn job_steps<'a>(job: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut steps = Vec::new();
    let mut current: Option<Vec<&'a str>> = None;
    for line in job {
        if let Some(rest) = line.strip_prefix("      - ") {
            if let Some(step) = current.replace(vec![rest.trim()]) {
                steps.push(step);
            }
        } else if let Some(step) = current.as_mut() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                step.push(trimmed);
            }
        }
    }
    if let Some(step) = current {
        steps.push(step);
    }
    steps
}

/// `release.yml` calls `ci.yml`, where `github.workflow` is the caller's
/// name. A shared group makes GitHub cancel the CI job as a deadlock, so a
/// version tag would never publish.
#[test]
fn release_and_the_ci_it_calls_use_different_concurrency_groups() {
    assert!(concurrency_group("ci.yml").contains("github.workflow"));
    assert!(!concurrency_group("release.yml").contains("github.workflow"));
}

/// `ci.yml` only runs unit tests on Linux, so `release.yml` must run
/// `cargo test --locked` inside `build-macos` before packaging macOS release
/// assets.
#[test]
fn release_runs_cargo_test_on_macos_before_packaging() {
    let text = workflow_text("release.yml");
    let macos_job = job_lines(&text, "build-macos");
    assert!(
        macos_job
            .iter()
            .any(|line| line.trim() == "runs-on: macos-latest"),
        "build-macos job must run on macos-latest"
    );

    let steps = job_steps(&macos_job);
    let test_idx = steps
        .iter()
        .position(|step| {
            step.contains(&"name: Test")
                && step.contains(&"run: cargo test --locked")
                && !step.iter().any(|line| line.starts_with("if:"))
        })
        .expect("release.yml build-macos job must have a Test step running cargo test --locked");
    let package_idx = steps
        .iter()
        .position(|step| step.contains(&"name: Package"))
        .expect("release.yml build-macos job must have a Package step");

    assert!(
        test_idx < package_idx,
        "macOS Test step must run before Package"
    );
}
