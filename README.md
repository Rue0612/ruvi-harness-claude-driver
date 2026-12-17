# ruvi-harness-claude-driver

[![CI](https://img.shields.io/github/actions/workflow/status/Rue0612/ruvi-harness-claude-driver/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Rue0612/ruvi-harness-claude-driver/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Rue0612/ruvi-harness-claude-driver?style=flat-square&label=Release)](https://github.com/Rue0612/ruvi-harness-claude-driver/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue?style=flat-square)](./Cargo.toml)
[![GitHub Sponsors](https://img.shields.io/github/sponsors/Rue0612?style=flat-square&logo=githubsponsors&logoColor=white&color=ea4aaa&label=Sponsor)](https://github.com/sponsors/Rue0612)

A [ruvi-harness](https://github.com/Rue0612/ruvi-harness) driver that runs
**Claude Code** as an agent: the harness gives it a worktree, and the driver
runs the unmodified `claude` command there, streams its answer back and sends
**every permission prompt to you** in [Ruvi](https://github.com/Rue0612/ruvi).

> **Not affiliated with Anthropic:** this is an independent project. It is not
> made, endorsed or supported by Anthropic. Claude Code is Anthropic's product;
> this driver only starts the `claude` command you installed yourself.

> **Early stage:** like Ruvi and ruvi-harness, this driver is under active
> development. Expect rough edges and breaking changes.

<!-- Demo GIF goes here: docs/demo.gif, recorded from a real run of
     ruvi-harness with a logged-in Claude Code (plan turn, build turn with a
     permission prompt answered in Ruvi, then a cancel). It needs a real
     Claude Code login, so it is recorded by the maintainer. -->

*Demo GIF coming soon: it will be recorded from a real run with a logged-in
Claude Code.*

## Why this driver?

- **Unmodified Claude Code:** it runs the native `claude` binary in headless
  mode (`claude -p` with stream-json input and output). No npm, no Node, no
  patched client.
- **Your login stays Claude Code's:** with a Claude subscription, Claude Code
  logs in through Anthropic's own flow and reads its own credential file. The
  driver and the harness never read, store or pass on that token.
- **You approve tools:** in a build turn, every tool Claude Code would ask
  about becomes a `driver/request_permission` call to the harness, which asks
  you in Ruvi. No answer, or any answer but allow, means no.
- **Plan turns are read-only:** a plan turn offers Claude Code only `Read`,
  `Grep`, `Glob`, `WebFetch` and `WebSearch`, and stops the turn if Claude Code
  reports any other tool.
- **Repository files can't widen access:** Claude Code reads only your user
  settings (`--setting-sources user`) and no MCP servers
  (`--strict-mcp-config`), so a `.claude/` folder or `.mcp.json` in the
  worktree changes nothing.
- **Nothing to build:** each release ships a prebuilt executable per platform,
  with `SHA256SUMS`.

It follows ruvi-harness's driver model
([ruvi decision 0012](https://github.com/Rue0612/ruvi/blob/main/docs/decisions/0012-external-harness-drivers.md)):
the harness daemon starts the driver inside its Zone A sandbox and speaks the
`ruvi-harness-driver` v1 protocol with it over stdio.

```
Ruvi ──▶ ruvi-harnessd ──stdio, driver v1──▶ ruvi-harness-claude-driver ──stream-json──▶ claude -p
```

## Install

1. Install Claude Code with its native installer and log in once with
   `claude`, or have an Anthropic API key ready.
2. List the agent in Ruvi's `config.toml`:

   ```toml
   [plugin.ruvi-harness.config.agents.claude]
   kind    = "driver"
   url     = "https://github.com/Rue0612/ruvi-harness-claude-driver"
   version = "0.1"
   ```

3. Run `ruvi --sync` (or open `:Packages`). Ruvi downloads the executable for
   your platform from this repository's release, checks it against
   `SHA256SUMS` and pins it in `packages.lock`. Nothing to build or put on
   `$PATH`.

That is all for a Claude subscription. The driver's
[`ruvi-sidecar.toml`](./ruvi-sidecar.toml) gives ruvi-harness its defaults:
the agent may reach `api.anthropic.com`, run `claude` from
`~/.local/share/claude` (where `~/.local/bin/claude` links), and read your
Claude Code login, `~/.claude/.credentials.json`, mounted read-only in its
home. Any of these keys you write in the agent's table replaces that default.

The login file is mounted read-only, so Claude Code cannot save a refreshed
login there. If a turn fails with a login error, run `claude` once outside the
harness to refresh it.

### With an Anthropic API key

```toml
[plugin.ruvi-harness.config.agents.claude]
kind = "driver"
url = "https://github.com/Rue0612/ruvi-harness-claude-driver"
version = "0.1"
# No subscription login to mount.
home_files = []
# The harness proxy adds the key; the agent only ever sees a placeholder.
inject = [{ host = "api.anthropic.com", header = "x-api-key", value_file = "~/.config/ruvi/anthropic-api-key" }]
env = { ANTHROPIC_BASE_URL = "http://api.anthropic.com", ANTHROPIC_API_KEY = "placeholder" }
```

### A driver you build yourself

`cargo build --release`, then name it with `command` instead of `url` and
`version`, and write `egress_hosts`, `tool_paths` and `home_files` as above:
the defaults come with Ruvi's install only.

## Options

Pass them in the agent's `args` (or after the executable in `command`).

| Option                            | Default       | What it does                                                        |
| --------------------------------- | ------------- | ------------------------------------------------------------------- |
| `--claude <path>`                 | `claude`      | The Claude Code executable, looked up on `$PATH` if not a path      |
| `--provider-id <id>`              | `claude`      | The provider id put on `quota_exhausted` events                     |
| `--build-permission-mode <mode>`  | `acceptEdits` | Build turns: `acceptEdits` edits files without asking, `default` asks for every edit too |
| `-h`, `--help`                    |               | Prints the usage                                                    |
| `-V`, `--version`                 |               | Prints the version                                                  |

There is no option to skip permission prompts.

## How it works

- `driver/initialize` starts `claude` once, without a prompt, to read its
  version and model list. This needs no login.
- `driver/session_open` makes a new session id, or checks the one to resume.
- Each `driver/prompt` starts one `claude -p` process: the first turn of a
  session with `--session-id`, later turns with `--resume`. The capsule
  context, if any, goes before the first prompt.
- Text, tool calls and usage stream back as `driver/event` notifications, then
  `completed` with Claude Code's stop reason.
- A `usage` event carries the tokens and cost of its turn only. Claude Code
  2.1.277 and later report the cost of a resumed session as a running total,
  so the driver sends the difference. A session resumed from an earlier driver
  process reports its whole history on the first turn. The cost is Claude
  Code's own estimate, not your bill.
- `driver/cancel` interrupts Claude Code and ends the turn with stop reason
  `cancelled`. If it does not stop within 10 seconds, the driver ends it.
- A rejected rate limit or an HTTP 429 becomes one `quota_exhausted` event and
  stop reason `quota_exhausted`.
- `driver/fork` is not supported (`supportsFork` is false).
- Logs go to stderr only, which the harness keeps in the agent's log.

## Platforms

Releases ship executables for Linux (x86_64 and aarch64, static) and macOS
(Apple silicon and Intel), the platforms where Claude Code's native installer
and ruvi-harness both run.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo deny --locked check
```

The tests in `tests/` run the real driver binary against
`tests/fixtures/fake-claude.sh`, a small shell stand-in for Claude Code, so
they need no login and spend nothing.

## Releasing

Bump `version` in `Cargo.toml`, merge, then push a signed tag such as
`v0.2.0`. `.github/workflows/release.yml` runs the full CI, builds the four
executables listed in `[release] assets` of `ruvi-sidecar.toml`, checks that the tag matches the
version and that every listed asset was built, and publishes them with
`SHA256SUMS` on the GitHub release.

## Transparency & Sponsorship

This driver is built with the same rules as Ruvi: `unsafe` forbidden, files
under 500 lines, `clippy::pedantic` and tests against the real binary. If it
saves you time, consider supporting development via
**[GitHub Sponsors](https://github.com/sponsors/Rue0612)**.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
