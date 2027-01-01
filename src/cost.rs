//! Turns Claude Code's cost figure into the cost of one turn.
//!
//! The daemon adds `usage` events up. Since Claude Code 2.1.277 a resumed
//! session restores what it had spent, so `total_cost_usd` is the session's
//! running total; earlier releases start each process at zero.
//!
//! So the driver has to know what it already reported, also when another
//! process of it did. It keeps that beside Claude Code's conversations, the
//! one place that lasts as long as the session does.

use std::path::{Path, PathBuf};
use std::{fs, io};

/// First Claude Code release whose `total_cost_usd` includes what the
/// resumed session had already spent.
const CUMULATIVE_SINCE: (u64, u64, u64) = (2, 1, 277);

/// Where Claude Code keeps its conversations, in the home.
pub(crate) const CONVERSATIONS: &str = ".claude/projects";
/// The driver's own folder there.
const KEPT_DIR: &str = "ruvi-harness-claude-driver";
/// Longest total read back: the digits of the largest one.
const MAX_KEPT_BYTES: u64 = 20;

/// What one session has already reported as spent.
///
/// Without what an earlier driver process kept, the first turn of a resumed
/// session reports the whole history: too much rather than too little.
#[derive(Clone, Debug, Default)]
pub struct CostMeter {
    total_micros: u64,
    /// Holds the total for the next driver process.
    file: Option<PathBuf>,
}

impl CostMeter {
    /// The meter of session `id`, a UUID, with what was kept in `home`.
    pub fn of_session(id: &str, home: Option<&Path>) -> Self {
        let file = home.map(|home| home.join(CONVERSATIONS).join(KEPT_DIR).join(id));
        let kept = file.as_deref().and_then(read_total);
        Self {
            total_micros: kept.unwrap_or_default(),
            file,
        }
    }

    /// The cost of the turn whose result reported `reported_micros`, from
    /// Claude Code `version`. An unknown version is read as a per-turn figure,
    /// which can only count too much. Absent figures stay `None` and do not
    /// forget the running total so far.
    pub fn turn_cost(
        &mut self,
        reported_micros: Option<u64>,
        version: Option<&str>,
    ) -> Option<u64> {
        let reported = reported_micros?;
        // A zero figure must not forget the total so far.
        if reported == 0 || !version.is_some_and(is_running_total) {
            return Some(reported);
        }
        // A total below the last one means Claude Code started over.
        let turn = reported.checked_sub(self.total_micros).unwrap_or(reported);
        self.total_micros = reported;
        if let Some(Err(err)) = self.file.as_deref().map(|file| keep_total(file, reported)) {
            eprintln!("ruvi-harness-claude-driver: the session's cost is not kept: {err}");
        }
        Some(turn)
    }
}

fn read_total(file: &Path) -> Option<u64> {
    let kept = fs::metadata(file).ok()?;
    if !kept.is_file() || kept.len() > MAX_KEPT_BYTES {
        return None;
    }
    fs::read_to_string(file).ok()?.parse().ok()
}

fn keep_total(file: &Path, total: u64) -> io::Result<()> {
    if let Some(dir) = file.parent()
        && let Err(err) = fs::create_dir(dir)
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(err);
    }
    // Whole or not at all: half a number would be a wrong one.
    let next = file.with_extension("next");
    fs::write(&next, total.to_string())?;
    fs::rename(&next, file)
}

fn is_running_total(version: &str) -> bool {
    let mut parts = version
        .split(['.', '-', '+', ' '])
        .map(|part| part.parse::<u64>().ok());
    let mut next = || parts.next().flatten();
    matches!(
        (next(), next(), next()),
        (Some(major), Some(minor), Some(patch)) if (major, minor, patch) >= CUMULATIVE_SINCE
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Releases from 2.1.277 report a running total, so only the growth is
    /// the turn's cost.
    #[test]
    fn running_totals_become_turn_costs() {
        for version in ["2.1.277", "2.1.346", "2.2.0", "3.0.0-beta.1"] {
            let mut meter = CostMeter::default();
            assert_eq!(
                meter.turn_cost(Some(100), Some(version)),
                Some(100),
                "{version}"
            );
            assert_eq!(
                meter.turn_cost(Some(130), Some(version)),
                Some(30),
                "{version}"
            );
            assert_eq!(
                meter.turn_cost(Some(130), Some(version)),
                Some(0),
                "{version}"
            );
        }
    }

    /// Older releases already report one turn; subtracting would lose money.
    #[test]
    fn older_and_unknown_releases_are_passed_through() {
        for version in [Some("2.1.276"), Some("1.9.999"), Some("new"), None] {
            let mut meter = CostMeter::default();
            assert_eq!(
                meter.turn_cost(Some(100), version),
                Some(100),
                "{version:?}"
            );
            assert_eq!(
                meter.turn_cost(Some(130), version),
                Some(130),
                "{version:?}"
            );
            assert_eq!(meter.turn_cost(None, version), None, "{version:?}");
        }
    }

    /// What was kept is used only when it is a whole number, and a home
    /// where nothing can be kept changes nothing.
    #[test]
    fn a_damaged_or_missing_total_counts_too_much() {
        let home = std::env::temp_dir().join(format!("ruvi-cost-{}", std::process::id()));
        let kept = home.join(CONVERSATIONS).join(KEPT_DIR);
        let total = |id| CostMeter::of_session(id, Some(&home)).total_micros;
        let mut meter = CostMeter::of_session("a", Some(&home));
        assert_eq!(meter.turn_cost(Some(100), Some("2.1.346")), Some(100));
        assert_eq!((total("a"), home.exists()), (0, false));
        fs::create_dir_all(home.join(CONVERSATIONS)).unwrap();
        assert_eq!(meter.turn_cost(Some(130), Some("2.1.346")), Some(30));
        assert_eq!((total("a"), total("b")), (130, 0));
        for damaged in ["", "-1", "13x", "99999999999999999999999"] {
            fs::write(kept.join("a"), damaged).unwrap();
            assert_eq!(total("a"), 0, "{damaged}");
        }
        fs::remove_dir_all(&home).unwrap();
    }

    /// A lower total is a fresh count, and a missing or zero figure keeps the total.
    #[test]
    fn restarts_and_missing_figures_never_undercount() {
        let mut meter = CostMeter::default();
        let version = Some("2.1.346");
        assert_eq!(meter.turn_cost(Some(100), version), Some(100));
        assert_eq!(meter.turn_cost(None, version), None);
        assert_eq!(meter.turn_cost(Some(0), version), Some(0));
        assert_eq!(meter.turn_cost(Some(120), version), Some(20));
        assert_eq!(meter.turn_cost(Some(50), version), Some(50));
        assert_eq!(meter.turn_cost(Some(60), version), Some(10));
    }
}
