# Continue

> Orchestrate coding agents across local and SSH machines — review per-turn diffs, branch side chats, and sleep your laptop or drop Wi-Fi without stopping remote work.

Continue is a desktop workbench (**Tauri 2 · React · Rust**) paired with a standalone, GUI-free host daemon (`latte-continue-server`). Instead of reimplementing agent loops behind a wrapper API, it supervises your installed **Claude Code**, **Codex**, **Traex**, **OpenCode 2.x**, and **Cursor Agent** CLIs over their native protocols with durable SQLite event history.

## Why Continue

- **Detachable Local & SSH Execution** — Local projects and remote Linux, macOS, and Windows machines speak the exact same line-framed protocol. Remote hosts need only OpenSSH and a single `latte-continue-server` binary with zero public TCP ports. Closing the macOS window (`⌘W`) hides the UI, and laptop sleep or Wi-Fi drops leave running host turns and PTY shells intact — whereas explicitly quitting the app (`⌘Q`) sends close requests to clean up the local and remote sessions and terminals owned by Continue.
- **Native Agents, Uncompromised** — Drive multiple concurrent sessions across five native CLIs. Queue follow-up prompts while a turn is busy, highlight assistant text to attach inline annotations, inspect live subagents (`/agents`), or fork a **Side Chat** (`/side`, `/btw`) from the current context without polluting the main transcript.
- **Turn-Scoped Code Review** — Every admitted turn captures a pre-request worktree baseline (even in non-Git directories) for per-turn diff inspection and latest-turn undo, alongside read-only Git review across single repositories, initialized submodules, nested repositories, and linked worktrees.
- **Centralized Models, Host-Isolated Skills** — Maintain Anthropic and OpenAI-compatible Providers and per-agent `ENV` overrides once on the desktop; each turn receives an isolated launch snapshot without writing credentials to remote Provider catalogs or SQLite logs (Claude Code App Provider runs use an owner-only temporary settings file cleaned up on normal exit). Manage and import global agent skills independently per host.

## Architecture

![Continue System Architecture](docs/assets/continue-architecture.png)

The React frontend never spawns processes or executes shell commands. Every host user runs at most one lock-guarded `latte-continue-server` instance (`~/.latte/continue/data` on Unix or `%LOCALAPPDATA%/latte-work` on Windows), which owns process-group supervision, request deduplication, worktree snapshots, and incremental history replay.

## Supported Agents

| Agent | Transport | App Provider Protocols | Side Chat | Queue | Subagents |
| --- | --- | --- | :---: | :---: | :---: |
| **Claude Code** (`claude`) | Persistent stdio | Anthropic Messages (`200K` / `1M`) | ✓ | ✓ | ✓ |
| **Codex** (`codex`) | Persistent app-server | OpenAI Responses | ✓ | ✓ | — |
| **Traex** (`traex`) | Persistent app-server | Anthropic · OpenAI Chat & Responses | ✓ | ✓ | — |
| **OpenCode 2.x** (`opencode`) | Persistent ACP | Anthropic · OpenAI Chat & Responses | — | ✓ | ✓ |
| **Cursor Agent** (`cursor-agent`) | Per-turn `--resume` | Native CLI login only | — | ✓ | — |

When no App Provider is bound to an agent on a given host, Continue uses that host's native CLI login and configuration. Executable paths can be overridden on the host via `CONTINUE_{CLAUDE,CODEX,OPENCODE,CURSOR}`. Codex sessions also support isolated next-turn input suggestions (`Tab` to insert).

## Quick Start

### Requirements

- **Desktop (macOS)**: Rust `1.97+`, Node.js `22+`, macOS Command Line Tools (`actionlint` and `ShellCheck` are additionally required for `make ci`).
- **Windows desktop**: Windows 11 x64, Rust MSVC, Visual Studio C++ build tools, Node.js 22+, PowerShell 7, and WebView2.
- **Execution Host (macOS, Linux, or Windows)**: At least one supported Agent CLI installed on `PATH`.

### Run Locally

```sh
make setup          # install locked frontend dependencies
make setup-web-e2e  # install Playwright Chromium once (`npx playwright install chromium`) for web/fullstack E2E / `make ci`
make dev            # launch the native macOS app with the bundled local server
```

On Windows, run `npm ci` and `pwsh -NoProfile -File scripts/desktop.ps1 dev` from the repository root.

To build distributable artifacts or run the full local verification gate:

```sh
make package      # ad-hoc signed release .app, standalone server, and verified macOS DMG
make ci           # formatting, generated types, Clippy, unit/E2E/native tests, web build, rustdoc
```

Windows terminals use PowerShell 7, Windows PowerShell, or cmd through ConPTY. Set `LATTE_WORK_SHELL` to an absolute executable for a different shell. The host supports Claude, Codex, Traex, OpenCode and Cursor with structured native or supported package entrypoints. The desktop includes WebView2 page tools, native PDF thumbnails and PNG/DIB clipboard images.

### Connect a Remote SSH Host

Build and install the matching `latte-continue-server` revision on the remote Linux or macOS machine, verify host-key trust once in your terminal, and add the host in **Settings → SSH**:

```sh
cargo build --release -p continue-server --locked
install -m 755 target/release/latte-continue-server "$HOME/.local/bin/latte-continue-server"
```

On Linux and macOS, the desktop's OpenSSH `connect` bridge starts the remote daemon on demand. On Windows, run `latte-continue-server.exe daemon install` in the SSH user’s local session for per-user logon and on-demand starts. Select Windows in **Settings → SSH**. The Server path is optional for standard installations. See [SSH host setup](docs/remote.md) for key, password (`SSH_ASKPASS`), and custom-PATH configurations.

## Safety & Durability Guarantees

- **No Silent Prompt Replay** — Requests are persisted with an idempotent ID and configuration digest before spawning. Transport drops never auto-replay prompts.
- **Explicit Crash Semantics** — If a host daemon crashes or restarts mid-turn, affected sessions transition to `Unknown` rather than inferring `Completed`, requiring explicit reconciliation before continuing.
- **Single-Use Scoped Approvals** — Native permission requests map to fresh, single-use IDs bound to the exact tool input. Continue surfaces CLI permission prompts without bypassing configured CLI rules; register only projects you trust.
- **Scoped Credential Delivery** — SSH passwords live strictly in desktop process memory for the current run. App Provider secrets are never written to `hosts.json`, remote Provider catalogs, request ledgers, or SQLite event logs: Codex, Traex, and OpenCode receive secrets in dedicated child environment variables, while Claude Code uses an owner-only temporary settings file on the execution host that is removed on normal exit (an abrupt `SIGKILL` of the daemon can leave that temporary file behind).

*Scope note (`v0.1`)*: The desktop shell runs on macOS and Windows. The standalone host runs on Linux, macOS, and Windows. Built-in code editing, automatic remote server binary deployment, desktop auto-update, and Apple Developer ID notarization are outside `v0.1`.

## Workspace

| Path | Responsibility |
| --- | --- |
| `crates/continue-log` | Bounded size-rotating structured logging, secret redaction, and child stderr ring capture |
| `crates/continue-protocol` | Versioned serde wire types, lifecycle handshakes, and TypeScript contract generation |
| `crates/continue-client` | Bounded line-framed client transport over local Unix sockets and OpenSSH bridges |
| `crates/continue-config` | App-owned Provider catalog, per-host bindings, and environment variable validation |
| `crates/continue-server` | Singleton `latte-continue-server` daemon: SQLite/WAL store, agent adapters, snapshots, Git review, PTYs, and skills |
| `apps/desktop` | Tauri 2 native shell and React/TypeScript workbench (`src/ui/` design system, OKLCH themes, files/diff/terminal/browser panes) |

## Documentation

- **Guides & Configuration** — [SSH Host Setup](docs/remote.md) · [Providers & Agent ENV](docs/providers.md) · [Cursor Agent Contract](docs/cursor-agent.md) · [Theme JSON Format](docs/themes.md)
- **Architecture & Design** — [System Architecture](docs/architecture.md) · [UI Design System](DESIGN.md) · [Workbench Interaction Rules](docs/design-system.md) · [Context Management RFC](docs/context-management.md)
- **Contributing** — [Development & Verification Guide](DEVELOPMENT.md) · [Agent & Contributor Rules](AGENTS.md)

Licensed under the [Apache License 2.0](LICENSE).
