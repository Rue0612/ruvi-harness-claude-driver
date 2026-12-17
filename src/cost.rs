//! Turns Claude Code's cost figure into the cost of one turn.
//!
//! The daemon adds `usage` events up. Since Claude Code 2.1.277 a resumed
//! session restores what it had spent, so `total_cost_usd` is the session's
//! running total; earlier releases start each process at zero.

/// First Claude Code release whose `total_cost_usd` includes what the
/// resumed session had already spent.
const CUMULATIVE_SINCE: (u64, u64, u64) = (2, 1, 277);

/// What one session has already reported as spent.
///
/// A session resumed from another driver process starts from zero here, so
/// its first turn reports the whole history: too much rather than too little.
#[derive(Clone, Copy, Debug, Default)]
pub struct CostMeter {
    total_micros: u64,
}

impl CostMeter {
    /// The cost of the turn whose result reported `reported_micros`, from
    /// Claude Code `version`. An unknown version is read as a per-turn figure,
    /// which can only count too much.
    pub fn turn_cost(&mut self, reported_micros: u64, version: Option<&str>) -> u64 {
        // A result without a figure must not forget the total so far.
        if reported_micros == 0 || !version.is_some_and(is_running_total) {
            return reported_micros;
        }
        // A total below the last one means Claude Code started over.
        let turn = reported_micros
            .checked_sub(self.total_micros)
            .unwrap_or(reported_micros);
        self.total_micros = reported_micros;
        turn
    }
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
            assert_eq!(meter.turn_cost(100, Some(version)), 100, "{version}");
            assert_eq!(meter.turn_cost(130, Some(version)), 30, "{version}");
            assert_eq!(meter.turn_cost(130, Some(version)), 0, "{version}");
        }
    }

    /// Older releases already report one turn; subtracting would lose money.
    #[test]
    fn older_and_unknown_releases_are_passed_through() {
        for version in [Some("2.1.276"), Some("1.9.999"), Some("new"), None] {
            let mut meter = CostMeter::default();
            assert_eq!(meter.turn_cost(100, version), 100, "{version:?}");
            assert_eq!(meter.turn_cost(130, version), 130, "{version:?}");
        }
    }

    /// A lower total is a fresh count, and a missing figure keeps the total.
    #[test]
    fn restarts_and_missing_figures_never_undercount() {
        let mut meter = CostMeter::default();
        let version = Some("2.1.346");
        assert_eq!(meter.turn_cost(100, version), 100);
        assert_eq!(meter.turn_cost(0, version), 0);
        assert_eq!(meter.turn_cost(120, version), 20);
        assert_eq!(meter.turn_cost(50, version), 50);
        assert_eq!(meter.turn_cost(60, version), 10);
    }
}
