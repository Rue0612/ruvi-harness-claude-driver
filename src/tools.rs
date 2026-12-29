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

/// Claude Code's own tools, the same in every turn: another list would make
/// the provider read the whole conversation again. A `plan` turn refuses
/// [`EDIT_TOOLS`]. `Agent` and `Skill` are left out because they bring tools
/// of their own.
pub const BUILT_IN: &[&str] = &["Read", "Grep", "Glob", "Edit", "Write", "NotebookEdit"];
/// Those of [`BUILT_IN`] that change files.
const EDIT_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];
/// Makes Claude Code itself refuse all of [`EDIT_TOOLS`], for any file. A
/// rule without a path would take them off the list.
pub const NO_EDITS: &str = "Edit(//**)";
/// Why an edit is refused in a `plan` turn.
pub const PLAN_REFUSAL: &str = "files are not changed in Plan mode";
/// Ends the message of a `plan` turn, so that no edit is tried in vain.
pub const PLAN_NOTE: &str = "\n\n[This turn is in Plan mode: read and answer. Every tool that \
    changes files is refused until a later turn without this note.]";
/// Offered by Claude Code whatever `--tools` says. It only ends the turn.
const ALWAYS_OFFERED: &str = "EndConversation";
/// Harness tools for agents without file tools, which Claude Code has: `Glob`,
/// `Grep` and `Write` do the same. Left out, so that every request is shorter
/// and nothing is listed or searched twice.
const TWINS: &[&str] = &["list_files", "search_text", "create_file"];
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
    #[serde(default)]
    non_edit_tools: Vec<String>,
}

/// Whether `tool` is a plain ASCII identifier without `__`.
fn is_valid_tool_name(tool: &str) -> bool {
    !tool.is_empty()
        && !tool.contains(MCP_SEPARATOR)
        && tool.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl McpServer {
    /// Whether the name and non-edit tool names are safe inside a tool list,
    /// and the command does not depend on a search path.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.name.is_empty()
            && !self.name.contains(MCP_SEPARATOR)
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && self.command.is_absolute()
            && self
                .non_edit_tools
                .iter()
                .all(|tool| is_valid_tool_name(tool))
    }

    fn owns(&self, tool: &str) -> bool {
        tool.strip_prefix(MCP_PREFIX)
            .and_then(|rest| rest.strip_prefix(self.name.as_str()))
            .is_some_and(|rest| rest.starts_with(MCP_SEPARATOR))
    }
}

/// Whether `mode` refuses `tool` without asking anyone.
#[must_use]
pub fn is_refused(tool: &str, mode: Mode) -> bool {
    mode == Mode::Plan && EDIT_TOOLS.contains(&tool)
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
/// are among them only when edits need no question. When `non_edit_tools` is
/// empty, no unasked rules are emitted for that server (fail closed).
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
            server
                .non_edit_tools
                .iter()
                .map(|tool| format!("{whole}{MCP_SEPARATOR}{tool}"))
                .collect()
        })
        .collect();
    rules.join(",")
}

/// The harness tools that Claude Code has a [twin](TWINS) of.
pub fn twins(servers: &[McpServer]) -> impl Iterator<Item = String> + '_ {
    servers.iter().flat_map(|server| {
        TWINS
            .iter()
            .map(move |tool| format!("{MCP_PREFIX}{}{MCP_SEPARATOR}{tool}", server.name))
    })
}

/// Whether a turn may have `tool`.
#[must_use]
pub fn is_allowed(tool: &str, servers: &[McpServer]) -> bool {
    BUILT_IN.contains(&tool)
        || tool == ALWAYS_OFFERED
        || servers.iter().any(|server| server.owns(tool))
}

/// Checks the tools Claude Code reported in `system/init`.
///
/// # Errors
/// Why the turn must stop: no list, or tools outside it.
pub fn check(reported: Option<&[String]>, servers: &[McpServer]) -> Result<(), String> {
    let Some(reported) = reported else {
        return Err(NOT_REPORTED.to_owned());
    };
    let extra: Vec<&str> = reported
        .iter()
        .map(String::as_str)
        .filter(|tool| !is_allowed(tool, servers))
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

    fn harness_with_tools(non_edit_tools: &[&str]) -> Vec<McpServer> {
        vec![McpServer {
            name: "ruvi-harness".into(),
            command: "/opt/ruvi-harnessd".into(),
            args: vec!["mcp-bridge".into()],
            non_edit_tools: non_edit_tools.iter().map(|t| (*t).to_owned()).collect(),
        }]
    }

    fn harness() -> Vec<McpServer> {
        harness_with_tools(&[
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
            "list_files",
            "search_text",
            "propose_team",
        ])
    }

    /// Tools that run commands, reach the network or bring other tools.
    #[test]
    fn no_turn_has_a_shell_or_web_tools() {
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
            assert!(!is_allowed(tool, &harness()), "{tool}");
        }
    }

    #[test]
    fn only_plan_refuses_edits() {
        for tool in ["Edit", "Write", "NotebookEdit"] {
            assert!(is_allowed(tool, &[]));
            assert!(is_refused(tool, Mode::Plan));
            assert!(!is_refused(tool, Mode::Build));
        }
        for tool in ["Read", "Grep", "Glob"] {
            assert!(!is_refused(tool, Mode::Plan));
        }
    }

    #[test]
    fn mcp_tools_come_only_from_the_harness() {
        let shell = "mcp__ruvi-harness__shell";
        assert!(is_allowed(shell, &harness()));
        assert!(!is_allowed(shell, &[]));
        for other in [
            "mcp__ruvi-harness",
            "mcp__ruvi-harness2__shell",
            "mcp__x__shell",
        ] {
            assert!(!is_allowed(other, &harness()), "{other}");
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
            let rules: Vec<&str> = rules.split(',').collect();
            assert_eq!(rules.len(), 14);
            for expected in [
                "mcp__ruvi-harness__chat_read",
                "mcp__ruvi-harness__shell",
                "mcp__ruvi-harness__list_files",
                "mcp__ruvi-harness__search_text",
                "mcp__ruvi-harness__propose_team",
            ] {
                assert!(rules.contains(&expected), "missing {expected} in {rules:?}");
            }
            assert!(!rules.contains(&"mcp__ruvi-harness"));
            assert!(!rules.iter().any(|rule| rule.contains("edit_")));
        }
    }

    /// An empty `non_edit_tools` list fails closed by emitting no unasked rules.
    #[test]
    fn empty_non_edit_tools_fails_closed() {
        let empty = harness_with_tools(&[]);
        assert!(empty[0].is_valid());
        assert_eq!(
            unasked(&empty, Mode::Plan, BuildPermissionMode::AcceptEdits),
            ""
        );
        assert_eq!(
            unasked(&empty, Mode::Build, BuildPermissionMode::Default),
            ""
        );
    }

    /// Daemon-supplied tool names must be plain ASCII identifiers without `__`.
    #[test]
    fn validates_non_edit_tool_names() {
        assert!(harness()[0].is_valid());
        for bad in [
            "",
            "a__b",
            "bad-name",
            "read,Bash",
            "read file",
            "café",
            "*",
        ] {
            let servers = harness_with_tools(&["read_slice", bad]);
            assert!(
                !servers[0].is_valid(),
                "expected invalid tool name: {bad:?}"
            );
        }
    }
}
