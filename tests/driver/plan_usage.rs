//! How much of the user's plan is used, told to the daemon.

use serde_json::json;

use crate::support::Daemon;

/// The answer names each limit, and no turn ran for it.
#[test]
fn tells_each_limit_of_the_plan() {
    let mut daemon = Daemon::start("plan-usage", &[]);
    let id = daemon.request("driver/plan_usage", &json!({}));
    let (events, response) = daemon.until_response(&id);
    assert_eq!(events, [] as [serde_json::Value; 0]);
    assert_eq!(
        response["result"],
        json!({ "plan": { "name": "Max plan", "limits": [
            { "name": "5 hours", "usedPercent": 38, "renewsAt": 1_798_839_600 },
            { "name": "Week", "usedPercent": 62, "renewsAt": null },
            { "name": "Week, Fable", "usedPercent": 91, "renewsAt": 1_799_053_200 },
        ] } })
    );
    assert_eq!(daemon.claude_runs().len(), 1);
    assert!(daemon.claude_prompts()[0].contains("\"skip_behaviors\":true"));
    assert!(daemon.close().success());
}
