# ruvi-harness-claude-driver

[![CI](https://img.shields.io/github/actions/workflow/status/Rue0612/ruvi-harness-claude-driver/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Rue0612/ruvi-harness-claude-driver/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Rue0612/ruvi-harness-claude-driver?style=flat-square&label=Release)](https://github.com/Rue0612/ruvi-harness-claude-driver/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue?style=flat-square)](./Cargo.toml)
[![GitHub Sponsors](https://img.shields.io/github/sponsors/Rue0612?style=flat-square&logo=githubsponsors&logoColor=white&color=ea4aaa&label=Sponsor)](https://github.com/sponsors/Rue0612)

Runs **Claude Code** as an agent in [ruvi-harness](https://github.com/Rue0612/ruvi-harness): the real `claude`, in a sandbox, asking you in [Ruvi](https://github.com/Rue0612/ruvi) before it uses a tool.

> **Not affiliated with Anthropic.** This is an independent project, not made, endorsed or supported by Anthropic. It only starts Anthropic's own `claude`, unmodified.

> **Early stage:** expect rough edges and breaking changes. The install below needs the next releases of Ruvi and ruvi-harness: ruvi-harness v0.1.4 can't install drivers yet.

## Why this driver?

- **The real Claude Code.** Ruvi downloads the newest one from Anthropic and checks its signature. It runs unmodified. No npm, no Node.
- **A login only for the agents.** The one you already use on this computer isn't touched. Claude Code makes and keeps it; the driver and the harness never read, store or pass on your subscription token.
- **You approve tools.** What Claude Code would ask about is asked in Ruvi. No answer means no, and no option skips the questions.
- **A closed list of tools.** Claude Code has no shell, web tools or subagents of its own. Build turns have `Read`, `Grep`, `Glob`, `Edit`, `Write` and `NotebookEdit`. If Claude Code reports any other tool, the turn stops.
- **Commands run in the harness.** Claude Code uses the harness's tools for the listed `cargo` and read-only `git` commands, which run with no network. No tool runs any other command line.
- **Plan turns can't change anything.** They see the same tools, so that the model doesn't have to read the whole conversation again after a change of mode, but every edit is refused: by Claude Code's own rules, by the driver and by the harness.
- **A repository can't give itself more access.** Its `.claude/` settings and `.mcp.json` are ignored.
- **Real costs.** Each turn reports its own tokens and cost, so the harness can stop at your limit. Tokens read again from the cache are told apart.
- **No paid extra usage without your yes.** When your plan runs out, the turn stops and the harness asks you. Claude Code only says that it uses extra usage after the first paid answer, so that one request can still be paid.
- **Tells how much of your plan is used.** When the harness asks, Claude Code reads it from `api.anthropic.com` with the agents' login. No turn runs and no tokens are spent. Its maker calls this answer experimental, so it may stop working in a later version.

## Install

1. Set up [ruvi-harness](https://github.com/Rue0612/ruvi-harness#install) and list the agent in `~/.config/ruvi/config.toml`:

   ```toml
   [plugin.ruvi-harness.config.agents.claude]
   kind    = "driver"
   url     = "https://github.com/Rue0612/ruvi-harness-claude-driver"
   version = "0.1"
   # The model, and the site that only the sign-in uses.
   sites   = ["api.anthropic.com", "platform.claude.com"]
   ```

2. Run `ruvi --sync`. It also downloads Claude Code (about 330 MB), and looks for a newer one each time. It needs `gpgv`, from GnuPG.
3. Open `:harness`, press `<Esc>` and `s`, and sign in with your Claude plan, in your browser.

The agent can reach only `api.anthropic.com`. Claude Code uses the agents' login, but can't change it or its own settings, and its file tools can't open the login, even if you say yes. These defaults are in [`ruvi-sidecar.toml`](./ruvi-sidecar.toml), and a key you write in the agent's table replaces one. Only `sites` has none: you list them yourself.

Releases have binaries for Linux, x86_64 and aarch64. Only Linux is checked and released for now.

### With your own Claude Code

Write `download = false` in the agent's table, and put Claude Code 2.1.295 or later in a directory of your `PATH`. It must be the program itself: the link that Claude Code's native installer makes there doesn't work, because it leads to a place that the agents don't see.

The agents have a login of their own either way. They can't use yours.

### With an API key

The harness adds the key outside the sandbox. The agent only sees a placeholder. The key's file can't be in your home, because the harness sees nothing of it.

```toml
[plugin.ruvi-harness.config.agents.claude]
kind    = "driver"
url     = "https://github.com/Rue0612/ruvi-harness-claude-driver"
version = "0.1"
sites   = ["api.anthropic.com"]
env     = { ANTHROPIC_BASE_URL = "http://api.anthropic.com", ANTHROPIC_API_KEY = "placeholder" }
inject  = [{ host = "api.anthropic.com", header = "x-api-key", value_file = "/etc/ruvi/anthropic-key" }]
```

## Options

They go in the agent's `args`.

| Option | Default | What it does |
|---|---|---|
| `--claude <path>` | `claude` | The Claude Code to run |
| `--provider-id <id>` | `claude` | The provider's name when its limit runs out |
| `--build-permission-mode <mode>` | `acceptEdits` | `acceptEdits` edits files in the worktree without asking. `default` asks for each edit too |
| `--sign-in-timeout <seconds>` | `540` | Time limit to sign in |

## Sign-in

`ruvi-harness-claude-driver [options] sign-in <step>` lets the harness keep a login only for its agents. It always runs Claude Code's own commands, with `CLAUDE_CONFIG_DIR` where that login is kept, and never reads the login itself.

| Step | Runs | Prints, one JSON per line |
|---|---|---|
| `status` | `claude auth status`, which also renews a login about to end | `{"account": {"name", "plan", "endsAt"}}`, or `{"account": null}` |
| `start` | `claude auth login` | `{"open": "https://..."}`, the page where you sign in, then the account |
| `start-code` | `claude auth login`, with the code you paste as one line on the driver's input | `{"open": "https://..."}`, the page that shows the code, then the account |
| `end` | `claude auth logout` | `{"account": null}` |

When Claude Code has no login that works during a turn, the prompt is answered with the error code `-32002`, and the harness asks you to sign in again.

When Claude Code no longer has the conversation, the error code is `-32003`. Nothing of the message reached Claude then, and nothing was spent. A harness with its decision 0138 asks whether to go on in a new conversation, and an older one shows the message.

A step that fails says why on stderr. The browser must be on the same computer, because Claude Code waits for its answer on `localhost`.

## Good to know

- The cost is Claude Code's own estimate, not your bill. Claude Code tells what a whole conversation cost, so the driver keeps how much of it was already counted, in `~/.claude/projects/ruvi-harness-claude-driver`.
- Cancel stops Claude Code, by force after 10 seconds.
- Logs go to the agent's log in the harness.

## Development

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo deny --locked check
```

- The tests use a fake `claude`, so they need no login and cost nothing.
- **Your own build:** use `command` instead of `url` and `version`, with the program in a directory of your `PATH`, and write `sites` and `home_writable` yourself.
- **Release:** bump `version` in `Cargo.toml`, merge, then push a signed tag like `v0.2.0`.
- `panic = "abort"` is safe because nothing here needs `Drop` to run. Change it if that stops being true.

## Sponsor

Sponsorships pay for the AI and API costs of building Ruvi and its plugins.

[![Sponsor @Rue0612 on GitHub Sponsors](https://img.shields.io/badge/Sponsor-%40Rue0612-ea4aaa?style=for-the-badge&logo=githubsponsors&logoColor=white)](https://github.com/sponsors/Rue0612)

## License

[Apache-2.0](./LICENSE-APACHE) or [MIT](./LICENSE-MIT), at your option.
