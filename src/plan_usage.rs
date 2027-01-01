//! How much of the user's Claude plan is used (`driver/plan_usage`).
//!
//! Claude Code answers it with its `/usage` data. It asks the model API's own
//! site with the agents' login, runs no turn and spends no tokens. Its maker
//! calls the answer experimental, so anything unknown in it is left out.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use crate::claude_cmd;
use crate::options::Options;
use crate::probe;
use crate::translate::sanitize;

/// The limits that every plan has, as Claude Code and the user call them.
const WINDOWS: [(&str, &str); 2] = [("five_hour", "5 hours"), ("seven_day", "Week")];
/// Weekly limits of one model. Claude Code names them in `model_scoped`.
const MODEL_WINDOW: &str = "Week";
/// Most of those that are told.
const MAX_MODEL_WINDOWS: usize = 4;
/// Most characters of a name that comes from the provider.
const MAX_NAME_CHARS: usize = 20;
/// All of a limit.
const FULL: f64 = 100.0;

/// The user's plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlanUsage {
    /// Its name, such as `Max plan`.
    pub name: String,
    /// What is known of its limits. Empty when Claude Code could not find out.
    pub limits: Vec<Limit>,
}

/// One limit of a plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    /// Its name, such as `5 hours`.
    pub name: String,
    /// How much of it is used, rounded up: what is left is never less than
    /// what the user reads.
    pub used_percent: u8,
    /// When it starts again, in seconds since 1970.
    pub renews_at: Option<u64>,
}

/// Asks Claude Code. `None` when the login has no plan, as with an API key.
pub fn ask(options: &Options, cwd: &Path) -> Result<Option<PlanUsage>, String> {
    let command = claude_cmd::plan_usage_command(options, cwd);
    let request = json!({ "subtype": "get_usage", "skip_behaviors": true });
    let answer = probe::ask(options, command, &request)?;
    if answer["subtype"] != "success" {
        let error = answer["error"].as_str().unwrap_or("unknown error");
        return Err(format!("Claude Code did not say the plan's usage: {error}"));
    }
    Ok(read(&answer["response"]))
}

fn read(usage: &Value) -> Option<PlanUsage> {
    if usage["rate_limits_available"] != true {
        return None;
    }
    let limits = &usage["rate_limits"];
    let shared = WINDOWS
        .iter()
        .filter_map(|(key, name)| limit((*name).to_owned(), &limits[*key]));
    let by_model = limits["model_scoped"].as_array().into_iter().flatten();
    let by_model = by_model.take(MAX_MODEL_WINDOWS).filter_map(|window| {
        let model = short(window["display_name"].as_str()?);
        limit(format!("{MODEL_WINDOW}, {model}"), window)
    });
    Some(PlanUsage {
        name: plan_name(usage["subscription_type"].as_str()),
        limits: shared.chain(by_model).collect(),
    })
}

/// `Max plan` for `max`.
fn plan_name(kind: Option<&str>) -> String {
    let kind = short(kind.unwrap_or_default());
    let mut letters = kind.chars();
    match letters.next() {
        Some(first) => format!("{}{} plan", first.to_uppercase(), letters.as_str()),
        None => "Plan".to_owned(),
    }
}

fn short(name: &str) -> String {
    sanitize(name).chars().take(MAX_NAME_CHARS).collect()
}

fn limit(name: String, window: &Value) -> Option<Limit> {
    let used = window["utilization"].as_f64()?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=100"
    )]
    let used_percent = used.ceil().clamp(0.0, FULL) as u8;
    Some(Limit {
        name,
        used_percent,
        renews_at: window["resets_at"].as_str().and_then(unix_seconds),
    })
}

/// Seconds since 1970 of an ISO 8601 time in UTC, as Claude Code writes it:
/// `2027-01-04T09:00:00.5+00:00` or `2027-01-04T09:00:00Z`.
fn unix_seconds(time: &str) -> Option<u64> {
    const DAYS_BEFORE_MONTH: [u64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let utc = time.strip_suffix('Z').or(time.strip_suffix("+00:00"))?;
    let (date, clock) = utc.split_once('T')?;
    let clock = clock.split('.').next()?;
    let [year, month, day] = numbers(date, '-')?;
    let [hour, minute, second] = numbers(clock, ':')?;
    let in_range = (1970..=9999).contains(&year)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second <= 60;
    let month = usize::try_from(month).ok()?.checked_sub(1)?;
    let before_month = DAYS_BEFORE_MONTH.get(month).filter(|_| in_range)?;
    // Leap days up to this date: the one of its own year counts from March on.
    let leap_year = if month >= 2 { year } else { year - 1 };
    let leap_days = |year: u64| year / 4 - year / 100 + year / 400;
    let days =
        (year - 1970) * 365 + leap_days(leap_year) - leap_days(1969) + before_month + day - 1;
    Some(((days * 24 + hour) * 60 + minute) * 60 + second)
}

/// The three numbers of `text`, which `between` keeps apart.
fn numbers(text: &str, between: char) -> Option<[u64; 3]> {
    let numbers: Option<Vec<u64>> = text.split(between).map(|part| part.parse().ok()).collect();
    numbers?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(limits: &Value) -> Value {
        json!({ "subscription_type": "max", "rate_limits_available": true, "rate_limits": limits })
    }

    #[test]
    fn a_login_without_a_plan_has_none() {
        let key = json!({ "subscription_type": null, "rate_limits_available": false });
        assert_eq!(read(&key), None);
    }

    /// Nothing known is not nothing used.
    #[test]
    fn what_is_not_known_is_left_out() {
        assert_eq!(read(&usage(&Value::Null)).unwrap().limits, []);
        let partly = json!({ "five_hour": null, "seven_day": { "utilization": null } });
        assert_eq!(read(&usage(&partly)).unwrap().limits, []);
    }

    #[test]
    fn names_from_the_provider_are_short_and_plain() {
        let name = format!("Fa\u{1b}[31mble{}", "x".repeat(99));
        let limits =
            json!({ "model_scoped": vec![json!({ "display_name": name, "utilization": 300 }); 9] });
        let plan = read(&usage(&limits)).unwrap();
        assert_eq!(plan.limits.len(), MAX_MODEL_WINDOWS);
        assert!(!plan.limits[0].name.contains('\u{1b}'));
        assert!(plan.limits[0].name.chars().count() <= "Week, ".len() + MAX_NAME_CHARS);
        assert_eq!(plan.limits[0].used_percent, 100);
    }

    #[test]
    fn reads_times_in_utc_only() {
        for (time, seconds) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("2000-02-29T12:00:00Z", Some(951_825_600)),
            ("2000-03-01T00:00:00Z", Some(951_868_800)),
            ("2028-12-31T23:59:59.9+00:00", Some(1_861_919_999)),
            ("2027-01-01T21:40:00-03:00", None),
            ("2027-13-01T00:00:00Z", None),
            ("tomorrow", None),
        ] {
            assert_eq!(unix_seconds(time), seconds, "{time}");
        }
    }
}
