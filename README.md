# jack-ketch

Local async process supervisor for AI coding agents: a per-user background
daemon that starts, watches and signals long-running dev processes (servers,
builds, watchers, test runs) on your behalf, so an agent can kick off work,
walk away, and come back to check on it instead of blocking a session on a
foreground command.

## Components

- **jackketchd**: the daemon (one per OS user). It owns the project
  registry, process supervision, the log pipeline with search and the event
  bus, all backed by SQLite (`state.db`, `logs.db`).
- **jack-ketch**: the CLI and the MCP server agents talk to. Bare
  `jack-ketch` prints the command help; `jack-ketch web` opens the web UI.
- **The client**: one GPUI app that runs in the browser (wasm, served by the
  daemon) and on the desktop (`jack-ketch-desktop`).

Managed processes are children of `jackketchd`: they outlive agent sessions,
but stopping or restarting the daemon stops them all. `jack-ketch daemon stop`
and `daemon restart` list them and ask first; `--yes` skips the question and
is required when not run from a terminal.

Linux, macOS and Windows are supported. The daemon listens on a Unix socket
(a named pipe on Windows) that only your user can use, plus an optional
loopback TCP listener with a bearer token for the web UI.

## Building and installing

Everything builds inside the Nix dev shell, which pins the toolchain, the
GPUI system libraries and the MinGW cross-compiler:

```sh
nix develop -c cargo install --locked --profile local --root ~/.local --path crates/cli
nix develop -c cargo install --locked --profile local --root ~/.local --path crates/daemon
nix develop -c cargo install --locked --profile local --root ~/.local --path crates/desktop
```

The `local` profile skips LTO and splits codegen across all cores, so local
installs and rebuilds are much faster; use `--release` for distributable
binaries.

The web UI is built with [Trunk](https://trunk-rs.github.io/trunk/)
(`cargo install trunk --locked`) and installed where the daemon looks for it,
`../share/jack-ketch/web` next to its binary:

```sh
cd crates/web && nix develop ../.. -c trunk build --release
mkdir -p ~/.local/share/jack-ketch && cp -r ../../target/web-dist ~/.local/share/jack-ketch/web
```

The daemon also finds the bundle in `web/` beside its binary, or wherever
`JACKKETCHD_WEBUI` or `jackketchd --webui <dir>` points.

### Releases

Pushing a `vX.Y.Z` tag that matches the workspace version runs the CI checks,
then publishes a GitHub release with a Linux archive (`bin/` and
`share/jack-ketch/web`, extract into `~/.local`) and a Windows zip (binaries
with `web/` beside them), each with a SHA256 checksum. Tags with a suffix such
as `v0.4.0-rc.1` are published as pre-releases.

## Quick start

```sh
jack-ketch integrate install --detected
jack-ketch web
```

`integrate install --detected` connects every detected MCP client: it prints
the diff and asks before writing. `jack-ketch web` starts the daemon on
demand, enables its TCP listener and opens the web UI at a token URL. From
the UI you can watch processes, read and search logs, open a terminal, edit
the project config, manage credentials and integrations.

```sh
jack-ketch integrate list                 # detection and connection status
jack-ketch integrate verify claude-code   # real MCP handshake through the entry
jack-ketch doctor                         # daemon, files and integrations
jack-ketch daemon install                 # start the daemon at login
```

`daemon install` writes a systemd user service on Linux, a launchd agent on
macOS and the per-user `Run` registry key on Windows.

## Supported agents

| Agent | Connect | Scopes |
|---|---|---|
| Claude Code | `jack-ketch integrate install claude-code` | user, project, local |
| Claude Desktop | `jack-ketch integrate install claude-desktop` | user |
| Codex | `jack-ketch integrate install codex` | user, project |
| Gemini CLI | `jack-ketch integrate install gemini` | user, project |
| Cursor | `jack-ketch integrate install cursor` | user, project |
| VS Code (GitHub Copilot) | `jack-ketch integrate install vscode-copilot` | user, project |
| Zed | `jack-ketch integrate install zed` | user, project |

Any other MCP client gets a manual snippet from
`jack-ketch integrate show generic`. The entry runs `jack-ketch serve`, an
MCP server over stdio; `--toolset core` exposes a smaller tool set.

## How waits work across agents

Clients differ in how long one MCP tool call may block. jack-ketch caps
every wait per call for the calling client: entries written by
`integrate install` pass `--harness <id>`, which gives Claude Code, Codex and
Gemini CLI 600 s and the others 50 s. Clients recognised only by the name
they report get a known per-client cap (for example 600 s for Claude Code,
540 s for Gemini CLI), and unknown clients 50 s. When a wait
returns `clamped=true` and `still_running=true`, call the wait tool again.
Clients that support MCP progress notifications get periodic progress while
a wait is pending. `get_project_info` shows the cap for the current client.

## Modes, saved runs and runtime help

- **Config.** Apps live in the daemon's database as a TOML project config
  (with optional workspace layers). Agents read it with `get_project_info`
  and change it with `validate_config`, `plan_config` and `apply_config`;
  the web UI has an editor with plan, diff and revisions.
- **Modes.** An app can run several ways (`dev`, `prod`, `headless`, `test`,
  `staging`...). Each mode overrides only what differs; agents start one with
  `start_process(app="api", mode="prod")`.
- **Ordered env.** `env_sources` mixes dotenv files and inline vars in one
  ordered list. Later entries win, and `get_process_env` and the Env tab show
  which source set each key.
- **Save what worked, after asking.** When a hand-built run succeeds, results
  carry `save_suggestion` with a TOML snippet. The agent asks you, then
  `save_run_config` stores the command, workdir and env as a mode. If you say
  no, it is not suggested again.
- **Failures explained.** `diagnosis` (and `diagnose_process`) says what broke
  and who has to act: you (missing env keys, with hints from `.env.example`),
  the agent after your approval (installs, containers, migrations, with the
  exact commands), or the agent directly (code errors).
- **See it working.** `probe` sends a request to a running process and returns
  the response plus the log lines that request produced. Useful probes can be
  saved as `checks` and re-run with `run_checks`.
- **Authenticated probes without sharing secrets.** Add test credentials (JWT,
  cookies, API keys, tenant ids, or a login recipe that fetches and refreshes
  a token) on the Credentials page. `probe` attaches the project's default
  profile, or `credential=<name>`, without the agent ever seeing the values.
  `credential_proxy` opens a short-lived local proxy for curl, Playwright or
  e2e runs. Values are encrypted at rest (file key or OS keychain) and
  scrubbed from every result and log.
- **Verify a change in one call.** `verify_change` restarts the process (or,
  with `restart=false`, waits for a hot-reloading dev server to rebuild),
  waits until it is live while watching `fail_pattern`, runs the saved checks,
  and reports only the errors the change introduced, with `verdict` pass or
  fail.
- **Errors, not log pages.** `get_errors` groups output into compile errors,
  panics, exceptions, test failures and error lines, each with a count and the
  file, line and column. Pass `baseline=<cursor>` to mark which groups are new.
- **Read only what is new.** `get_logs`, `wait_for_log` and `get_errors`
  return a `cursor`; pass it back as `since` to skip what you already read.
  `wait_for_log(since="now")` ignores earlier lines, and `fail_contains` /
  `fail_pattern` end the wait early with `failed=true`.
- **Test runs as results.** `wait_for_exit` on a go test, pytest, jest,
  vitest, cargo, dotnet, rspec, mocha or phpunit run returns `tests` with
  passed, failed, skipped, total and the failing test names.
- **Restart on change.** An app's `watch` setting restarts its running or
  crashed processes when watched files change, ignoring `.git`,
  `node_modules`, build output and editor temp files.
- **Git hygiene.** jack-ketch lists the files it uses that git would track
  and offers to add them to `.gitignore` (`update_gitignore`).

## Projects and workspaces

Tools act on the session's project. The daemon binds it from the client's
working folder (path, then device and inode, then git remote), so a new
session in a known folder just works. Clients without a project folder, such
as Claude Desktop, pass `workspace="/abs/path"` on a call or call
`set_workspace` once per conversation. `list_projects` shows the projects
jack-ketch knows about.

## Windows

- Each managed process runs in a job object, so stopping it ends its whole
  process tree. Stop is immediate (there is no graceful Ctrl+Break), a kill
  is reported as `SIGKILL` with exit code -1, `SIGUSR1`/`SIGUSR2` are
  refused, and memory limits apply but CPU quotas do not.
- Terminals use ConPTY.
- A renamed project folder is registered as a new project instead of being
  recognised as moved.

## Upgrading from the Go releases

The Rust daemon opens the existing `state.db`, `logs.db` and sealed
credentials in place. Stored YAML configs and pending proposals are converted
to TOML once, on first start, each as a new revision. Sessions and instances
left open by earlier crashes are closed at startup.

Dropped: `start_stack`, `browser_console` and its proxy, harness skills and
hooks, MCP over HTTP (`serve --http`), the embedded mode without a daemon,
systemd socket activation, and install support for harnesses other than the
seven above (use the generic snippet). Agent configs written by the Go
installer are shown as outdated and rewritten on the next install.

## Development

```sh
nix develop -c cargo test --workspace
nix develop -c cargo clippy --workspace --all-targets -- -D warnings
nix develop -c cargo run -p jk-daemon -- --foreground --tcp 127.0.0.1:7350
nix develop -c cargo run -p jk-desktop
cd crates/web && nix develop ../.. -c trunk serve
```

`trunk serve` listens on `127.0.0.1:7351` and proxies `/api/` to the daemon's
TCP listener on `127.0.0.1:7350`; take the token URL from `jack-ketch web`
and swap the port. Windows builds cross-compile from the dev shell
(`--target x86_64-pc-windows-gnu`) and their tests run under the host's
`wine`. See [AGENTS.md](AGENTS.md) for the full check list.

| Crate | Role |
|---|---|
| `jk-proto` | Wire types and method paths (wasm-safe) |
| `jk-paths` | Per-OS runtime, data and config paths, daemon endpoint |
| `jk-ipc` | Unix socket or Windows named pipe transport, process helpers |
| `jk-client` | Typed daemon API over local and fetch transports |
| `jk-term` | Terminal model, palette, key and paste encoding |
| `jk-ui` | GPUI app shared by desktop and web |
| `jk-desktop` | `jack-ketch-desktop` binary |
| `jk-web` | wasm entry and Trunk bundle |
| `jk-logs` | Ring buffers, level parsing, search helpers |
| `jk-events` | Event bus |
| `jk-supervisor` | Process manager: pipes and PTYs, signals, restarts, health, limits, ports |
| `jk-logstore` | SQLite log archive and forwarders |
| `jk-store` | `state.db` |
| `jk-secrets` | Sealing and key storage |
| `jk-project` | Project and workspace resolution |
| `jk-config` | TOML project config, validation, layering, detection |
| `jk-diagnose` | Failure classification, error grouping, test summaries |
| `jk-runtime` | Per-workspace runtime over the supervisor |
| `jk-credentials` | Credential profiles, probes, credential proxy |
| `jk-engine` | Daemon core |
| `jk-server` | HTTP API, realtime hub, web bundle |
| `jk-daemon` | `jackketchd` binary |
| `jk-link` | Daemon client and control for the CLI and MCP |
| `jk-mcp` | MCP server |
| `jk-integrate` | Agent config installers |
| `jk-cli` | `jack-ketch` binary |

## License

MIT, see [LICENSE](LICENSE).
