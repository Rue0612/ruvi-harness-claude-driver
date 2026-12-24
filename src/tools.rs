//! The closed list of tools a turn may have.
//!
//! Claude Code reads and edits files itself. Commands go through the
//! harness's own MCP server, which asks the user and runs them with no
//! network. The list is given with `--tools` and [`check`]ed against what
//! Claude Code reports.

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::claude_cmd::Mode;
use crate::options::BuildPermissionMode;

/// Claude Code's own tools in a `plan` turn: they only read files.
pub const PLAN_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
/// Claude Code's own tools in a `build` turn: they read and edit files.
/// `Agent` and `Skill` are left out because they bring tools of their own.
pub const BUILD_TOOLS: &[&str] = &["Read", "Grep", "Glob", "Edit", "Write", "NotebookEdit"];
/// Offered by Claude Code whatever `--tools` says. It only ends the turn.
const ALWAYS_OFFERED: &str = "EndConversation";
/// The harness's tools that never edit a file the agent names. `shell` can,
/// but the harness asks the user about each command.
const HARNESS_TOOLS_WITHOUT_EDITS: &[&str] = &[
    "collective_read_capsule",
    "output_read",
    "shell_cargo",
    "shell_git",
    "shell",
    "verify",
    "lsp_diagnostics",
    "chat_read",
    "read_slice",
    "read_symbol",
    "repo_map",
];
/// How Claude Code starts the name of an MCP tool, and separates its parts.
const MCP_PREFIX: &str = "mcp__";
const MCP_SEPARATOR: &str = "__";

/// A stdio MCP server the harness names when it opens a session.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct McpServer {
    name: String,
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
}

impl McpServer {
    /// Whether the name is safe inside a tool list, and the command does not
    /// depend on a search path.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.name.is_empty()
            && !self.name.contains(MCP_SEPARATOR)
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && self.command.is_absolute()
    }

    fn owns(&self, tool: &str) -> bool {
        tool.strip_prefix(MCP_PREFIX)
            .and_then(|rest| rest.strip_prefix(self.name.as_str()))
            .is_some_and(|rest| rest.starts_with(MCP_SEPARATOR))
    }
}

/// Claude Code's own tools in `mode`.
#[must_use]
pub const fn built_in(mode: Mode) -> &'static [&'static str] {
    match mode {
        Mode::Plan => PLAN_TOOLS,
        Mode::Build => BUILD_TOOLS,
    }
}

/// The value of `--mcp-config` for `servers`.
#[must_use]
pub fn mcp_config(servers: &[McpServer]) -> String {
    let servers: serde_json::Map<String, Value> = servers
        .iter()
        .map(|server| {
            let entry = json!({
                "type": "stdio",
                "command": server.command,
                "args": server.args,
            });
            (server.name.clone(), entry)
        })
        .collect();
    json!({ "mcpServers": servers }).to_string()
}

/// The value of `--allowedTools`: harness tools Claude Code does not ask
/// about, because the harness decides about each call itself. Its edit tools
/// are among them only when edits need no question.
#[must_use]
pub fn unasked(servers: &[McpServer], mode: Mode, build: BuildPermissionMode) -> String {
    let edits = mode == Mode::Build && build == BuildPermissionMode::AcceptEdits;
    let rules: Vec<String> = servers
        .iter()
        .flat_map(|server| {
            let whole = format!("{MCP_PREFIX}{}", server.name);
            if edits {
                return vec![whole];
            }
            HARNESS_TOOLS_WITHOUT_EDITS
                .iter()
                .map(|tool| format!("{whole}{MCP_SEPARATOR}{tool}"))
                .collect()
        })
        .collect();
    rules.join(",")
}

/// Whether a turn in `mode` may have `tool`.
#[must_use]
pub fn is_allowed(tool: &str, mode: Mode, servers: &[McpServer]) -> bool {
    built_in(mode).contains(&tool)
        || tool == ALWAYS_OFFERED
        || servers.iter().any(|server| server.owns(tool))
}

/// Checks the tools Claude Code reported in `system/init`.
///
/// # Errors
/// Why the turn must stop: no list, or tools outside it.
pub fn check(reported: Option<&[String]>, mode: Mode, servers: &[McpServer]) -> Result<(), String> {
    let Some(reported) = reported else {
        return Err(NOT_REPORTED.to_owned());
    };
    let extra: Vec<&str> = reported
        .iter()
        .map(String::as_str)
        .filter(|tool| !is_allowed(tool, mode, servers))
        .collect();
    if extra.is_empty() {
        Ok(())
    } else {
        Err(outside_the_list(&extra.join(", ")))
    }
}

/// Why a turn stops when Claude Code works before it reports its tools.
pub const NOT_REPORTED: &str = "stopped the turn: Claude Code did not say which tools it has";

/// Why a turn stops when Claude Code has `tools`.
#[must_use]
pub fn outside_the_list(tools: &str) -> String {
    format!("stopped the turn: Claude Code has tools outside the driver's list ({tools})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness() -> Vec<McpServer> {
        vec![McpServer {
            name: "ruvi-harness".into(),
            command: "/opt/ruvi-harnessd".into(),
            args: vec!["mcp-bridge".into()],
        }]
    }

    /// Tools that run commands, reach the network or bring other tools.
    #[test]
    fn neither_mode_has_a_shell_or_web_tools() {
        for tool in [
            "Bash",
            "PowerShell",
            "Monitor",
            "REPL",
            "LSP",
            "WebFetch",
            "WebSearch",
            "Agent",
            "Skill",
            "Workflow",
            "Artifact",
        ] {
            for mode in [Mode::Plan, Mode::Build] {
                assert!(!is_allowed(tool, mode, &harness()), "{tool}");
            }
        }
    }

    #[test]
    fn only_build_edits_files() {
        for tool in ["Edit", "Write", "NotebookEdit"] {
            assert!(is_allowed(tool, Mode::Build, &[]));
            assert!(!is_allowed(tool, Mode::Plan, &[]));
        }
    }

    #[test]
    fn mcp_tools_come_only_from_the_harness() {
        let shell = "mcp__ruvi-harness__shell";
        assert!(is_allowed(shell, Mode::Build, &harness()));
        assert!(!is_allowed(shell, Mode::Build, &[]));
        for other in [
            "mcp__ruvi-harness",
            "mcp__ruvi-harness2__shell",
            "mcp__x__shell",
        ] {
            assert!(!is_allowed(other, Mode::Build, &harness()), "{other}");
        }
    }

    /// `--build-permission-mode default` promises a question for each edit.
    #[test]
    fn edits_are_unasked_only_when_edits_are_accepted() {
        let accept = unasked(&harness(), Mode::Build, BuildPermissionMode::AcceptEdits);
        assert_eq!(accept, "mcp__ruvi-harness");
        for (mode, build) in [
            (Mode::Build, BuildPermissionMode::Default),
            (Mode::Plan, BuildPermissionMode::AcceptEdits),
        ] {
            let rules = unasked(&harness(), mode, build);
            assert!(rules.contains("__chat_read"), "{rules}");
            let rules: Vec<&str> = rules.split(',').collect();
            assert!(rules.contains(&"mcp__ruvi-harness__shell"));
            assert!(!rules.contains(&"mcp__ruvi-harness"));
            assert!(!rules.iter().any(|rule| rule.contains("edit_")));
        }
    }
}
