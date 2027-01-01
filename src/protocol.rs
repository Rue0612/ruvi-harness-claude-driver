//! Method names and constants of the `ruvi-harness-driver` v1 protocol, as
//! defined by `ruvi-harnessd` (`backend::driver`).

/// Protocol version this driver speaks.
pub const PROTOCOL_VERSION: u64 = 1;

/// Initialize the driver; returns capabilities and the model catalog.
pub const INITIALIZE: &str = "driver/initialize";
/// Open or resume a session in a working directory.
pub const SESSION_OPEN: &str = "driver/session_open";
/// Run one prompt turn, streaming [`EVENT`] notifications.
pub const PROMPT: &str = "driver/prompt";
/// Fork a session (not supported by this driver).
pub const FORK: &str = "driver/fork";
/// How much of the user's plan is used. It runs no turn and spends no tokens.
pub const PLAN_USAGE: &str = "driver/plan_usage";
/// Notification: cancel the running turn.
pub const CANCEL: &str = "driver/cancel";
/// Notification: stop the driver.
pub const SHUTDOWN: &str = "driver/shutdown";
/// Notification from the driver: one streamed event.
pub const EVENT: &str = "driver/event";
/// Request from the driver: may this tool run? The daemon answers
/// `{"decision": "allow"}` to allow; any other answer, or an error, denies.
pub const REQUEST_PERMISSION: &str = "driver/request_permission";
