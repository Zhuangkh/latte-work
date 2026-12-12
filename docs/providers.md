# Environments, Providers, and Code Agents

A **Provider** is an App-managed model service configuration containing a display name, wire protocol, Base URL, model catalog, and credentials. In the settings modal, **Environments** (`环境`) and **Model Providers** (`模型提供商`) are sibling categories under **AI Capabilities** (`AI 能力`); switching categories preserves unsaved Provider form drafts in memory. The **Model Providers** page has no host selector, and saving a Provider never automatically rebinds existing Agents. Supported protocols are **Anthropic Messages**, **OpenAI Chat Completions**, and **OpenAI Responses**.

An **Environment** represents a concrete execution machine (**Local** `本机` or a remote **SSH** host), and a **Code Agent** is a CLI executable installed on that Environment. In **Settings → Environments** (`设置 → 环境`), drill into an Environment to inspect its connection status and configure an optional protocol-compatible **Default Provider** (plus custom `ENV`) for each installed Code Agent:

- **Claude Code**: Accepts **Anthropic Messages** only.
- **Codex**: Accepts **OpenAI Responses** only.
- **OpenCode & Traex**: Accept **Anthropic Messages**, **OpenAI Chat Completions**, and **OpenAI Responses** natively.
- **Cursor Agent**: Uses its own native CLI login and configuration only; App Providers are not supported.

Continue never proxies or translates OpenAI wire formats into Anthropic or vice versa. The frontend picker, the host server, and the target adapter all validate compatibility. An Environment's Default Provider serves purely as the fallback initial choice for brand-new conversations on projects without a remembered override:

1. **Per-Project Preference Memory**: New Chat choices (`Code Agent`, `ProviderSelection`, `model`, `effort`, and `permissionMode`) are remembered per `(hostId, projectId)` (falling back to the Environment's Default Provider for that Agent, and finally to native `Cli` mode).
2. **Pre-Turn Provider Switching & Session-Level Provider Lock**: Before submitting Turn 1 of a New Chat, the user can switch freely among `沿用 Agent CLI 配置` (`Cli`) and any protocol-compatible App Provider directly inside the fixed-size Model Popover. When Turn 1 creates the `Session`, `continue-server` locks `provider_selection` (`Cli` or `Provider { provider_id }`) and `provider_name` in SQLite (inherited automatically by Side Chats). Subsequent turns, queued messages, and reconnects resolve credentials and models strictly from that locked `provider_id` (allowing API key rotation and newly added models on the same Provider while rejecting mid-session Provider switches; if a locked Provider is deleted in Settings, turns on that session fail closed with an explicit error).

## Custom Agent Environment Variables (`ENV`)

In **Settings → Environments**, open an Environment, click **Environment Variables** (`环境变量`) on an Agent row, enter `NAME=value` lines under **Custom Environment Variables (`ENV`)** (`自定义环境变量（ENV）`), and click **Save** (`保存`):

```text
HTTPS_PROXY=http://127.0.0.1:7890
HTTP_PROXY=http://127.0.0.1:7890
NO_PROXY=localhost,127.0.0.1
```

Overrides are isolated per host and per Agent without requiring a bound Provider. On an SSH host, `127.0.0.1` refers to the remote machine, so proxy endpoints must be reachable from that execution host. Values are injected verbatim without `export`, quote stripping, or shell expansion; `HTTP_PROXY=` injects an empty value, deleting a line restores the host's inherited value, and saving an empty editor clears all overrides for that Agent.

Saving `ENV` never interrupts running turns. New processes pick up the updated snapshot immediately; existing idle persistent processes rebuild safely on the next turn when configuration changes, or fail explicitly before admission if background work is still active. Model-catalog discovery also uses the latest `ENV`. Custom `ENV` is applied before App Provider credentials, explicit reasoning effort, and adapter-required control variables, which always take precedence.

`ENV` overrides live alongside Providers in the App's private configuration file rather than remote files or native CLI settings. Values are visible while editing, excluded from WebView `localStorage`, and stored unencrypted on disk (`64` entries max, `8 KiB` per value, `32 KiB` total, ASCII `[A-Za-z_][A-Za-z0-9_]*` names; host identity, working directory, and `CONTINUE_*` variables cannot be overridden). The target host server must advertise `custom_agent_environment`; older servers prompt for an upgrade.

## Setup Flow

1. Add a model service in **Settings → Model Providers** (`设置 → 模型提供商`).
2. Open the target machine in **Settings → Environments** (`设置 → 环境`) and optionally choose a compatible **Default Provider** on the Agent row (saved immediately).
3. Start a New Chat in any project on that Environment — switch among compatible Providers in the Model Popover if needed before sending Turn 1. Both local and SSH Environments apply the latest Provider snapshot while running processes retain their launch snapshot.

Anthropic Base URLs typically look like `https://api.example.com` (Claude CLI appends `/v1/messages`). OpenAI Base URLs follow the service's API root, commonly `https://api.example.com/v1`. Model IDs pass verbatim to the CLI. Bearer auth sends `Authorization: Bearer …`; API Key auth sends `x-api-key` (standard OpenAI keys require Bearer Token).

## App-Owned Configuration & Per-Turn Execution

Provider CRUD runs directly in the desktop native Rust layer against the App config directory without contacting local or remote servers or probing installed CLIs, so management works completely offline. Binding a Provider in **Connections & Agents** validates against the target host's `Hello` capabilities without mutating native CLI config files.

Local and SSH hosts share one execution path: opening the model picker sends Provider metadata to the selected host, and submitting a turn resolves the session's Agent on that host, reads a fresh Provider + `ENV` snapshot from the App store, and attaches it to the request. When unbound, the request explicitly selects `Cli` mode so model names, defaults, and effort levels come solely from the target host. A failed local server never blocks remote model loading or remote sends.

System OpenSSH config, identity files, password auth, and custom ports share this channel. Admitted turns survive SSH bridge disconnects because Agents talk directly to the configured model endpoint. Side chats branch or continue with the latest snapshot on their next turn. The receiving host validates protocol, model membership, and effort before spawning and never persists turn snapshots into long-term catalogs. Request IDs bind a SHA-256 configuration digest; reusing an ID with altered settings fails, and transport errors never auto-replay prompts. Corrupted App configuration fails explicitly rather than silently falling back to another service.

Deleting a Provider requires confirmation and atomically unbinds all local and remote Agent associations pointing to it; changing a Provider's protocol requires unbinding it first. Removing an SSH host clears its App bindings. Unbound hosts explicitly run in `Cli` mode, ignoring any legacy remote Provider file without deleting it.

## Module Ownership

- `continue-config`: App Provider definitions, per-host bindings, read-only legacy migration, bounded file locking, and atomic replacement (no Agent registry or server dependencies).
- Desktop `providers.rs`: Tauri config commands and host capability checks; secret values never return to the WebView.
- `continue-client::request_with_app_agent_config`: Queries sessions/models and dispatches turns solely over the target host connection, reading Provider and `ENV` snapshots atomically.
- Server `providers.rs`: Turn snapshot validation, temporary launch settings, and backward-compatible handlers for standalone clients.
- `agents/mod.rs` & `agents/*`: Per-agent capabilities, native catalog discovery, and CLI launch mapping.
- `ProviderSettings` & `EnvironmentSettings`: React Provider CRUD and unified Environment + Code Agent views.

## Credentials & Migration

Providers and host bindings persist at `~/.latte/continue/config/providers.json` (`0700` directory, `0600` file, unencrypted, `128 KiB` max), serialized across processes via bounded OS file locks and atomic temp-file rename.

Catalog reads expose only a boolean indicating whether a secret is set; leaving the secret blank during edits preserves the existing secret unless Base URL or auth mode changes. Secrets travel strictly through native memory and authenticated host transports — never into WebView state, SQLite events, or request ledgers. Claude uses a private temporary settings file cleaned up on normal exit (`SIGKILL` of the server can leave that temp file behind); Codex, Traex, and OpenCode receive secrets solely via dedicated child environment variables without touching `argv`, JSON-RPC payloads, or native config files.

Provider entries carry an optional `models_1m` list declaring base model IDs backed by a `1M`-capable Anthropic service (omitted when empty so legacy request digests stay unchanged). Target servers must support explicit `Cli` / `Snapshot` turn modes.

## Verification

`make ci` covers offline CRUD, schema v1/v2 migration, secret elision, concurrent multi-process writes, host isolation, native and snapshot model execution, resumption, digest deduplication, and typed rejections, plus frontend offline/remote binding suites. Optional live Claude CLI smoke against a disposable localhost upstream fixture (zero paid API calls):

```sh
python3 scripts/smoke-providers.py --binary target/debug/latte-continue-server --claude /absolute/path/to/claude
```

## Session Model Selection & `1M` Context Variants

Each Provider supports up to `256` models (with optional display labels), automatically including its default model. Opening the composer model menu refreshes the catalog for that project's host and Agent, falling back to the last cached list for the same `(host, project, agent)` tuple if refresh fails (if effort compatibility cannot be confirmed from cache, selecting **Follow Agent** / `跟随 Agent` clears the override).

Selected models submit with the next message, overriding only that turn's launch snapshot while persisting on the session across reconnects. If a previously selected model is later removed from the active Provider, existing sessions/drafts/side chats display it as unavailable and block sending until switched or restored. Selecting `default` uses the Provider's default model when bound, or clears prior overrides to follow the native CLI when unbound (see [Claude Code Model Config](https://code.claude.com/docs/en/model-config)). For OpenCode, the native default returned by a fresh `session/new` is directory-scoped and is shown on new-task triggers; an empty selection on an existing/resumed session leaves that session's current model untouched rather than forcibly rewriting it to the directory default. Choosing the concrete default model explicitly applies it to the existing session.

For Anthropic Messages Providers, checking **Supports 1M** (`支持 1M`) on a model enables the `200K / 1M` bottom **Context** (`上下文`) segmented bar in the Model Popover when used with Claude Code: `200K` keeps the base ID (displaying `<name>`) and explicitly pins `200K`, while `1M` selects `<id>[1m]` (displaying `<name>[1m]` on the closed trigger) and sets both `CLAUDE_CODE_DISABLE_1M_CONTEXT` and `CLAUDE_CODE_MAX_CONTEXT_TOKENS` in private settings and child `ENV` so inherited host settings cannot override the choice. IDs already ending in `[1m]` (case-insensitive) are not doubled. Unchecking `1M` blocks further sends or queued dispatches of that generated ID. Traex ignores this Claude-specific flag and uses its own native `Standard / Max` modes.

## Reasoning Effort

Reasoning effort belongs to each Code Agent adapter rather than the Provider wire protocol, and renders as an independent fixed-width (`94px`) toolbar picker adjacent to the Model picker. Adapters advertise model-specific `effort_levels` and map selections to native flags; unsupported Agents never inherit Claude's levels.

Claude exposes `auto / low / medium / high / xhigh / max` filtered by model capability (`auto` displays `跟随 Agent` in the dropdown and clears prior overrides), passing `--effort` and `CLAUDE_CODE_EFFORT_LEVEL` per turn (see [Claude Code Effort Level](https://code.claude.com/docs/en/model-config#adjust-effort-level)). Known unsupported models hide the picker, while custom model IDs defer enforcement to the CLI/gateway.

## Claude Native Model Display Labels

When unbound (`Cli` mode), the catalog returns optional `model_labels` keyed by alias (`sonnet`, `opus`, `haiku`, etc.), reading `ANTHROPIC_DEFAULT_{FAMILY}_MODEL_NAME` (falling back to `_MODEL`) across host process `ENV`, `CLAUDE_CONFIG_DIR/settings.json` (`~/.claude/settings.json`), registered project `.claude/settings.json` and `.claude/settings.local.json`, and system `managed-settings.json` in precedence order (`1 MiB` per-file cap, `256`-char control-free label whitelist, secrets excluded; MDM/cloud policies and `managed-settings.d` remain CLI-owned — see [Customize Pinned Model Display](https://code.claude.com/docs/en/model-config#customize-pinned-model-display-and-capabilities) and [Settings Precedence](https://code.claude.com/docs/en/settings#settings-precedence)). Selection values remain native aliases without mutating CLI settings.

## Traex, Codex, and OpenCode Provider Mapping

- **Traex**: Maps snapshots to `anthropic_messages`, `chat_completions`, or `responses` via per-process `-c` overrides and dedicated secret `ENV` vars (bare Anthropic domains append `/v1` automatically). App Provider sessions explicitly use the `standard` backend variant so an inherited native `model_backend_variant = "max"` cannot reject custom models; native CLI mode keeps its selected Standard/Max variant. Threads can switch protocol, endpoint, credentials, and model across resumes; unbinding restores native CLI config. Custom Providers do not currently expose effort overrides (non-null effort is rejected). Live local-fixture smoke: `python3 scripts/smoke-traex-providers.py --binary target/debug/latte-continue-server`.
- **Codex**: Accepts **OpenAI Responses** only (`codex app-server --stdio`), generating a fresh per-process Provider ID with `env_key` (Bearer), `env_http_headers` (`x-api-key`), or unauthenticated isolation without touching native OpenAI login or config files. Live local-fixture smoke: `python3 scripts/smoke-codex-providers.py`.
- **OpenCode**: Supports all three protocols with Bearer, `x-api-key`, or no auth, generating per-process config from the turn snapshot and verifying model selection before prompt delivery while leaving native config files untouched; unbinding falls back to the CLI's current default model if the prior model is unavailable.
