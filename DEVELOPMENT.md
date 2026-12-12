# Development

Requires Rust 1.97 and Node 22+. Native macOS builds need Command Line Tools;
native Windows builds need the MSVC C/C++ toolchain, PowerShell 7 and WebView2.
`make ci` also requires actionlint and ShellCheck. The host server supports macOS,
Linux and Windows. Windows 11 supports five agent adapters, multi-shell ConPTY terminals, local NTFS Undo and unsigned x64 per-user NSIS packaging. Windows SSH discovers standard Server installations and can trigger a previously registered same-user task; see [SSH setup](docs/remote.md).

The Windows branch records a user report that real local Claude, Windows SSH, and
installation/upgrade acceptance passed. That historical report covers those
categories without a detailed environment or scenario matrix; it is not acceptance
of the combined latest-main build or of every integrated agent.
The integration environment also inspected installed CLI help without a prompt or
login: Claude Code 2.1.302 (resume/fork/permission flags), codex-cli 0.169.0
(app-server/sandbox/approval), and OpenCode 2.3.2 (`acp --help`). Traex and Cursor
were not installed there; these help checks do not establish model execution.
Deterministic fixtures, package inspection,
ordinary/elevated security gates, native interaction and hosted CI remain distinct
evidence; no blanket full-CI result is implied.

`make setup`, `make dev` starts the native application. On a fresh browser cache,
also run `make setup-web-e2e` (`npx playwright install chromium`; add `--with-deps` on Linux)
before running `make test-e2e-web`, `make test-e2e-fullstack`, `make test-e2e`, `make test`, or `make ci`. `make ci` runs the local
gate; `make package` builds an app without Developer ID signing and standalone release host server,
and on macOS also produces the verified drag-install DMG described below.
Use `make build` for a native debug build (an app bundle on macOS, desktop/server
executables on Windows). On macOS, both build modes finish with project-owned
ad-hoc signing and strict bundle verification. The CLI fixture never calls a model.

`make build`, `make dev`, `make prepare` and `make package` share platform dispatch:
`OS=Windows_NT` selects `pwsh -NoProfile -File scripts/desktop.ps1`; other platforms
use `scripts/desktop.sh`. The Make entry points require GNU Make and Bash; Windows
also requires PowerShell 7 (`pwsh`). Without Make/Bash, invoke the PowerShell script
directly. `make lint` uses the same platform dispatch through its `prepare` dependency.

On Windows use `scripts/desktop.ps1 <prepare|check|test|build|dev|package>`; it builds the
locked Server, copies the external sidecar Tauri requires, then runs the selected
step. Tauri validates `apps/desktop/src-tauri/binaries/latte-continue-server-<triple>.exe`
and `icons/icon.ico` before compiling, so `cargo check -p latte-work-desktop` needs
that prepare step first, including from an IDE. Windows uses the process user's SID
for private storage and peer checks, without rejecting elevated tokens. Both ends
must be the same user; Windows ACL/integrity/access checks remain authoritative. Windows
MSI, ARM installers and signing/updater publication remain unsupported on Windows. Windows.Data.Pdf renders bounded first-page thumbnails in memory. Opening links, revealing files, system preview, Explorer
file paste and SSH password askpass use platform APIs. Page find, PNG capture, JPEG previews, certificate information and scoped site data use
the reviewed `latte-work-windows-webview` WebView2 boundary (with a
`window.find` fallback), and the undecorated window draws its own
minimize/maximize/close controls.

`pwsh -NoProfile -File scripts/desktop.ps1 package` builds the locked production
Server and desktop for `x86_64-pc-windows-msvc`, then an unsigned NSIS installer
with `currentUser` install scope. WebView2 uses the silent download bootstrapper;
installation needs network access when the runtime is absent. It creates no Service.
Use `npm ci` first; the script uses only the local lockfile-matched Tauri CLI.
Cargo metadata resolves the actual target directory, including Cargo config overrides.
Release Server features and compiler artifacts are checked; fixture/debug builds
cannot be staged. Avoid changing Rust/frontend/package inputs during packaging:
the script records before/after source manifests, HEAD and dirty status, and fails
if build inputs change. Other documentation edits are recorded separately.

Each successful run preserves its exact installer, `.sha256`, Cargo logs and
`provenance.json` under `<cargo-target-directory>/windows-package/<unique-run>/`.
`pwsh -NoProfile -File scripts/verify-windows-package.ps1` discovers the latest
successful receipt; use `-ProvenancePath <absolute-path-to-provenance.json>` for
an exact run. Verify before rebuilding the referenced release binaries: provenance
retains their hashes and paths, not immutable copies of those compiler outputs.
With 7-Zip installed/on PATH, this extracts into a unique inspection
directory and compares embedded desktop/Server SHA256 and version against the
production artifacts. The untripled `latte-continue-server.exe` must be adjacent to the
desktop, matching its release resolver. Neither command executes the installer,
desktop or daemon; build/extraction evidence is separate from installation/UI acceptance.
Tauri CLI 2.11.5 temporarily changes the desktop bundle-type marker from `UNK` to
`NSS` before NSIS compression, then restores its compiler output. Provenance records
both hashes and the exact offset/27-byte marker transform. Verification hashes the
entire expected patched executable and rejects every other byte difference. A CLI
upgrade requires reviewing this pinned transform before package validation is enabled.
Focused validation: `pwsh -NoProfile -File scripts/test-windows-package.ps1`.
For standalone Windows Server builds, use `scripts/build-windows-server.ps1`;
`scripts/package-windows-desktop.ps1` owns installer/provenance production behind
`desktop.ps1 package`. The Windows server build embeds a small GUI-subsystem task host compiled for the same target. Explicit `daemon install` stages it in private state. The public server remains a console program, and the standalone artifact still contains one executable. Keep production builds free of `test-fixture`.

Focused Windows native regression commands:

```powershell
cargo test -p latte-work-server --bin latte-continue-server --locked
cargo test -p latte-work-server --features test-fixture --test native --test native_upgrade --test stdio_bridge --test runtime_native_agents --locked -- --test-threads=1
cargo test -p latte-work-platform -p latte-work-windows-security -p latte-work-protocol --lib --locked
```

These cover explicit session-bound approval, same-ID no-replay, crash/Unknown
recovery, concurrent idle image replacement, deferred upgrades on a compatible
busy instance, active-task/terminal upgrade vetoes, bridge EOF, real pwsh and NTFS
restoration/conflicts/partial failure. Windows native bridge tests also exercise
a deterministic v1 peer that stops a close batch at its first error, including
individual receipts and an incompatible Hello. This wire fixture is separate from
the actual historical `899411e` daemon used by Linux/macOS CI. The
`native-alternate-server` fixture is independently linked and must have a different
image hash; copying or renaming a binary is not different-build evidence.
Cleanup-failure unit regressions separately check retained ownership and failed
shutdown propagation. These fixtures do not establish real model or installer behavior.

On 2026-11-20, the integration of main `074cf95` and the Windows changes passed
`test-windows-host.ps1 -Suite Host` under a non-elevated token: 865 passing test
executions across 14 emitted executables, zero failures and 21 existing helper or
opt-in ignores. The 366 server unit cases execute twice in independently linked
images; this is not a count of unique cases. Native desktop tests passed 39 cases;
frontend typecheck, 1,298 tests and the production web build passed. Strict native
workspace and Linux server Clippy passed; Linux x64 and macOS ARM64 server
all-target fixture cross-checks passed. Cross-checks establish compilation only;
Unix runtime execution, hosted CI, native UI and live-model acceptance remain
separate evidence.

## CI and merge checks

`make test-unit` runs Rust crate-local and frontend reducer tests.
`make test-e2e` aggregates decoupled per-module E2E suites (`make test-e2e-log`,
`make test-e2e-protocol`, `make test-e2e-config`, `make test-e2e-client`,
`make test-e2e-server` across domain-split
`e2e_{core,claude,codex,traex,opencode,cursor,queue,workspace,skills_env,lifecycle,peer}` targets,
`make test-e2e-terminal` running `e2e_terminal` with `latte-term-test` VT100/TrueColor/mode-ledger assertions against real server PTYs,
`make test-e2e-web` domain-split Playwright browser tests (`workbench`, `terminal-ui`, `composer-queue`, `workspace-diff`, `settings-appearance`) against a typed Mock Tauri IPC harness,
`make test-e2e-fullstack` bridging the real React Workbench and `@xterm/xterm` directly to a real compiled `latte-continue-server` binary with deterministic CLI fixtures (both browser suites require `make setup-web-e2e` / `npx playwright install chromium` once per machine), and
`make test-e2e-app` on macOS using `prepare-stub` without building `continue-server`; when running inside an OpenCode ACP session whose
inherited `OPENCODE_CONFIG_CONTENT` points at a live socket plugin, isolate the gate
with `env -u OPENCODE_CONFIG_CONTENT make ci`). `make test-doc` runs Rust documentation
tests. On macOS, `make test-native` compiles and runs the standalone WebKit
site-data boundary and localhost favicon transport harnesses, prepares the real
`latte-continue-server` sidecar, and runs `continue-desktop` unit tests plus both
`e2e_desktop` and `e2e_sidecar` (`connect-local`, ownership claim, drain veto,
lifecycle close, and clean idle shutdown). They use a disposable
cookie store and loopback HTTP fixture, without browsing, login state or model calls.
`make test` runs all three portable layers and includes `test-native` on macOS;
`make ci` also checks formatting,
generated protocol types, Clippy, workflow/shell scripts, the frontend build,
and Rustdoc. `make setup` uses public npm registry URLs recorded in the lockfile.

GitHub Actions runs host check/Clippy, UT, final-binary E2E (partitioned into
concurrent deterministic shards via `scripts/run-e2e-shard.py`, each keeping
`--test-threads=1` inside its isolated runner), and release builds
on Linux and macOS. Frontend UT/build runs on Linux, macOS, and Windows;
Windows also checks and lints the Server and portable Rust crates, then runs
unit and native final-binary tests under a non-elevated test account. The CI-only
account setup is in scripts/test-windows-host.ps1; local runs must already be
non-elevated. Unix-specific PTY/Undo tests remain Unix-only; Windows native suites exercise
ConPTY and NTFS restoration. The elevated gate runs separately through
`scripts/test-windows-elevated.ps1` and requires an already elevated shell. A separate macOS job runs `make test-native`
with a bounded step deadline before building the native app. The same job
runs `make package`, verifies the ad-hoc signed release bundle and remounted drag-install DMG, and uploads the image
and checksum as CI artifacts. A Linux job runs `make test-ssh-skills` through a
disposable, host-key-pinned loopback sshd; it exercises the production SSH client,
capability handshake, independent host inventories, state changes, package import,
and reconnect. Test configuration paths are quoted; its disposable HOME child deliberately contains spaces. CI compiles the final test binary in a separate cold-cache step before the bounded SSH run. The wrong-key case must fail. It does not connect to a configured
remote host or use a model. A failed native test fails that job and therefore `PR Gate`; successful compilation alone is not
treated as native behavioral coverage.
`PR Gate` fails when any dependent job fails, is cancelled, or is skipped.
The repository ruleset must require `PR Gate` on `main` for this to block a
merge; a workflow file alone does not activate that remote rule.

Like Latte Code, dependencies and lint policy live in the Cargo workspace,
Make is the stable command surface, and Cargo/npm lockfiles are checked in.
Debug information is reduced; release builds use thin LTO. If sccache is on PATH,
Make enables it automatically. Do not globally install tools during setup.
Cargo target defaults to each checkout's target/ (avoids competing worktree
locks). Override CARGO_TARGET_DIR for a dedicated persistent build volume. CI
caches Cargo dependencies and npm content, separately per OS/toolchain/lockfile.
`make clean` never purges sccache, the Cargo registry, npm cache or runtime data.

Upgrading from pre-rename `latte-work` data preserves persisted state without manual
cleanup: the desktop frontend migrates allowlisted `latte-work.*` `localStorage` keys
to `continue.*` at startup (and falls back on read/write under full storage quotas),
`annotations.ts` and `predictions.rs` remain compatible with historical
`<!-- latte-work-quotes:v1 ... -->` manifests, `continue-config` allows loading
legacy `CONTINUE_*` overrides from pre-rename `providers.json` without blocking other
hosts while still enforcing strict validation on save and turn launch, `skills.rs`
honors legacy `platform:latte-work-context` preferences and `.latte-work-{disabled,uninstalled}`
archive directories, and Codex side-chat provider IDs preserve their persisted prefix so
existing threads do not fork on upgrade.

The server owns projects, sessions, SQLite events and agent children. Exactly
one daemon holds an exclusive file lock per canonical state directory (the
standard user state directory is the default). Clients use a private Unix socket;
SSH runs the same binary's `connect` bridge. The bridge starts the daemon when
absent, then forwards bytes. Disconnecting a bridge does not stop the daemon.
If a daemon's bound `control.sock` is unlinked or replaced while no client
connections, terminals or auxiliary jobs are active and all managed Agent sessions
are idle (`safe_to_close`), its periodic orphan check drains those idle sessions and
exits cleanly (`CONTINUE_ORPHAN_CHECK_MS` overrides the 30-second interval for
tests); active turns, pending approvals/questions, background work and open terminals
are intentionally preserved rather than forcibly killed.
Native `host_request` failures from a broken client carry the private
`HOST_CONNECTION_LOST:` prefix (not a wire-protocol change). The WebView reports
that host as disconnected even for metadata requests, while Server/application
errors remain scoped to their controls. Reconnecting replaces the transport;
late failures from an older connection cannot invalidate its replacement. User
messages are never automatically replayed.
Explicit state-directory overrides exist for tests and separate installations.

The desktop's local transport uses `connect-local`: it compares the running server's
executable SHA-256 with the bundled binary and requests an idle shutdown before
starting the new build. This identity is separate from wire protocol v1. The
private `server_status` / `prepare_upgrade` lifecycle handshake is available before
Hello and is not a WebView API. The latter binds to a server instance and closes
request admission atomically. Running or waiting tasks, open terminals, resources
being closed, and registered auxiliary jobs (including unconfirmed cleanup) veto the upgrade.
When the running instance declines to drain, the bridge verifies that it is
still connecting to that same instance and leaves the upgrade for the next
connection attempt. The normal wire-version handshake and capability checks
still apply. The App can load projects, open another chat, and reattach to a
live conversation on the compatible daemon while it is busy.
Local coordinators serialize via `upgrade.lock` and time out after 20 seconds.
SSH still uses `connect` for Unix, with no automatic remote replacement. Windows
SSH uses `connect-existing` to attach or trigger the user-installed task when the daemon is absent.
Legacy daemons
without the lifecycle handshake require a one-time manual restart after tasks
finish and terminals close. Restarting only the desktop leaves them running.

Wire protocol changes: edit continue-protocol then run `make types` and
`make fmt`. Desktop presentation must not import or reproduce Claude wire types.

Provider metadata optionally declares `models_1m` for existing base model IDs.
Missing/empty declarations preserve old catalogs and serialized request fingerprints.
The Claude adapter's model catalog translates declared capabilities into Default/1M
variants with explicit 200K/1M windows, using an unchanged model ID or that ID with `[1m]`.
For these modes, private settings and the child environment explicitly set
`CLAUDE_CODE_DISABLE_1M_CONTEXT` and `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, so inherited
settings cannot silently override the selected window. Undeclared models keep native behavior.
Existing model selection,
queue identity and per-turn local/SSH Provider snapshots carry the selection.
The Host validates the current declaration before admitting a generated ID.
Traex ignores this Claude-specific declaration and keeps its native backend modes.
Configuration management stays offline; execution hosts need the updated Server
to offer generated modes. No protocol version bump or automatic task replay is added.

Archiving an idle task first closes any retained native session, reaps its owned
process group, pauses pending messages and ends background subagents. Only a
confirmed close allows the archive flag to be saved; failures keep it unarchived.
Archive shares the exclusive execution-admission gate with undo, so another client
cannot reopen or send between close and persistence. Archived tasks cannot create
actors through queue actions either. Unarchive changes metadata only and does not
open an Agent; running/waiting tasks must still be stopped before archiving.

Project folder selection returns `{path, name}` from the native picker; remote
`browse_directories` includes the current directory's native `name` as well as
entry names. Hello's optional `path_syntax` (`posix` / `windows`) controls only
manual-path title/placeholder display, using the selected host's declaration.
The UI never rewrites submitted paths or treats Unix backslashes as separators.
Older hosts without these additive fields remain usable: entry names are reused
when available, otherwise the UI shows a generic folder title and leaves an empty
project name for the Server to derive. This does not change path authorization.


`recent_sessions` reads unarchived history across visible projects on the target host,
100 rows per page with an activity-time/session-ID cursor. Activity comes from saved
conversation events; opening/reading, lifecycle state and pin metadata do not reorder
history. Older databases are supported through an indexed event projection. Local and
SSH use the same request; older servers fail explicitly and should be updated.

Read docs/architecture.md for boundaries and docs/remote.md for SSH installation.

`latte-work-platform` contains shared OS directory lookup, owned file locks and
private application storage. Product directory policy remains in the Server's
`host_paths`; platform implementations are selected at module boundaries. Unix
private storage uses 0700 directories and 0600 files before writing credentials.
Windows ordinary state inherits parent ACLs; PrivateDir creates protected user-only
leaves and validates existing directories/files without repair. Host Provider and
launch settings use dedicated private directories. Windows App Provider configuration
uses an App-owned `private-providers` child, validates credentials before reading and
uses private temporary files for replacement. Safe old App/Server files are imported
once without changing their contents or the mixed-use App root ACL; unsafe legacy
objects fail closed and remain in place. See docs/providers.md for recovery and precedence.
The desktop's pending-close journal uses `PrivateDir`/`FileLock` through the same
platform boundary, and `latte-work-client` marks spawned stdio bridges non-windowed
on Windows so a GUI parent never flashes a console. A one-shot user-only named pipe
(`platform::pipe`, shared with the SSH askpass helper) reuses the control-channel
DACL and peer checks. Browser page find/capture calls the reviewed
`latte-work-windows-webview` boundary; only its private `win32` module allows unsafe.
Control-channel policy and Endpoint initialization, authentication, retry, EOF and
lease contracts are in [docs/ipc.md](docs/ipc.md). Windows ordinary state defaults
to LocalAppData; control/private leaves require exact user-only ACL validation and
pinned non-reparse ancestry. Existing unsafe permissions fail without repair.
See [the security boundary](crates/latte-work-windows-security/SAFETY.md) and
[architecture](docs/architecture.md) for paths, snapshot compatibility and Undo.
`process::ManagedChild` owns Agent/probe trees: Unix TERM/KILL groups, Windows
suspended assignment to kill-on-close Jobs with bounded empty-Job verification.
`spawn_daemon` is independent of bridge cleanup; `Shutdown` owns platform exit
notifications. Server fences admission, awaits concurrent Agent cleanup, then reaps
connection tasks before releasing IPC. Windows supplements inherited PATH from the registry without shell initialization. See [docs/process-lifecycle.md](docs/process-lifecycle.md)
for deadlines, FFI review, native tests and remaining validation limits. Native
security tests run under ordinary and elevated accounts separately; these are not
cross-user or mixed-integrity validation. The elevated CI gate is
`scripts/test-windows-elevated.ps1`; it requires an already elevated shell and
never requests elevation. Cross-compilation is distinct from native execution; full Server cross-checks
need a target C compiler for aws-lc-sys.
Focused checks: `cargo test -p latte-work-windows-security -p latte-work-platform -p latte-work-config --lib --locked`,
then Unix Server unit and upgrade/attachment/Provider final-binary tests for callers.

The desktop icon source is `apps/desktop/src-tauri/icons/source.svg`. Run
`make icons` after editing it, and include the generated PNG and macOS ICNS.
Keep the rounded tile within the 80% canvas safe area for consistent Dock sizing.

Provider protocol smoke tests can use a real installed Claude CLI with disposable
localhost upstream fixtures: `python3 scripts/smoke-providers.py --binary /path/to/latte-continue-server --claude /path/to/claude`. This optional native check
uses no paid model API; the automated `make ci` suite uses deterministic fixtures.
See docs/providers.md for module boundaries, persistence and compatibility limits.

## Sidebar terminal development

The terminal uses the v1 protocol contract on both the desktop and host. For isolated
native tests, a debug desktop accepts `CONTINUE_SERVER` pointing at a wrapper
that invokes the checkout's server with `--state-dir` in a temporary directory.
Do not replace a user's running daemon to perform smoke tests.

Focused checks: `cargo test -p continue-server --test e2e_terminal terminal_ --locked`
and `npm test` (frontend includes PTY output-cursor and no-input-replay
regressions). Native checks should cover Tab switching, panel hide/restore,
multiple shells, resizing, shell exit, and keyboard copy/paste.
Confirmed shell exit automatically closes its workspace tab and releases the host
terminal through `close_terminal`. Live output is drained before closing; restored
exited metadata also retires the tab. Disconnects and read failures keep the tab,
and exiting a nested shell does not close a still-running parent shell. Failed
cleanup remains visible for explicit retry rather than automatically replaying it.
Active terminals also track live `cwd` changes (via OSC 7 sequences and non-blocking
host process `cwd` checks) and PTY foreground-job occupancy (`foreground_busy`);
the workspace topbar directory menu resolves the project root and active Agent
working directory via `terminal_workdir`, retains up to 12 MRU recent directories
per host/project, enforces `only_if_idle` line-cleared `cd` writes inside the
serialized PTY writer thread after verifying PTY `termios` line-editor flags
(`!ICANON && !ECHO`), shell prompt state (`OSC` prompt hooks across `zsh`, `bash`,
and POSIX `sh`), and process-group membership (blocking builtin `read`, `PS2`
continuations, `exec` replacements, and same-group foreground children), spawns a
fresh terminal tab via `create_terminal` (`cwd`) whenever a foreground job owns
the PTY or idle ownership cannot be confirmed (including when user shell startup
overrides prompt hooks), and surfaces an explicit error
notice if a legacy host ignores `create_terminal.cwd`.

Windows 11 ConPTY and NTFS experiments remain available independently of product
integration: `pwsh -NoLogo -NoProfile -File scripts/test-windows-terminal-undo-experiments.ps1`
(`-Group ConPty|Ntfs` selects one). Use a non-elevated account, pwsh and a local NTFS
temp directory. The script records environment and logs under this checkout's
`target/windows-terminal-undo-experiments/`. Fixtures are ignored tests in the
private security Win32 boundary. Use `-OutputDirectory <path>` to select another log directory. These opt-in
experiments investigate ConPTY backpressure/cleanup and NTFS ACL/attribute publication
and rename races; their measurements do not replace product acceptance. Current
terminal and Undo contracts are in [architecture](docs/architecture.md).

## Agent adapter development

`crates/continue-server/src/agents/adapter.rs` defines the internal contract;
`agents/mod.rs` registers implementations: `agents/claude.rs` owns Claude Code
and `agents/app_server.rs` implements the shared Codex/Traex app-server v2 state
machine. `agents/codex.rs` and `agents/traex.rs` own their native capabilities.
Keep protocol order and wire messages in the implementation.
Runtime consumes common actions and retains approval authorization, process
supervision and persistence. Each opened conversation has a persistent actor;
Claude, Codex, Traex and OpenCode also retain a native process. Cursor uses an
explicit per-turn transport: Open only prepares host context and does not claim a
live native session. The additive `open_agent_session` and `close_agent_session`
requests do not send prompts; they share the local/SSH implementation. Runtime
serializes native output, durable turn admission, interruption and close. Persistent
native results finish turns without closing stdin. Cursor results remain pending
until stdout drains, the child exits successfully and its owned group is reaped. Task lifecycle and session-state
messages stay in the Claude adapter. Configuration changes are rejected before
admission when background work cannot safely be released. `Ready` must never implicitly send a prompt.

Subagent roles are optional `agent_type` metadata in both updates and snapshots.
The Claude adapter reads the explicit native `subagent_type` field from Agent/Task
inputs or lifecycle updates; descriptions, tool names and `task_type` are not roles.
Store merges preserve the role across native identity changes, progress, close and
restart. Older records and Servers may omit it; the UI leaves it absent.

Focused checks: `cargo test -p continue-server --bin latte-continue-server --locked`
for contract/adapter/runtime UT, followed by `make test-e2e` for real server/bridge
behavior with the deterministic CLI fixture. These do not measure coverage or
validate a live model service. Internal interface changes do not require a wire
protocol version increment.

### Cursor Agent per-turn transport

Cursor uses `--print --output-format stream-json` and resumes only the persisted
native ID. `CONTINUE_CURSOR` selects the Host executable. Its metadata and JSON
remain adapter-owned; Runtime owns spawning, output bounds, stderr redaction,
cancellation and process-group retirement. No force/trust/MCP-approval defaults
are injected. Model discovery is prompt-free; native-default permissions are not
an App sandbox. Ask/plan use only CLI-declared native modes.

A result alone is not sufficient: settlement and queue advancement wait for the
owned transport to finish. Missing result, conflicting native IDs, malformed output
or nonzero exit fail explicitly. If an admitted first turn ends before its native
ID is known, a subsequent prompt cannot silently create a replacement session.
Only request-bound, durable evidence from an exact `Command::spawn` ENOENT/E2BIG
failure permits an independent new request; old IDs still only reconcile, never replay.
Missing/legacy evidence, a started process without init, and failed evidence writes
remain conservative. Cursor validates its single prompt argument before new admission
(less than 128 KiB of UTF-8 bytes, no NUL), without reducing other Agents' limits.
The frontend separates Host preparation from a live native session. Model catalog
reads and historical Open tolerate a removed selection; actual Send still validates
current membership. Cursor resolves discovery candidates against the Host PATH/cwd
once, verifies and retains the absolute executable path, and uses that same path for
metadata and turns even when a session overrides PATH. Candidates are probed by
priority with a shared read budget; a compatible cursor-agent prevents probing agent.
PATH lookup uses the actual initial version spawn as the permission authority, not
any executable mode bit. Only a precise pre-start EACCES advances to the next
same-name PATH entry; an already-started CLI is not replaced after an incompatible
version/help response or a later help spawn failure. PATH file checks are interleaved
with probes: settling lookup never inspects a lower-priority path or symlink. Installed
locations are lexical candidates too, not filesystem pre-scans. Each new check is
admitted against the shared deadline; an in-flight blocking syscall is not a hard-wall
bounded operation. An explicit path never changes.
Each failed probe retires its owned group before a fallback is attempted. Queue edits
reuse Cursor input validation before saving; execution keeps its guard for old rows.

Focused checks: `cargo test -p continue-server --test e2e_cursor cursor_ --locked -- --test-threads=1`
and `cargo test -p continue-server --bin latte-continue-server cursor --locked`.
Installed `cargo-llvm-cov` can measure the new modules with
`cargo llvm-cov -p continue-server --bin latte-continue-server --locked --json --output-path target/cursor-coverage.json`;
report whole-project and Cursor-module coverage separately. Coverage output is local
build data, never product source. Real account/model turns need separate confirmation
and are not performed by deterministic fixtures. See [Cursor design](docs/cursor-agent.md).

## Session annotations

`annotations.ts` captures exact rendered-text offsets within one assistant message
with an optional user comment; `AnnotationUI.tsx` provides selection actions, a
compact pill Modal editor, inline draft highlights with speech-bubble badges, and
a read-only history disclosure. Main and side-chat drafts store annotations in
the existing App-lifetime `DraftStore`; editing them advances the submission version.
Cross-message selections and UI controls are excluded. Anchors validate the exact
quote before highlighting, with no fuzzy relocation after history projection changes.

The versioned annotation manifest is appended to ordinary prompt text before the
existing file-reference manifest (and forwarded cross-chat quotes carry a
versioned `continue-quotes:v1` manifest immediately before annotations so
handwritten Markdown `> ` blockquotes are never misclassified as forwarded
quotes). It travels unchanged through Send, queue admission,
native Agent input and persisted user events; no protocol field or Server upgrade is
required. Parsing collapses only a complete valid manifest and leaves unknown or
malformed text visible. Limits are 20 entries, 8,000 UTF-16 quote units, 4,000 comment
units, 96 KiB UTF-8 manifest and 128 KiB combined prompt. Native slash commands cannot
carry annotations. Queue take restores both annotations and references atomically;
if merged limits would overflow, the complete taken prompt remains in draft text.
Task Summary also strips the annotation manifest before scanning user or handed-off
input for resources. Side-chat admission checks the final UTF-8 message after adding
quoted context, before first-use session creation. Selection click suppression is
single-use and scoped to the control intersecting the current mouse gesture; it never
uses a retained document selection to block unrelated or keyboard actions.

Focused checks: annotations/AnnotationUI, Conversation, SideChat and drafts frontend
tests, plus final-binary `session_annotations_reach_native_input_and_replay_exactly_once`.
Browser fixture verification and real macOS WebKit/Agent smoke are separate evidence.

## Composer references and native Agent commands

`agent_commands` is an additive protocol request scoped to agent and project. The
host launches a metadata-only adapter handshake with a 12-second deadline, bounded
frames/message count and at most two concurrent probes. No user prompt or Latte
session is created. Process groups are terminated after discovery, failure or timeout.
Only the Claude adapter knows the initialize response's command schema. Commands
are checked again against the actual turn's initialize response before sending the
original prompt, avoiding Claude's unknown-command fallback to an ordinary model turn.
The existing send request ID, persistence, resume, cancellation and approval flow are
shared by native commands. Terminal-only commands absent from the native SDK catalog
are not synthesized. Agent command effects and configuration scope remain native;
Latte's explicit model/effort selections continue to apply on each launched turn.
Claude slash Skills are confirmed by the native `init.skills` catalog plus a CLI
command-expansion replay (`isReplay`), checked against the discovered command
catalog. CLI variants that expose synthetic user context (`isSynthetic`, or legacy
`isMeta`) also support a command echo followed by the Skill base-directory header
and body. The adapter persists one `notice` (`已加载 Skill：<name>`) per Skill per turn.
It never exposes the body or directory, invents a `Skill` tool call, or reports a
load from a submitted slash string alone. Child, idle and discovery frames do not
claim a parent load. Native context replay within the turn is deduplicated; a later
explicit invocation can report a new load. The UI keeps these notices visible
outside a completed turn's collapsed process. This uses the existing protocol;
the execution host Server must be updated to produce the notice. Old history is
not backfilled and old Servers continue without the extra load indicator.

App-owned `/agents` (and listing aliases), `/model` and `/effort` are resolved before
native command discovery or turn admission. The latter two open the existing model
selector or effort submenu; they never change native configuration via a CLI command.
These names are reserved across all Agents to keep one App navigation contract;
unsupported selections report their capability error rather than forwarding the
reserved name to a different native CLI.
The effort command refreshes capabilities before opening the submenu. Editing the
draft or switching sessions invalidates the pending command while the catalog
request can finish.
Arguments are retained in the draft with a menu-selection notice. A disabled/unready
selector reports its reason without clearing the draft or stopping a running turn.
Namespaced project commands remain native. The workbench send boundary also rejects
model/effort commands if a caller bypasses composer navigation.

The `@` picker reuses the server's bounded, canonical project-file listing for local
and SSH hosts. It attaches relative path references for the Agent to read, not file
uploads or clipboard screenshots. A remote server must be updated for command discovery.
The workspace-reference browser also accepts explicitly chosen files/folders outside the project:
native pickers are local-only, while manual absolute paths are resolved by the
selected execution host through `resolve_reference`. This bounded metadata-only
request returns a canonical absolute reference (or a project-relative path when
contained). It does not read contents, add allowed directories, change Agent
permissions, or relax `files`/`read_file` canonical containment. Remote hosts need
an updated server for this additive request. Late selection results are discarded
after project, host, session or composer state changes.
Focused tests: `npm test`, adapter/runtime unit tests and the final-binary
`agent_commands_discovery_dispatch_resume_and_unsupported_are_native` test. A real
CLI smoke check should separately verify discovery and a non-model native command.

### Cross-host `@` conversation references and internal `latte-continue` tools

Typing `@` at the root level of the composer queries visible unarchived conversations
across all connected hosts (`local_session_catalog`, falling back to `recent_sessions`
on older servers) alongside workspace files, presenting conversations and files in
separate grouped sections. Remote conversations display a muted trailing host badge
(`devbox`, `sandbox`, or the local host label when composing on a remote host);
same-host local conversations omit the badge. Selected conversations render as inline
speech-bubble chips with a 350ms hover card (title, project, host, status) and
click-to-jump navigation in both the composer and rendered user transcripts. Sent
user messages also collapse cross-chat forwarded `> ...` quote blocks (marked with
`continue-quotes:v1`) into a compact disclosure chip (`ForwardedQuoteSummary`)
matching `AnnotationSummary`.

Prompts serialize session references as backward-compatible `type: "file"` `session://`
URIs (`session://<host_id>/<session_id>?h=...&p=...&cli=...`, while also accepting
legacy `type: "session"` entries) inside the bounded reference manifest so both
upgraded and older desktop clients strip the manifest cleanly without inlining full
transcripts. Each `serve` instance provisions `latte-continue` in `<state_dir>/bin`. Unix uses a symlink. Windows stages a hard link to the current executable, with a copy fallback across volumes. The server binds a dedicated private IPC endpoint under `<state_dir>/cli`, injects its locator as `LATTE_CONTINUE_SOCKET`, authenticates CLI requests with session-scoped tokens (`LATTE_CONTINUE_TOKEN`), and exposes the built-in
`Continue Sessions` (`platform:latte-continue-sessions`) skill under Platform skills
(`skills.rs`). Toggling `Continue Sessions` in Skills Settings gates prompt injection,
`PATH` and socket environment injection, and authorization on the live CLI endpoint.

Access from `latte-continue` is strictly capability-gated to conversations explicitly
`@`-referenced in human-authored prompts of the calling session (plus 1-hop inbound
return grants recorded in `peer_session_grants` when an authorized peer interacts with
the session; agent-originated turns in `inter_session_turns` never escalate third-party
grants). Supported subcommands cover both progressive reading (`hosts`, `list`, `search`,
`show`, `turn`) and session coordination (`status`, `wait`, `send`, `event`, `watch`)
over the full-duplex `peer::Request::RegisterPeerBridge` channel routed 1-hop by the
desktop hub (`devbox ↔ local`, `devbox A ↔ sandbox B`). Automatic cross-session wakeups
carry a hop counter capped at `MAX_AUTO_HOPS = 2`, automatically downgrading further hops
to non-waking `EventKind::Notice` events while preserving the target session's own
`model`, `effort`, and `permission_mode`. All exported text redacts Provider secrets,
environment secrets, inline `Bearer`/`sk-*`/`ghp_*` tokens, and hidden projects, and
wraps output in `<continue-session-reference>` provenance tags. Before `Send`, the
desktop also stages redacted `CachedSessionSnapshot` records onto the execution host
(`stage_peer_session_snapshots`, bounded to 256 rows / 512 KiB per snapshot, plus
read-through caching on live reads) so Agents fall back to `source="cached-snapshot"`
if the peer host sleeps or disconnects mid-turn.
Focused checks: `SessionMentions.test.tsx`, `referenceMessage.test.ts`, `peer_sessions`,
`cli_tools`, and `skills` server unit tests, `duplex_peer_bridge_handles_reverse_queries_while_idle_and_in_flight`,
`traex_platform_instructions_preserve_native_instructions_and_toggle_cleanly`, and final-binary
`cross_host_peer_bridge_cli_redaction_and_offline_snapshot_fallback`.

## Remembered Agent selections

The desktop persists explicit model and effort choices per host / Agent in local
storage. New drafts restore those choices across projects and restarts; existing
sessions retain their own parameters. Reading a catalog or falling back from an
unsupported effort is not an explicit preference change. Selecting native defaults
persists null; missing effort leaves both CLI arguments and native effort environment
untouched, including when a Provider is bound. Claude resolves its own settings.
Focused checks: `useAgentPreferences.test.tsx`, `ModelPicker.test.tsx`, and the
final-binary `effort_is_applied_on_launch_resume_and_reset` test.

## Agent permission modes

The composer requests `agent_permissions` from the execution host. Each adapter
owns discovery, labels and launch mapping. Claude probes the installed CLI's
`--help`; when a flag or its choices are hidden, an invalid-value `--permission-mode`
probe with `--help` reads the CLI parser's own allowed choices without starting a
session or sending a prompt. Each subprocess has 5-second / 128 KiB combined
stdout/stderr limits and shares the probe concurrency limit. Only known modes
explicitly listed by the installed CLI are offered; help omission or an exit code
alone never implies support. See the [CLI reference](https://code.claude.com/docs/en/cli-reference),
which notes that `--help` does not list every supported flag. Account, model and managed-policy eligibility is
still enforced by the native Agent; rejection is surfaced, never replaced by a
different mode. Unsupported adapters fail explicitly.

A nullable `permission_mode` travels with each send, is stored with the Session
and participates in durable request identity. Null omits the CLI override.
Explicit choices are remembered per host / Agent; running turns cannot be changed.
Only the native CLI decides which tools require approval. Requests that reach the
host approval flow retain its single-use session-bound checks, even in bypass mode.
Permission changes do not edit native settings or expand sandbox/network policies.
The Hello capability `permission_settings` prevents a new client from sending
an override to an older server that would silently ignore the field. Remote hosts
must update their server; local and SSH transports share the same implementation.

## Local file attachments

The composer `+` menu separates local file attachments from execution-host workspace
references (`@` remains a direct reference shortcut). A multiple-file HTML input uses
Wry's native file panel on macOS; its File objects and HTML5 file drops share the
bounded clipboard byte-staging and SSH upload pipeline. The main window disables
Tauri drag interception so WebKit can deliver File objects, rather than exposing
arbitrary local paths through a new IPC command. File drops outside the composer
are prevented from navigating the app. Directory drops fail explicitly; workspace
directories remain path references. No server protocol or permission change is needed.

Selection/drop batches attach atomically, never send a prompt, and retain the draft
on failure. Failed files may be retried or removed before sending. Pending panels,
uploads and failures are invalidated on host/project/session or composer-state changes.
Path references (files and directories) render at their draft caret offsets inside the
composer text; attachment copies remain in the separate row. The offsets are draft-only
presentation state: submission still sends plain text plus the existing bounded reference
manifest, and a restored reference without an offset appears at the end of the text.
Focused checks: Composer.test.tsx, Conversation.test.tsx and pasteAttachments.test.ts;
native smoke should separately verify the system file panel and Finder file drops.

## Clipboard attachments

Composer paste snapshots text/files before awaiting native work. Plain text stays
at the selection; more than 8,000 UTF-16 code units or 200 lines becomes a UTF-8
`.txt` attachment. File URLs from the macOS pasteboard are handled by native code;
a conflicting text snapshot takes precedence over a subsequently changed clipboard.
Images/video/documents are file references, not simulated vision/video processing.

The desktop stages all pasted bytes in the local host's private `paste-tmp/`
directory under its state directory. An SSH task then receives a streamed copy in
that host's own `paste-tmp/`; only the destination path is attached. The native
adapter does not run Agents or change their permissions. macOS file URLs are
revalidated against the current pasteboard before opening. Local pasted directories
are references only; remote directory transfer is explicitly unsupported.

The additive `begin_attachment` / `attachment_chunk` / `finish_attachment` /
`abort_attachment` protocol bounds chunks to 64 KiB, each file to 64 MiB, concurrent
uploads to 8, and each host's managed cache to 2 GiB / 4,096 entries. Offsets and
declared sizes must match. Files become visible only after complete writes and
fsync. Unix private cache directories use 0700 and files 0600; Windows uses verified
user-only DACLs through the [private-storage boundary](crates/latte-work-windows-security/SAFETY.md). Incomplete in-memory
uploads expire after ten minutes on subsequent admissions; completed files remain
available for saved prompts and retries. They are not automatically deleted on
session close. Remote servers must be updated before using clipboard transfers.

Tests: `pasteAttachments.test.ts`, `Composer.test.tsx`, server attachment unit tests,
and final-binary `pasted_attachments_are_chunked_host_owned_and_abortable`. Report
native clipboard tests and actual remote-host execution separately.

## App-owned Provider configuration

`continue-config` owns App Provider definitions and per-host/Agent choices. It has
no runtime Agent or Server dependency. Tauri accesses it on a blocking worker using
a short-lived OS file lock. UI Provider CRUD must use `provider_request`, never
`host_request` or a local Server connection. Only model discovery and execution
contact the selected host. Each desktop send chooses an explicit snapshot or CLI
configuration, including for the local host. See `docs/providers.md` for read-only
legacy migration, paths and confidentiality requirements.

## Read-only change inspection and presentation metadata

`changes` returns bounded, project-relative `GitChange` entries grouped by staged,
unstaged and untracked status. `change_diff` returns one file's bounded content;
tracked files use literal Git pathspecs with external diff and textconv disabled,
and untracked previews use the existing canonical project containment checks.
The legacy `diff` request remains available, with status scoped to the same project
as its patches. New clients explicitly report unsupported requests on older
servers; use a matching remote Server revision for the structured view.

Approval events may include optional `tool_use_id` metadata from the adapter.
It only links presentation to a known tool call. Authorization remains bound to
the existing public approval request ID, session and single-use runtime decision.
Histories without this metadata still display explicit approval outcomes, but do
not guess which parallel tool an old decision belongs to.

## macOS window and application lifetime

The red close button hides the window and preserves its WebView and drafts. Dock
reopening restores and focuses it. A small macOS Objective-C delegate hook routes Cocoa Dock termination through
the event-backed Quit menu because Tao 0.35 does not expose a cancellable
applicationShouldTerminate callback. It adds only that missing method and leaves
Tao window/reopen handling intact; Rust contains no unsafe code.

Dock Quit and Command-Q close all native conversations and terminals owned by
the App instance, including ones with completed turns and live background work.
Dedicated cleanup transports bypass local upgrade checks and UI polling. Each
batch is idempotent and bound to both the daemon ID and App owner ID. The server
reserves the owned resources before closing them independently. A slow or
unconfirmed close leaves other conversations and the host handshake available.
Quit and reconnect split resource inventories into at most 128 IDs per lifecycle
RPC. Some v1 Servers stop a batch at the first resource they cannot close.
On a framed `upgrade_blocked` reply, Quit and local recovery retry each item
with the original daemon ID and owner ID. Each acknowledgement retires that
resource. If the bridge breaks, the journal retains the failed and unattempted
resources for a later connection. Remote recovery continues to adopt live resources.
The Linux and macOS final-binary suites run this case against the baseline
`899411e` daemon. Locally, set `CONTINUE_TEST_LEGACY_SERVER` to that
executable when running `make test-e2e`. The default uses the checkout's Server.

The size-bounded quit journal accepts larger host inventories and retains acknowledged remote adoption owners across a partial
recovery, so a later reconnect can finish without reopening or replaying work.
Each remote batch durably records its source and target owner before transfer.
If the acknowledgement is lost, recovery first reconciles that exact transfer
(the Server accepts either owner) before journaling a transfer to the current App.
Repeated App restarts therefore retain both possible owners without accumulating
an unbounded list of candidates; unrelated owners and changed daemons stay fenced.
After all batches acknowledge, recovery writes a consolidated durable handoff
before deleting any old record. The handoff survives final-cleanup errors and a
crash before in-memory registration; later recovery deduplicates overlapping records.
Recovery walks the directory in sorted pages of up to 128 records. Each page's
handoff reuses a source file and preserves its other hosts, so a fresh quit
record can be written while recovery is in progress, including beyond the first page. A reachable
local daemon's durable unknown-close state retains the quit journal while allowing
the connection to open for manual verification; transport failures remain errors.
Before reaping Claude on an explicit session close, archive or Quit, the host
sends the native `end_session` request to stop new work and let the CLI clean up
its background tasks. Explicit close confirmation requires the matching
acknowledgement, expected exit (code `0`, or code `1` after an observed
error/interrupted parent `result`, matching Claude CLI `-p` teardown), and a full
drain of task lifecycle events through EOF. This includes task starts that had
not reached the actor when the close began. By contrast, abnormal turn
interruptions (CLI crash, unexpected EOF, protocol error) and explicit turn Stop
or Stop-timeout resets reap the owned OS process group and registered auxiliary
jobs, settling as `Failed` or `Stopped` so the conversation can be resumed
directly; whenever a turn had started on a drain-requiring adapter and native
task drain was not confirmed, the host records durable
`unconfirmed_background_writes` (`agent_close_pending`, rotating to a fresh
confirmation token on every new unconfirmed exit so stale dialogs cannot clear
newer exits) together with an event-sequence interval in
`unconfirmed_write_windows` so any overlapping turn snapshot on any session
marks `background_pending` (persisting the undo fence even after closure is
later confirmed) while Undo, Archive, project-path moves and Quit remain fenced
until the user verifies and confirms closure. Likewise, when an inactive
session retains `unconfirmed_agent_closes` from an earlier unconfirmed close
(with no live actor or auxiliary owner), durable message admission or queue
admission (and never a rejected pre-admission attempt) promotes that record
into `unconfirmed_background_writes` inside the same SQLite transaction while
passive open, Undo, Archive and Quit stay fenced until confirmed.
The host still reaps the Agent process group within a deadline. An App
reclaim fences stale closes from an earlier App instance. New requests are blocked
while quitting; admitted requests cannot send new work after claiming a resource
if Quit has begun. This includes sends with an uncertain response: reconcile their
request IDs and ownership rather than assuming rejection or replaying the prompt.

Quit publishes a private, atomic resource record for its own App owner before
closing. A recovery RPC for an older owner can delay compaction, while the
original full record remains available for the next launch. The UI is never
blocked by a quit-failure dialog: cleanup has an 8-second overall deadline, then
the App exits. Unconfirmed work is not reported as stopped. Tab cleanup is advisory,
with a one-second budget; native resource ownership remains authoritative. The
next local connection reconciles unconfirmed closes over a separate transport
so the App can load projects and history while cleanup continues.
A disconnected remote server keeps executing and retains its Agent sessions:
it cannot infer App Quit from SSH EOF. On the next connection, the App reattaches
to surviving remote resources and fetches their actual state; it never replays an
old remote close, Open or Send. If the daemon has restarted or a resource belongs
to a newer App instance, the old record is discarded without touching that resource.
Records contain host targets and resource IDs, never SSH passwords, prompts or
Provider credentials. This lifecycle requires an updated server supporting native
resource ownership. Busy/shared daemons are not force-killed. OS force kill/crash
cannot run explicit cleanup and remains outside this graceful-exit guarantee.

Explicit Quit first emits a native `app-close-requested` transaction. Every mounted
Tab registers `useAppClose`, including hidden tabs: terminal panes await PTY close;
file/change panes pause refresh. Tabs own their cleanup; unmounting or hiding a
window is not a shutdown signal. Tab callbacks have a one-second advisory budget;
stale acknowledgements cannot approve a later Quit. Native ownership tracking
remains authoritative, blocks new work, and retains ambiguous terminal creation
records. Cleanup failures are diagnostic only and retain unconfirmed resource
records without opening a dialog. Within the eight-second overall budget, native
cleanup closes any remaining App-owned terminals and Agent sessions before
dropping connections; unreachable remote resources remain available for adoption
on the next connection.

The local daemon receives the existing instance-bound idle/drain handshake after
cleanup; busy/shared resources veto daemon exit without being killed. Session
close combines native and auxiliary-owner cleanup confirmation within the common
bounded observation budget; unconfirmed auxiliary cleanup is not a successful
close even when the main child has exited. Daemon shutdown stops auxiliary
admission, broadcasts cancellation and observes the registered owner inventory
until drained. An observation timeout records unconfirmed cleanup while owners
and the runtime remain alive; a fixed sleep is not cleanup evidence. Forced OS
termination or runtime failure remains best effort, with interrupted resources
Unknown and no prompt replay. Remote daemons remain alive. No unrelated sessions
or terminal IDs are enumerated and killed.
App transport pipes close on exit; connect-local and SSH bridges end on EOF.
Reopening reconciles events without replaying prompts.

## macOS drag-install packaging

- `make package`: build the release server and desktop, ad-hoc sign, then create the DMG.
- `make package-dmg`: package the existing signed release app without rebuilding it.
- Output: `$CARGO_TARGET_DIR/release/bundle/dmg/Continue-<version>-<arch>.dmg`
  and the adjacent `.dmg.sha256`. The default target directory is this checkout's `target/`.
  Version and architecture come from the app bundle and Mach-O binary, not hardcoded release names.

`scripts/package-dmg.sh` provisions a private Python venv in the target directory
using `scripts/dmg-requirements.txt` (pinned versions). macOS, Python 3 with venv/pip,
Command Line Tools and network access on first use are required. It never installs
global Python packages; unchanged dependencies are reused offline.
Before reuse, the wrapper checks that Python recognizes the checkout's private
environment, recreating incomplete cached tools when necessary. Inherited
Python search paths are ignored. `make test-native` covers both cases without
installing packaging dependencies or creating a DMG.

`scripts/package-dmg.py` owns the 600×400 white installation window, large app and
Applications icons, and center arrow. All staging and alias paths are canonicalized
before creating Finder metadata, avoiding the `/var` versus `/private/var` alias bug.
It validates the background reference, arrow pixels, icon positions, hidden window
chrome, Applications symlink, image checksum and strict bundle signature. It remounts
the compressed image read-only at a different path, checks the layout again, and
compares the desktop/server binary hashes with the source bundle.

The existing output is replaced only after validation succeeds. Temporary mounts
are detached on failure; failed staging directories are retained for diagnosis.
Run packaging serially within a checkout: do not run `make prepare`, debug builds
or another packaging process concurrently, since they share the bundled server.
Native Finder visual acceptance is separate from structural validation: double-click
the resulting DMG and check the arrow and icon layout. Opening its directory in an
existing Finder window can inherit that window's view settings. No Apple notarization
or Developer ID signature is implied.

## Context and usage telemetry

The additive `usage` event is persisted and replayed with normal session events,
shared by local/SSH transports; update the remote server to receive it. Old
histories remain unknown. Presentation filters telemetry before merging streamed
text. The composer exposes one neutral ring with a click/keyboard statistics panel.

Claude assistant input + cache-read + cache-write tokens describe the latest
main-agent request input snapshot, not a live tokenizer or cumulative context.
Per-step output tokens are placeholders and are excluded. Result `modelUsage`
provides contextWindow for the reported model or the explicit main-agent model
resolved at launch/init, allowing Provider aliases that differ from API model
names. Exact identities take precedence; normalized aliases must match uniquely.
Unrelated billing entries and subagent totals are never used for context occupancy.
Changing the main-agent model invalidates the previous capacity. Compaction/reset
invalidates the snapshot until a subsequent request. Result usage and API duration
are displayed for the latest submitted turn; sending clears those totals.
Cache hit rate = cache-read / (uncached input + cache-read + cache-write).
Missing capacity/counters remain unknown, including older CLI/provider responses.
Context breakdown, tool duration, TTFT and generation TPS are not fabricated from
wall time. Sources: [SDK cost tracking](https://code.claude.com/docs/en/agent-sdk/cost-tracking)
and [SDK wire types](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/types.py).

The additive `progress` event carries only waiting/thinking/replying phases.
Claude thinking block/delta events map to thinking without storing their text;
phase changes are deduplicated and subagent phase events ignored. See the
[streaming event contract](https://platform.claude.com/docs/en/build-with-claude/streaming).
The UI combines phases with current-turn pending tool IDs, explicit approval,
connection and cancel state. Silence never implies thinking; terminal sessions
remove the status line. Both progress and usage are excluded before text merging.

## Agent Shell environment

The App's Connection & Agent settings also save literal `NAME=value` overrides
per host/Agent in its private Provider configuration. A fresh native configuration
transaction captures Provider and ENV together for Open, Send, queue operations,
history redaction, offline rename and model discovery. `TurnProvider::Configured` transports the
ephemeral snapshot; only its digest enters request/queue identity. Empty overrides
keep the existing CLI/Snapshot serialization and fingerprints unchanged.

ENV persistence remains portable and preserves Unix case-sensitive keys. Native
execution validates using the host OS: Windows rejects case aliases of reserved
keys, profile/identity aliases (`USERPROFILE`, `HOMEDRIVE`, `HOMEPATH`, `USERNAME`)
and duplicate case-insensitive names. The native settings save path uses the
selected host platform; a Windows desktop does not impose Windows key semantics
on a Unix SSH host. The Server independently enforces its own native policy.

The `custom_agent_environment` Hello capability defaults to false. Both the UI and
native client reject custom ENV on older hosts before sending the request. Updated
local and SSH hosts apply overrides after the captured shell environment and before
adapter/Provider/effort controls. Environment changes participate in process
configuration comparison: active/background work is preserved, idle processes are
recreated on the next explicit use. No task is interrupted or replayed on save.
Codex/Traex model probes, launch-time native selection and Codex's separately
supervised title process use the same overrides.
Claude display labels and native child-history paths also use the effective ENV;
child reads retain the owning launch snapshot and all UUID/symlink/path checks.
Installation discovery and permission/command probes still use the host shell.

Names are POSIX-style, at most 255 bytes, with 64 variables / 8 KiB per value /
32 KiB total. NUL, host identity/cwd names and `CONTINUE_*` controls are rejected.
Values are not shell-expanded. Debug formatting hides values; credential-named
variables and authenticated proxy URLs are redacted from persisted Agent events.
Redaction visits typed content fields, preserving protocol tags and correlation
IDs. It matches raw content and one decoded JSON string layer, including mixed
ASCII Unicode escapes, either hex case and surrogate pairs, retaining source
offsets so unrelated text keeps its original encoding.
All overlapping matches contribute to the masked coverage. Raw replacements
expand to whole JSON escape tokens at both ends; an unfinished token touched by
a raw match stays buffered until its boundary is known. This preserves decoding
of retained content as well as the escape boundaries used by stream carry.
Text streams retain at most one possible secret-prefix suffix per channel, bounded
by six times the longest secret's byte length plus one incomplete JSON escape
(12 bytes), across 513 main/child channels. Parsing starts at the content boundary;
retained tails start before a complete escape token, preserving backslash pairing
across arbitrarily long runs and delta boundaries. Content boundaries
mask unfinished prefixes; raw tails never enter storage or replay.
Native child text blocks also mask unfinished prefixes at every independent
record/page boundary, including the legacy bounded snapshot. No raw suffix is
stored in the durable history cursor. Delivery receipts are interpreted before
their text is redacted; complete handback reports use the same redaction as their
Tool message. Compatibility normalization preserves existing report identities
and collapses previously duplicated identities before legacy pagination.
Native title reads use the live launch context and its configuration directory.
Every accepted turn must match that context, and both context ownership and
fingerprints are checked again before saving. Closed/restarted sessions with an
unknown custom context retain their saved title; legacy CLI-only titles can still
refresh without an Agent. Credentials and ENV snapshots are never persisted.
Each observed native identity records the launch configuration digest. Closed
session renames require the App's ephemeral snapshot to match that digest (or a
verified legacy request ledger), then use its effective configuration directory.
Unknown or changed contexts fail before native writes; they never fall back to
the host default directory. Existing path/symlink/inode checks remain in force.
Unsaved ENV drafts remain in App memory per host/Agent across settings navigation
and reconnects. Refresh replaces clean fields and preserves dirty or invalid input.
Focused checks: `agentEnvironment` and `AgentSettings` frontend tests, config and
protocol tests, `redaction` server tests, and final-binary `environment_e2e` tests.

At Unix daemon startup, the host Server captures exported variables from the user's
default shell (`SHELL`, falling back to the account shell), using `-ilc` in the
home directory. zsh, bash, sh/dash and fish are supported; each shell follows its
own startup-file rules (Bash login profiles must source `.bashrc` if desired).
The snapshot stays in memory and is reused for Agent discovery, permission probes,
command discovery and execution. It does not mutate the daemon environment or
Claude settings. Local and SSH Servers capture independently on their own hosts.

Shell exports overlay inherited variables; host identity, cwd and `CONTINUE_*`
controls remain authoritative. Adapter-specific environment removals/overrides and
the explicit per-turn Provider settings apply afterwards. Shell aliases/functions
and project-directory hooks are not imported. New shell configuration is loaded
on Server restart. For service managers or curated environments, set
`CONTINUE_AGENT_ENV=inherit` before starting Server to skip shell initialization.

On Windows, Server startup keeps the process PATH first, then appends absolute entries from machine and user registry PATH values, with bounded variable expansion and case-insensitive deduplication. Restarting the Server refreshes that snapshot after a CLI installation. `LATTE_WORK_AGENT_ENV=inherit` skips registry import. Both platforms apply adapter and
Provider overrides afterwards. The adapter resolves an absolute native CLI path
once against the effective Agent
environment and uses that same PathBuf for probes and execution. Resolution first
checks `LATTE_WORK_CLAUDE` (an absolute override; invalid values fail without fallback),
then the per-user `.local/bin` installation, then the effective Agent PATH. Windows accepts native executables and resolvable Claude `.cmd`, `.bat` and `.ps1` shims. The launcher resolves a sibling native Claude executable or a package-declared executable or JS entrypoint. Node receives JS and CLI arguments separately. An opaque shim or invalid explicit override fails discovery.

Capture has a 3-second timeout, a 512 KiB output cap and process-group cleanup.
Startup output is discarded using a unique NUL-delimited marker, not logged.
Failure retains the inherited environment and adds a diagnostic to Agent details.
Environment values, including credentials, are never persisted in the snapshot.

Provider authentication defaults follow the selected protocol: Anthropic uses
`x-api-key`; OpenAI uses `Authorization: Bearer`. A new blank API Key saves
`ProviderAuth::None`. Existing hidden credentials are retained until explicitly
cleared; switching to None removes the stored secret. Existing explicit auth
choices remain compatible. Claude Code requires a nonempty credential before
making a request, so the None adapter sends the public, non-secret token
`continue-no-auth` rather than inheriting a real credential. Thus None needs no
server-side authentication, but does not promise absence of the Authorization
header for Claude Code. Gateways that reject any such header are not supported
by this adapter.

Provider model catalogs preserve ID-to-display-name mappings in `model_labels`;
older files default to an empty map. Display names never replace IDs in Agent
requests. The native `fetch_provider_models` command resolves a draft's saved
credential only when its endpoint, auth and protocol still match, releases the
configuration lock, then fetches the model catalog. Discovery uses `/v1/models`
for a bare origin and preserves configured API prefixes, with Anthropic cursor
pagination. Requests reject redirects, have a 15-second total deadline, and
bound each response to 1 MiB, five pages and 256 unique models. A failure leaves
the edited catalog unchanged; successful results remain an unsaved draft.

Model discovery first requests the unversioned catalog to retain canonical IDs from
compatible gateways. For Anthropic providers, an HTTP 400 response retries with
`anthropic-version`; the existing timeout and pagination bounds still apply.

Local lifecycle checks retry a failed read-only `server_status` exchange up to three
attempts inside the existing 20-second coordinator deadline. Upgrade admission and
application requests are never retried by this helper. Desktop startup progress
lives in the composer; disconnected errors use a concise retry control with the
original diagnostic available on hover.

Opening historical sessions reads a bounded latest `history` window (up to two
turns, 128 compacted events / 256 KiB, with a 16,384 raw-event scan cap). Consecutive
text fragments are joined for transfer only; original persisted events remain
unchanged. A raw `before` cursor supports older pages without gaps or duplicate
text. Split final text and older unresolved approvals in the current live turn
must be assembled before reveal. When the visible transcript cannot scroll
beyond the 90px bottom-follow threshold, older pages load serially until upward
scrolling can leave follow mode or history ends,
including after a resize or collapsed content change. Hidden/disconnected views
do not start reads; failed or non-advancing pages require an explicit retry.
Older records also load on upward scrolling or explicit request, preserving the
viewport anchor. Older servers without `history_window`
still use the compatible full Poll replay. The conversation reveals the latest
window after positioning at the bottom across two animation frames; later live
updates retain normal follow behavior and manual reading positions. A scope change cancels
pending reveal work so a stale session cannot reveal the new conversation.

## Conversation lifetime and reading position

Completed main and child transcripts fold earlier assistant prose, tools, tool
images and ordinary notices together. A normal completed turn has one process disclosure;
user handoffs, approvals, Skill-load notices and change results remain
visible boundaries. Empty file-change snapshots share the card's visibility rule
and never split a process into adjacent disclosures. Projection preserves prose
row breaks and retains the raw snapshots for change selection and undo state.
The entire terminal reply after the last execution/input
boundary stays visible, including paragraphs split by metadata; copying and the
navigation preview use that complete reply. The wire text has no semantic phase:
we do not infer report importance from length, Markdown or keywords. Earlier
unphased reports remain intact in the process, whose summary explicitly counts
earlier reply segments. A completed child's native summary matching recorded prose
is shown once as the delivered report, ahead of a later receipt in precedence.
Running, waiting, failed, unknown and incomplete histories retain visible evidence;
stopped turns preserve prose order and fold tools only. Disclosure identity uses
the owning host/session and segment start, preserving expansion through metadata
refreshes and later prose. This changes presentation only, with no stored-event
rewrite or remote-server upgrade requirement.

Each transcript keeps at most 256 in-memory disclosure choices, scoped by its
host/session owner and stable group identity. Temporarily revealing a running
continuation or a child history read does not discard the user's choice when the
completed process returns; a new group still starts collapsed.

Opening an unarchived conversation also opens its native Agent session, even without
sending a message. Switching conversations preserves all opened sessions (an optional
`CONTINUE_IDLE_SESSION_TTL_MS` override with a `15,000 ms` minimum floor — above
the 10s hidden-window poll ceiling — can auto-release background idle runtimes that
have stopped receiving foreground `Poll` reads without altering durable status or
`native_id`). `ProjectAgentSessions` projects each managed session's host-clock
`idle_ms` inactivity duration alongside live open/busy flags so the project context
menu can close idle sessions inactive for `>= 2h / 12h / 24h` (`关闭不活跃对话`) free of
client/SSH clock skew and without touching running, waiting, busy or active side-chat
families; older servers that omit `idle_ms` disable the inactive submenu rather than
guessing from `created_at`. The
conversation menu's Close releases the native runtime and returns the selected
conversation to a draft; history remains on the host. Stop interrupts one turn
and keeps the native session open. Native reconnect restores every App-owned
session, including conversations not currently selected, without replaying prompts.
An actual process/daemon restart cannot recover in-flight subagents; interrupted
execution stays failed/unknown while native history is reopened. If the daemon
survives a desktop restart, reopening a conversation with background work
reattaches to the existing process and continues reading its events. A busy
compatible daemon can continue serving the App while the upgrade is deferred.

The transcript stores its scroll offset and follow-latest preference in App memory
per host/session. Switching back restores that position after concealed layout;
newly opened/explicitly closed-and-reopened conversations and recovered host
connections use a fresh reading scope and reveal the latest position. Settings
navigation does not discard reading positions. No scroll preferences persist across
App exit.

Local and SSH hosts share one initialization and connection-reuse flow. Concurrent
startup consumers share the same handshake and project snapshot; switching to an
already connected host does neither again. A deliberate reconnect or a transport
failure replaces the connection and reconciles the owned sessions without sending
prompts. Disconnected hosts retry independently, including hosts whose conversations
are not selected; healthy hosts are never reinitialized by those retries.
Returning to an opened conversation reuses its completed history and polls
after the last sequence number; settled conversations back off their poll interval
after initial post-turn checks and pause background list refreshes while the window
is hidden, resuming immediately on visibility or activity. The in-memory history cache is bounded to 12
conversations and 16 MiB (with subagent transcript caching bounded to 24 MiB); a changed daemon identity invalidates that host's cache.
Reading-position restoration is independent of transport and cache availability.

Each host keeps independent persistent request lanes for history/UI reads, Agent
control and slower CLI metadata. Local and SSH use identical routing. Additional
lanes attach to the existing daemon during initial connection and are coalesced;
navigation does not create transports. A reconnect replaces all lanes and fences
stale responses by connection identity and daemon ID. No Send is retried.

Draft acknowledgement uses content versions in the in-memory DraftStore. Duplicate input updates and empty-reference scope initialization retain the submitted version; actual text, preset, reference or host/project/Agent scope edits advance it. A successful acknowledgement clears only its version, including after first-send session adoption. Failures and unknown transport outcomes retain the draft without replay. Deleting and retyping the same text is a new edit and survives an older acknowledgement.

While acknowledgement is pending, only the unchanged submitted version is hidden
from the composer's text, reference chips and Skill preset. Its canonical contents
remain in DraftStore; failure or disconnection reveals them again. A different
scope or newly edited version is never hidden. A polled running state alone does
not confirm admission or enable Stop. Before native activity arrives, the active
turn shows sending rather than waiting for a model response; reported progress,
tools, approval, stopping and disconnect evidence take precedence.

Inline code spans in assistant and subagent messages gain bounded interactivity
when the conversation provides workspace actions. A span that parses as a bare
http(s) URL opens through the shared link handling (internal tab or system
browser per the stored link target). A project-relative path with an extension,
dotfile or trailing slash opens in the workspace file browser on every host;
a `file.ts:12` line hint is stripped rather than treated as part of the path,
and any `..` segment keeps the span plain text so a joined project-root path
can never resolve outside the project. An absolute or `~/` path resolves on
the execution host's terms: local paths open with the default app, while
remote absolute paths are copy-only — left click copies the path — because the
server's canonical containment deliberately never reads outside a project.

Chips expose a context menu modeled on the shared link menu. Hovering a chip
shows the full path after a 350ms delay — resolved against the project root
when known, with a line hint rendered Codex-style as `(line N)` — plus a muted
hint matching the available actions; scrolling, resizing, Escape, clicks and
menus dismiss it, including while the reveal timer is still pending. Markdown
link targets follow the same contract through `classifyLinkHref`: http(s)
keeps the shared link menu, `file://` unwraps to an absolute path, `#L12`
fragments and `:12` suffixes ride along as line hints, and anchors/unknown
schemes render as plain text instead of dead blue links. Local-path links and
chips share one open path and one context menu: project-relative targets (and
absolute targets under the project root) open in the workspace file tab on
every host, while other local absolutes fall back to `open_path`.
Project
files use the bounded `preview_source` read for 另存为 and content copy on
local and SSH hosts alike; local external paths use desktop commands that
expand `~/` and require a bounded absolute path. Explicit `open_path` actions
resolve the existing target and invoke the platform default handler without
file-type or executable-bit restrictions, including apps and installers
(`.app`, `.pkg`, `.dmg`, scripts and executables); OS prompts remain authoritative.
Other actions keep their own contracts: `reveal_path` is macOS-only reveal; `save_local_file_as` streams a
dialog-targeted copy, `read_local_text` caps at 2MB and refuses binary
content, `save_file_as` caps dialog writes at 32MB, and VS Code opens only on
the local host and only when the project root is known. Copy and save
failures surface through the existing status-issue panel; a cancelled dialog
is silent. Views without workspace actions keep plain code. Ordinary code,
branch names, commit hashes and shell snippets never become interactive;
classification stays heuristic and misses are harmless. Focused tests:
`inlineReferences`, `MessageContent` and the `continue-desktop` command
suite, which `make test-native` runs inside the CI gate.

## Native subagent presentation

The additive `subagent` event and `subagents` request use the same local/SSH protocol.
The server persists a latest child-task projection atomically with each event so a
bounded history window cannot hide a still-running child. Snapshots stream all child
records in frame-bounded `rowid`-keyset pages (`offset` / `next_offset`) with
per-page `truncated` flags for single-page client compatibility, while the client
aggregates all pages and sorts active and newest tasks first.
Only the Claude adapter interprets native Agent/Task calls, task_started,
task_progress, task_notification and task_updated patches. Tool-use IDs merge
foreground calls with native task IDs; background launch acknowledgements do not
mean completion. Shell background tasks are excluded from the subagent list.
Child tools update child activity rather than the main-agent transcript/status.
A main result does not finish its background children. Explicit process close
marks children stopped only after process-group cleanup; process failure or daemon
restart marks unfinished children unknown, including after a completed main turn.
Live text streaming tracks at most 512 child IDs. On overflow, existing streams
continue and new child streams wait for complete assistant messages/native history
instead of failing the parent. Skipped streams never restart midway through their
text; admission resets only at a new turn with no unfinished children or streams.
Transport reconnect neither starts children nor replays their prompts.

The conversation summary opens a closeable Subagents workspace tab, grouped by
active, completed and other states. Selecting a task opens a separate named tab,
keyed by stable child ID; repeated selection reuses it and leaves the list intact.
The child tab reads dedicated `subagent_history` forward pages. Full redacted
stdout events and native child records persist separately from parent events,
joined by the task's stable ID. The legacy `subagent_transcript` bounded snapshot
remains available for old clients, but its limits do not govern the child UI.
The additive optional `prompt` field reads the original, already-redacted parent
Agent/Task tool input by session and tool-use ID, independently of loaded chat
pages, and survives restart. Missing input stays absent; the UI exposes saved
input in a separate “任务指令” disclosure above process and final output.
History pages contain at most 128 events / roughly 256 KiB; a larger individual
event remains intact within the protocol frame limit. The client reads successive
pages while visible, including after completion, and joins the complete final
answer before marking it final or folding the process. Hiding a tab stops further
page reads; reopening or reconnecting resumes from persisted records without
executing an Agent or replaying a prompt. Cursor progress is validated.
Claude filters child text from parent stdout, so the owning Runtime also indexes
its native JSONL from the beginning in forward pages. Paths derive only from the
registered cwd, parent UUID and native child ID; output_file paths are ignored.
Each scan reads about 512 KiB of complete records, individually bounded by the 2 MiB protocol frame with reserved envelope space;
oversized or malformed records fail explicitly instead of being silently clipped
or skipped. No-follow regular-file checks reject symlink directories and changed
file identities. Every accepted record verifies parent/child/sidechain identity;
hidden thinking blocks remain excluded. Partial last lines are retried after the
producer appends a newline. SQLite persists the file cursor and redacted pending
handback messages, so confirmations can cross page boundaries. A capture cannot
regress a newer persisted cursor. Terminal notifications also index full pages
under a three-second total budget before the original context can be replaced;
subsequent visible reads continue an unfinished capture. After a runtime closes,
the desktop can supply the same ephemeral Provider snapshot through the native
client bridge. Recovery compares its digest with the accepted parent request
before the child started; unknown or changed contexts only serve redacted caches.
Matching historical reads index the original file without opening an Agent or
replaying any request. Only a digest enters the durable request ledger.
Successful native `SubagentHandback` delivery promotes its full `message` only
after the matching result explicitly confirms success. Tool fields and final
prose have no legacy 16 / 32 / 128 KiB clipping. Source credentials are redacted
before storage. Pre-upgrade snapshots are still usable without execution; if
fields were already discarded and the owning original record cannot be read,
the UI explicitly marks missing source evidence instead of a display-size limit.
Native reads have a three-second deadline and a shared two-reader limit; stopped
runtimes serve persisted records or recover native pages only with a verified
historical redaction context, without opening or replaying an Agent. No untrusted transcript paths are read. The visible child list refreshes independently of parent
events, and active child transcripts use the same 650 ms polling gap as the main
conversation. Reads are serialized; metadata revisions coalesce into one queued
refresh without invalidating an in-flight read. Completion queues a final read
and stops periodic polling. Hiding a tab stops its periodic reads; showing it
refreshes immediately. Host/session/child/connection changes fence late responses,
and recorded evidence survives read failures and reconnects. Successful completion folds the process by default
and keeps the final native output visible; failed/unknown children retain their
process evidence. The detail uses the main conversation layout, tool rows and
reported-phase status row without a composer; scrolling up pauses following and
offers the shared return-to-latest control. Tools without a result remain unconfirmed, never successful.
Old histories without captured child events keep their native summary. Both the
local client and remote host need the additive transcript request to use this view.
Hiding or closing a child tab never stops execution. Child result envelopes cannot
finish the parent turn. Trailing empty/duplicate success results while idle are
ignored; result-only autonomous replies and actual failures remain visible.

The Task Summary tab shows compact, read-only sections with uniform empty states.
Each section has an independent disclosure button and a count that updates while
collapsed. Child-agent status groups also collapse independently: completed children
start collapsed, while active and other states start expanded. Explicit choices
are cached by host/session for the current app run, bounded to 64 scopes; refresh
and incoming events do not overwrite them. Collapsed content stays mounted to
preserve nested state. Disclosure is presentation-only and does not change polling
or execution. The separate refresh control never toggles disclosure; native button
keyboard behavior and reduced-motion chevrons are preserved.
Its append-only event projection reuses parsed records; prepended history and
replaced records reset it. Unfinished streamed text is parsed on settlement, not
on each token, and Markdown fences are stripped in a linear line scan. TodoWrite
replaces its own snapshot while retaining TaskCreate records. Branch reviews are
read on opening, settlement and explicit refresh, independent of streamed tool
activity. Confirmed non-Git directories return `not_git_repository` through the
existing error envelope; Task Overview, Task Summary and Changes stay silent without a status
alert or invented zero totals, and bounded `git_repositories` discovery lets umbrella workspaces
inspect contained child repositories, initialized submodules and `.worktree` / `.oh-my-code/worktree`
linked worktrees via optional `repo_path`. Resources, tools and non-Git turn snapshots remain
available. Other Git failures stay actionable, including incomplete `.git` markers.
The desktop retains Server error codes; older remote Servers must update to provide
this distinction. The lightweight source inventory refreshes at most once every
two seconds while running, with one read in flight. Authentication prompts suspend these reads.
The single hover/focus background on each workspace tab includes its close control.
Project names and history-scope paragraphs are not repeated in the inspector;
the footer offers explicit earlier-history reads, with scope in its tooltip.
Resource links reuse a visited page's declared favicon when available, otherwise
load the corresponding HTTP(S) origin's `/favicon.ico`, without a referrer or a
third-party icon service. Missing icons retain a link glyph without an error notice.
Image loading is lazy; summary collection does not fetch page bodies to discover
icons or titles. The main WebView CSP allows HTTP(S) favicon paths
while keeping script, connect and frame policies unchanged. Titles still come from
conversation labels or previously visited browser pages; untitled links show one
compact address rather than repeating the hostname above the URL.

`skill_info` resolves current installed Skill metadata on the execution host without
starting an Agent, changing access or evaluating Skill body/template commands.
The Claude implementation reads known personal/project folders (including linked
skill folders) and namespaced installed-plugin records; unsupported, missing and
ambiguous metadata are explicit. This is current-file metadata, not proof of the
exact Skill version used in an earlier turn. Location reference:
[Claude skills](https://code.claude.com/docs/en/skills#choose-where-skills-load).
Metadata reads use two concurrent blocking workers, a three-second deadline,
64 KiB Skill files, a 256 KiB plugin index, and bounded candidate counts. Clicking
an available Skill selects its canonical directory through `resolve_reference`,
then opens `SKILL.md` directly in the shared Files tab, with the directory tree.
Task files use the same Files tab. An external file click resolves exactly that file;
its preview does not browse or grant access to its parent. Explicit directory
selections retain their canonical preview scope, separate from project browsing.
Task Summary presents file names, paths and Skill descriptions with direct open actions;
it does not expose retained permission scopes or authorization management. Hover only reads
metadata and never grants directory access. Preview still enforces canonical containment,
including escaping nested symlinks. The Server retains the `reference_access` metadata API
for reading the project's canonical file/directory scopes.
`revoke_reference_access` removes exactly that project's recorded scope even when
the original path no longer exists; subsequent preview requests recheck permission.
If no exact recorded key matches, existing absolute aliases are canonicalized with
a five-second deadline outside the database lock before deletion. Missing paths
remain idempotent. Admission checks and upserts share one SQL statement, so concurrent
connections cannot exceed the 512-scope limit; activity-index replacement is transactional.
Other explicit task sources or uploaded attachments may independently
allow access. Retained grants are bounded to 512 per project; list responses also
stay within half the wire-frame budget, accounting for JSON escaping. Older
oversized lists are disclosed as truncated and can be reduced by revoking entries. Neither listing
nor revocation opens an Agent or grants new access; older Servers fail explicitly.
Local and SSH hosts share this additive request; older Servers must update for
metadata. Failures do not fabricate descriptions or paths. Focused checks include
`claude_skills` unit tests, `SkillRow`/`TaskInfo` frontend tests and the final-binary
`skill_metadata_is_host_local_read_only_and_preview_requires_explicit_reference` test.

The topbar Task Overview popover links to changes and subagents. The Sources
section and source tabs are currently removed from the workspace UI. The source
inventory and scoped preview APIs described below also back the summary and Files tab;
Composer references continue to use their existing add and send flow.
The desktop owns a single `/agents` (子智能体) navigation entry for every Agent.
Native commands carrying the `subagents` presentation hint, and the reserved
`/agents`, `/list-agents`, `/tasks` and `/subagents` aliases, collapse into this
entry instead of exposing duplicate native wizard/list controls. The built-in
entry remains usable if native catalog discovery fails. Selection fills the
draft; submission opens the current conversation's Subagents tab without sending
to the Agent, creating a conversation or writing a user event. Bare navigation
clears only command text and preserves references. Arguments never reach the
Agent: the panel opens with an explicit unsupported-arguments notice while the
draft and references remain intact. Navigation works during active tasks and
while disconnected; it never stops the Agent or changes its lifecycle state.
Adapter-specific pasted navigation commands are routed after metadata discovery,
with late results fenced by the current composer context.
Unsupported commands are not added to the catalog. These controls observe native
execution; individual child steering/stopping is not synthesized.

Focused checks: adapter/store UT, frontend SubagentsPanel/useSubagents/Composer/
useWorkbench tests and the final-binary
`subagents_native_commands_snapshot_reconnect_and_close_share_one_protocol` test.
Native UI and actual model-driven Claude delegation remain separate evidence.
`python3 scripts/smoke-subagents.py` uses the installed real Claude CLI with a
disposable localhost Anthropic model fixture. It verifies actual foreground and
background Agent execution, child Read isolation, terminal notifications,
reconnect snapshots and native listing-command metadata without paid API calls.
It never dispatches listing commands into the conversation used for UI checks.
It does not verify a live model's delegation decisions. `--pause-for-ui` prints
an isolated state directory and bounded release/finish markers for native UI checks.
SDK lifecycle reference: [native task types](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/types.py).

### Task changes and source previews

Claude tool-result images are converted in the adapter to agent-neutral
`ToolOutputBlock` arrays (text or inline raster MIME/base64). Image bytes are bounded
to four blocks and 384 KiB encoded per result. URL and SVG image sources are not
loaded. Existing saved Claude results are projected on read without rewriting the
original events. Tool-result image rows render as compact thumbnails outside
folded tool groups while live and fold with the completed turn's execution
process; click opens the shared modal image view with native clipboard copy and
save-as download actions.

The additive `preview_change` request reads the exact before/after version of a
turn, task or Git comparison. It returns at most 64 KiB per chunk, rejects images
over 16 MiB, uses byte-sniffed PNG/JPEG/GIF/WebP MIME, and permits two host readers
with a 20-second per-request deadline. Frozen turns never fall back to live files;
snapshot SHA-256 is checked before rendering. Git blob IDs and live-file metadata
fence versions across chunks; index, commit, rename and untracked scopes follow
the same comparison as the textual diff. Missing sides are explicit. Desktop
reads stop after a 30-second overall deadline or when hidden/replaced. A matching
execution-host Server is required; older Servers report unsupported preview.
No filesystem grants, Agent execution, or remote daemon restart are introduced.

Before the first accepted agent request spawns, the server stores a durable file
baseline in the task database. The request is persisted first.
Direct-send acceptance is returned immediately after the request and User/Running
events commit, before snapshot capture or Agent startup. A slow snapshot must not
outlast the caller's confirmation deadline and restore an already submitted draft.
Preparation failures after acceptance remain explicit failed-task events; they
never reject or replay the admitted request.

Git-visible files (including tracked and untracked dirty files) are read without
changing the index, refs or user files. Non-Git projects use a recursive file inventory, skipping
`.git`, `node_modules`, `target` and `.DS_Store` and refusing symlink traversal.
Snapshots have no fixed file-count, directory-entry, per-file or total-byte caps.
File reads use 64 KiB asynchronous chunks and fallible allocation; the 12-second
capture deadline and path containment checks remain. Git file enumeration and
change statistics do not share the display preview byte cap. Unknown and symlink
entries remain partial; old tasks without a baseline never retroactively infer one. Task totals/diffs compare
this baseline with the current worktree, regardless of staging or later commits.
This is temporal attribution: other writers in a shared directory can appear in
these net changes. The unified change review page selects task, saved-turn and Git comparison scopes.

Windows supports Undo of eligible ordinary-file additions, modifications and
deletions in both Git and non-Git projects on local NTFS. It uses saved before/after
bytes and requires complete file identity, permission and attribute evidence;
legacy non-Git snapshots that lack this eligibility evidence remain explicitly
unverifiable. Ordinary-directory Undo on Unix uses the existing Unix restoration
backend. See [restoration constraints](docs/architecture.md#per-turn-restoration-and-windows-undo).

For Windows non-Git Undo, the server lazily creates a private project-local
`.latte-work-undo/<attemptUUID>` recovery area. Its namespace must match a durable
registration in the original daemon's database and a bounded `owner.json` manifest.
Registration commits before before-image staging. Verified managed roots are
excluded from live file capture, listings and diffs, including Git force-tracked
paths and rename endpoints; frozen historical turn diffs and commit/blob views
remain unchanged. Existing Git recovery stays in `<gitdir>/latte-work-undo` with
its existing v1 intent; Git roots are not thereby treated as private managed roots.

The registry and manifest guard against accidental namespace collisions, not a
malicious process running as the same user. Collisions, mismatches and orphaned
managed stores fail closed. A lost or alternate database cannot adopt an existing
namespace. The server does not automatically repair, adopt, delete or garbage-collect
these stores; attempt directories and displaced originals remain after success or
failure for inspection.

Explicit user reference manifests and actual native tool calls are indexed durably.
The compact Composer manifest and legacy expanded manifest are both recognized;
the compact form preserves paths/types and necessary attachment names/kinds while
omitting repeated MIME and formatting metadata. Saved requests still contain the
exact prompt dispatched to the Agent. The transcript extracts only valid complete
App manifests for attachment presentation; arbitrary/malformed prose stays visible.
Composer image chips and transcript thumbnails share an in-App image dialog and
the existing host-scoped preview reader. No new preview protocol or filesystem
permission is added. Visible image reads share a two-reader/64-waiter bound;
hidden/off-screen readers stop starting chunks and release object URLs. The image
dialog traps/restores focus, closes on scope changes and uses sniffed raster MIME.
`ImageGallery` keeps a single dialog mounted while arrow buttons or Left/Right
keys select images in DOM order. Main/child transcripts, draft attachments and
before/after comparisons have separate scopes. Image owners retain their existing
bounded readers and object URL lifetime; selecting an off-screen attachment only
activates that image, and changing selection fences its unfinished read. Local
Markdown images join after their existing lazy reader has loaded them; a selected
image registers with its logical owner even while a replacement owner reloads
asynchronously, and selection resumes that read outside the viewport. A successful
read latches activation before replacing the observed placeholder, so a later
decode failure can still be retried from the transcript after closing the dialog.
Closing before that read completes still cancels the selection-only read. Scope/hide
changes and removal of the selected image close the dialog; focus returns to the
original trigger, including after navigation. Standalone groups use the same viewer.
Transcript entries provide event/image keys independent of turn grouping, so a
prepended page can replace a tool or Markdown image owner without clearing the selection.
Registration removals are reconciled after child layout effects complete. Arrow
navigation moves focus out of replaceable error/retry content before selection;
async retry replacement also returns focus to the persistent close control;
closing resolves the original trigger again if its DOM node was replaced.
Linked local Markdown images with preview/retry controls render their preview
and destination as siblings, so enlargement never bubbles into the
system/file/browser opener. Plain remote images and their original labels remain
inside the destination link.
Tool-use IDs deduplicate calls, including child calls. MCP tool names identify
connector groups; installed-but-unused connectors are never fabricated. Source
inventories return at most 128 entries with a truncation flag.

The host-only preview API reads 64 KiB chunks with a five-second timeout. It accepts
project-contained paths, completed managed uploads, explicitly resolved project
references, or the task's persisted references. Canonical containment is checked;
ordinary read_file boundaries and agent permissions are unchanged. Images, PDF and
video are sniffed from bytes; HTML and SVG remain plain text. Directory previews
skip symlinks. Files larger than 64 MiB fail explicitly. Desktop inline media are
limited to 16 MiB, text to 512 KiB, and full system preview copies to 32 MiB.
Object URLs are revoked on disposal and late responses are fenced by host/task.
The desktop renders PDF first-page thumbnails through macOS Quick Look (two concurrent
renders, ten-second timeout, at most 8 MiB of PNG), with full-document system preview.
No iframe or external document scripts are enabled. Quick Look uses a private 0600 local copy, at most two concurrent processes,
and removes that copy on preview close, application Quit or after one hour. SSH hosts use the same chunked
protocol; the server has no GUI dependency.

Each accepted user turn also saves a request-linked baseline before native dispatch.
At the main result or confirmed process stop/failure, the server freezes before/after
bytes and a `turn_changes` event, atomically replacing the pending baseline. A frozen
turn references only changed files. Capture has no fixed file-count,
per-file or total-byte ceiling; it retains the twelve-second collection deadline,
path containment and symlink checks. Untracked `.venv`, `venv`, `__pycache__` and
`dist` directories are excluded, but Git-tracked files there remain covered. The
server's own state directory is excluded even when nested inside a project. A project
inside the state directory explicitly fails capture instead of recording an empty
complete snapshot. Invalid UTF-8 Git paths mark the snapshot partial while preserving
other valid paths.

File contents stream in 64 KiB chunks to private, SHA-256-addressed immutable objects
under the database path with its extension replaced by `.snapshots`. Metadata
manifests and complete change summaries use the same storage. Collection, hashing,
manifest serialization, diff and restoration run outside the global database mutex;
SQLite stores only small references and a first summary page. Snapshot records and
new `turn_changes` events have a 256 KiB serialization guard. Backups and transfers
must preserve both SQLite (including its normal WAL consistency requirements) and
this sibling directory. Older servers cannot read object-backed snapshots; their
small reference records explicitly indicate unavailable data rather than an empty,
undoable snapshot.

Summary requests accept optional `offset` or a selected `path` anchor (a missing
anchor returns the first page), returning at most
64 entries and 64 KiB of serialized entries with `total_files`, `offset` and
`next_offset` when paged. Paging does not mark capture truncated, change totals or
reduce the files covered by Undo. Both the card and review workspace replace each
page rather than accumulating thousands of DOM nodes. Event payloads up to
512 KiB are delivered whole. Larger tool results arrive as a 64 KiB head preview
carrying `content_size`; the desktop offers a load-full action that streams the
complete payload back in 512 KiB chunks via `Request::EventContent`
(`encoding: text` streams displayable prose, `json` reassembles structured
values after the final chunk). Reply text rides whole up to the frame bound
because merged fragments lose per-sequence identity; other oversized kinds
degrade to a notice that keeps the same streamable payload. Poll and history
batches bill only delivered bytes and always admit at least one event, so a
single oversized stored row can never stall the cursor, and the raw row always
remains in SQLite. All presentation budgets count serialized JSON bytes, because
control characters can inflate a payload sixfold on the wire; previews and
chunks shrink until their serialized form is frame-safe. Stored rows larger than
a 2 MiB read bound preview from their byte length alone and are never read into
memory by poll or history. Chunk requests parse each payload once into a bounded
64 MiB cache and slice the cached string; offsets must be exact byte boundaries
or the request fails without poisoning the shared database lock, and a failure
after the first chunk resets the composer of the output back to its preview with
the retry affordance intact. Approval records share the same load-full output
component, and markdown `file://` targets survive URL sanitization so they reach
the path classifier while unknown schemes stay stripped.

Before accepting requests, startup archives legacy snapshot rows over 256 KiB using
SQLite incremental blob reads into private `legacy/*.json` files. Valid records up
to a 96 MiB encoded migration budget are converted to object references, preserving
historical diffs and safe Undo. Larger, malformed or unreadable records become
explicit unavailable/unknown markers; their exact originals remain archived. The
archive index, replacement and notice commit together. Startup also clears unfinished
baselines as unknown (the pre-existing restart policy), then removes only unreferenced
hash-named objects after a complete successful reference scan; raw legacy archives
and unknown files are retained. This frees reusable SQLite pages, not the database
file's physical size; no automatic VACUUM runs. Turn cards show file counts and
per-file/total added and removed lines;
selecting a file or View Changes opens a deduplicated, closeable turn tab. Historical
turn diffs read these stored bytes, not HEAD or the current filesystem. Main results
with unfinished background children are explicitly labelled and cannot be undone.
Shared-directory attribution remains temporal; other concurrent writers can appear.
Daemon restart marks unfinished snapshot collection unknown, never captures a late
filesystem state as that turn's result. Legacy turns have no invented snapshots.

Undo is a host operation for the conversation's latest turn only. It requires a
complete snapshot, no active host tasks/background work/PTYs, and byte/permission
matches against every stored after-image. Exclusive host admission prevents new
Send/Open/Approval/terminal writes during restoration; overlapping idle Agent
runtimes are closed and can be reopened normally. All restoration files are prepared
before writing targets. An owned admission guard follows the blocking restore worker,
so disconnect/cancellation cannot release admission while writes continue. Symlink
paths are refused and all files are checked before the first write and again before
each atomic replacement.
Files are restored without touching Git's index or refs. A durable unknown intent
precedes writes; only full success becomes reverted. Failure/crash stays unknown
and is never automatically retried. Completed repeated Undo requests reconcile
idempotently without writing again. On Windows, source handles remain held while
originals move to recovery and verified before-images are published without
overwriting an occupied destination. Independent external writers are not globally
locked; post-turn conflicts are rejected, and an interrupted restoration requires
manual inspection. Undo does not recreate deleted directory trees or provide a
transaction across multiple files.

## Embedded browser

Browser tabs use site favicons; a missing or failed image keeps a small link glyph
without layout changes. On macOS, finished navigation reads at most eight declared
icon URLs from the current document, then requests the first valid HTTP(S) icon
with an origin `/favicon.ico` fallback. The native image transport uses ephemeral
cookie-free and credential-free requests, accepts only supported image MIME types,
limits each response to 64 KiB, follows at most three validated redirects without
HTTPS downgrade, and applies two-second request / three-second resource deadlines.
At most four icon collections run concurrently, with an eight-second completion
deadline. A 64-entry in-memory cache contains only bounded image data, keyed by
document URL; navigation fences discard stale results. No third-party icon service
or website login credentials are used. Other platforms retain the origin fallback.

The address field includes an anchored site-information entry. Its dialog shows
the current domain/title and two entries: connection details and Cookie/website data.
Copy URL and system-browser actions remain outside this dialog. Connection status
comes from the native committed WebView's evaluated server trust and secure-content
state, never from an HTTPS string alone; unavailable trust stays unknown. It does
not claim to manage website permissions. Connection details include the committed
native certificate subject and issuer when available (macOS 12+). Overlapping
dialogs and menus retain a
decoded viewport image behind the overlay before hiding the native surface; closing
restores the live surface before releasing the image. Escape and outside click
restore keyboard focus. Site-info
uses the existing caller-checked, nonce-bound native bridge, with a 128 KiB response
limit; it grants no page IPC access or additional filesystem permissions.

Focused checks: `BrowserSiteInfo.test.tsx`, `SiteIcon.test.tsx`, `BrowserPane.test.tsx`
and native desktop tests. On macOS, `python3 scripts/test-site-icons.py` compiles a
temporary native harness and verifies the production image transport against a
local HTTP fixture (size/MIME/redirect/authentication/timeout/header boundaries).
Real site icons, native connection status and popup layout require separate UI smoke.

Overlay previews use the same caller-checked, nonce-bound snapshot bridge without
a save picker. Native JPEG output is limited to 2048 logical pixels on its longest
side and 8 MiB; the UI receives binary data, decodes it with a 1.5-second deadline,
and holds only a temporary Blob URL. The private bridge files are removed after the
request. Images are not added to browser history, downloads or workspace state.
Capture and geometry changes serialize per pane; late snapshots after close,
navigation, tab hiding or unmount are discarded. Failed captures keep the live page
and dismiss browser menu/site-information overlays rather than showing a blank page.
Overlays outside the native page bounds do not request an image or hide the page.

The browser toolbar's menu supports find, 25–300% page zoom, the system print/PDF
panel, visible-viewport PNG snapshots, native downloads, searchable visit history,
and explicitly confirmed data clearing. Native menu accelerators route through
the selected browser pane (including when the child WebView owns keyboard focus).
History is bounded to 500 entries; title callbacks and data-clear reloads cannot
recreate cleared history. Downloads retain WebKit's original request and cookies;
at most four transfers/save dialogs can be outstanding and the latest 100 records
are persisted. Finished files up to 128 MiB are offered in the native save picker;
cancel/failure/interruption are explicit and never auto-replayed. Larger files are
rejected after transfer; this is a saved-file limit, not a network transfer quota.
Clearing download records preserves user-saved files.

On macOS, `macos_browser.m` gives only incognito-constructed browser surfaces a
shared profile separate from the workbench. macOS 14+ uses a persistent named
WebKit data store; older macOS uses a shared session-only store. Existing default
store website logins are not migrated. Browser-only configurations append
`Version/<installed Safari version> Safari/605.1.15` through WebKit's
`applicationNameForUserAgent`. The default macOS WKWebView UA lacks those tokens,
which can trigger obsolete-browser detection even on a current WebKit. The version
is read from the installed `com.apple.Safari` bundle, not hardcoded or replaced with
a Chromium identity; absent or invalid metadata leaves WebKit's default unchanged.
The main workbench UA is unaffected. This changes identification, not engine capabilities.
Find/snapshot/clear use a single-use nonce
bridge backed by a private per-process request directory, bound to the exact
WebView, with bounded payloads and ten-second completion timeouts. Pages cannot
pass paths or arbitrary commands; Rust remains free of unsafe code. Snapshots
capture only the current viewport (up to 4096 × 4096 points, 64 MiB PNG), and show
a save picker only after successful native capture. None of these tools grant
remote pages the workbench IPC capability. Windows queries WebView2 for the current document and its security state. Site inspection enumerates matching cookie domains and the current origin’s storage. Clearing requires a single-use token for that surface, exact URL and recorded scope within 120 seconds. Icons use a separate cookie-free HTTP client. macOS
profile guarantees do not establish an equivalent Windows browser-data profile.
Unsupported native operations fail explicitly.

Focused checks: `BrowserTools.test.tsx`, `browserHistory.test.ts`, native desktop
tests, and separate real macOS smoke of find/zoom/PDF/PNG/POST downloads/clear.

The desktop uses Tauri's `unstable` child-WebView API to place independent native
HTTP(S) pages in workspace tabs. Main UI capabilities target only the `main`
WebView, not the whole window. Browser commands validate their caller and URLs;
remote pages cannot navigate to the App origin, URLs with credentials, or blocked
internal/active/filesystem/network-share protocols (`javascript:`, `data:`, `blob:`,
`about:` except `about:blank`, `tauri:`, `ipc:`, `file:`, `smb:`, `afp:`, `nfs:`,
`applescript:`, `ssh:`, `telnet:`, etc.). Non-blocked external application URL
schemes (such as `lark://`, `feishu://`, `wemeet://`, `zoommtg://`, `vscode://`, or
`mailto:`) triggered via top-level/subframe navigation or `window.open` record their
exact requesting frame origin (`WKNavigationAction.sourceFrame` and per-frame HTTP
redirect hops on macOS, failing closed to generic page attribution without guessing a
domain whenever frame origin cannot be verified, and never querying uncommitted child
surfaces) alongside the top-level committed page fence synchronously at navigation time,
cancel the in-WebView navigation—preserving the current page's live DOM, cookies and
OAuth/SSO callback channels—and require an explicit per-attempt user confirmation dialog
keyed to a single-use, 120-second, origin-fenced token (`browser_open_external_app` /
`browser_dismiss_external_app`, remounting fresh dialog controls with initial focus on
Cancel whenever a replacement grant arrives, at most one active prompt per tab,
transferring keyboard focus only from visible foreground browser surfaces and closing
stale prompts upon expiry or top-level navigation away including `about:blank`). On
macOS, LaunchServices (`NSWorkspace URLForApplicationToOpenURL:`) first verifies that an
external application other than Continue is installed for the scheme, surfaces its
localized display name, and binds confirmation to that exact application bundle path and
identifier (`openURLs:withApplicationAtURL:configuration:completionHandler:` with
`allowsRunningApplicationSubstitution = NO`; `scripts/test-external-app.py` exercises URL
parsing, target-app binding, self-exclusion, display-name formatting, `>8 KiB`
nonce-bridge request limits, cross-origin `<iframe>` / `window.open` source attribution
and `WKWebView` 302 redirects without launching apps). The App CSP keeps `frame-src 'none'`; no iframe is used. New-window
requests create workspace tabs; downloads use the native transfer and explicit save
flow described above. Closing a tab releases its native surface; hiding it retains up to six MRU hidden
native surfaces and hibernates hidden surfaces after two hours of inactivity
(keeping the tab open and recreating its surface at the latest URL when reselected),
while inactive panes disconnect geometry/overlay observers. The native host caps
concurrent `browser-*` child WebViews at 16 and closes all child surfaces whenever
the `main` WebView reloads or the application quits, preventing orphaned `WebContent`
processes. `Workspace` keeps visited conversation pages mounted (with memoized inert
props while unselected) so open tabs and their internal state remain intact across
inactive or unanswered conversations until explicitly closed.
Dock reopening uses the native Window handle because a multi-WebView window is
no longer a WebviewWindow. Server/Agent execution and SSH contracts are unchanged.

Browser preference lives in `continue.link-target.v1` local storage (default
`internal`). Browser URL/title metadata follows workspace persistence; pages are
created lazily when selected. Native IDs are per-mounted-pane, so first-send draft
migration does not collide with a retained draft surface. Focused tests cover link
routing, preference write failure, unsafe URL restoration and surface lifecycle.

Site-data reads enumerate only the isolated browser profile, select matching WebKit
records using their public-suffix-grouped domain names, and return domain/type
metadata without cookie values. Subdomains can share a data scope; the UI names
that scope before an explicit confirmation. The clear token expires after two
minutes and is single-use, bound to the exact surface, URL, store, records and
scope. The bridge limits reads to 4,096 records/cookies, eight selected records,
32 types, 512 selected cookies and an 8 KiB response. Navigation and store changes
reject stale operations. Clearing removes only the selected records, then explicitly
deletes matching HTTP session cookies, and refreshes the current page without
creating a new history visit. A failed or lost clear response is not replayed;
the UI requires a fresh read. Other domains and the workbench data store are
preserved. `python3 scripts/test-site-data.py` exercises this implementation against
a real ephemeral WebKit cookie store without browsing or using a user profile.

## Composer predictions

Composer predictions are optional, host-owned model requests after a successful
ordinary main turn. They predict one editable next user message from bounded
visible conversation text; they do not run the proposed task. The desktop only
queries results and never launches an Agent. New tasks with no conversation,
legacy hosts and unsupported adapters retain their existing placeholder and
welcome suggestions.

History and Events carry an optional memory-only `composer_prediction` snapshot
with `status` (`pending`, `ready`, `none`, `unsupported` or `failed`),
`source_request_id`, `source_user_seq`, `generation_id` and nullable `suggestion`.
The source is the completed main request and its durable User event sequence,
not a UI-selected model or arbitrary client transcript. The sequence is captured
at admission, so truncated history need not contain that User event. The desktop
uses a monotonic source frontier and request-start epoch to reject stale snapshots;
loading earlier history cannot replace the live snapshot. A provisional local Send
barrier survives reconnects to the same durable server identity. Valid live User
facts advance the frontier independently of the Send epoch and display gates;
only prediction publication is rejected for an old Send epoch. Earlier history
pages may reconcile a matching Send User without replacing the live frontier or
snapshot. Old connection/session/server frames remain excluded.
A matching `QueuedMessageSent` receipt supplies a separate handoff ordering fence,
not a User sequence or proof of native acceptance, execution or success. A real
prediction's `source_user_seq` must be later than that fence, even if steering
never produces its own User event. All valid same-session handoff receipts may
raise the maximum pure blocking fence, but only matching request identities can
resolve an unknown Send; unrelated receipts, queue disappearance or an arbitrary
source sequence never do so. New Sends preserve prior User and handoff ordering
facts independently of the current provisional attempt. Unknown attempts use a
flat correlation budget of 128 pending identities, checked individually against
matching User/handoff evidence rather than a nested or small fixed chain. An
authoritative queue cancellation or take may retire its captured matching unknown
identity and token; it never erases durable ordering facts, regresses the live
frontier or clears a later token. Correlation overflow retains the default prompt
without guessing resolution and does not block ordinary Send.

Decoded Send attempts reserve one of at most 2,048 in-flight guards before waiting
on lifecycle or file-admission gates. Keys combine database identity with a
32-byte SHA-256 request-ID hash; the guard retains the database identity and travels
through `Submission` into actor/Control ownership. Sender timeout does not release
a guard still owned by a queued Control or another known continuation.
The typed `send_not_admitted` error is reserved for terminal pre-admission rejection
of this attempt: no durable admission callback ran, its continuation cannot later
admit, and it is the sole currently known attempt for that identity. The same
guard-state lock is held through one successful SQLite snapshot proving absence
from the global `requests` ledger and every `message_queue` state, including
tombstones. This does not exclude future new requests or unread transport bytes.
A same-ID older known continuation, capacity exhaustion, lock/read failure or
point-in-time absence after a timeout cannot establish typed rejection.
Only this code may retire this captured, still-provisional prediction attempt with
matching host/project/session/server, request ID and Send token. Generic
`request_failed`, `admission_unknown`, transport failure and bare invoke errors
preserve uncertainty; none authorizes automatic replay or clears another attempt.
Observed User/handoff facts remain independent of this rejection.

At the Send call site only, terminal App Provider turn-configuration errors and
native model/effort resolver errors use this same Guard and ledger proof before
becoming `send_not_admitted`; SendQueued also uses this Send call site and retains
that Guard. A cached desktop selection is still checked against the latest supplied
Provider catalog, and a removed model is rejected before durable queue admission.
The Provider-store lock is released before the Guard and ledger proof runs. The
native resolver discovers metadata without submitting a prompt or creating a
native thread. Shared validation rules and other call sites are unchanged; the
error text alone never establishes non-admission,
and an older same-ID continuation or durable identity still preserves generic /
unknown errors. The desktop returns false and retains the pending request identity
and draft on failure; typed rejection retires only its captured prediction token.
An explicit retry with identical text and launch parameters reuses the request ID.
Selecting a different valid model creates a new ID on the next explicit Send;
Accepted plus matching User/completed evidence permits that turn's later prediction
only when no earlier unknown Send remains unresolved. No failure auto-replays input.

The desktop sends no separate prediction request, including to older hosts whose
Hello capability is true. Missing snapshots retain the default composer. Cache
projection is nonblocking: contention or unavailable optional state omits the
field without failing ordinary reads. Real transport failures retain the existing
broken-connection behavior. The legacy read-only `composer_prediction` request
remains compatible but never schedules inference. Results are bounded in-memory
state, not user events or persisted drafts; reconnect and daemon restart do not
replay generation. A new turn invalidates the previous result.

An ordinary same-configuration Send invalidates/cancels the old prediction and
joins its observer, but does not await the isolated helper's child reap before
starting or continuing the main turn. FIFO drain and explicit queued dispatch
likewise do not wait on optional prediction cleanup. The detached owner retains
its child, execution permits and registered inventory until cleanup is confirmed;
observer cancellation does not release capacity or prove resources stopped.
Unconfirmed auxiliary cleanup may suppress optional generation, never become a
prediction-only post-Accepted failure of ordinary input. First-turn title work
remains independent and is not cancelled or awaited by ordinary Send. This does
not relax native Close, configuration replacement or daemon drain: those paths
still require their native and auxiliary cleanup confirmations, and unconfirmed
resources remain accounted for rather than reported Closed.

Each enabled adapter must provide isolated, zero-tool inference with the source
turn's effective model and Provider. An explicitly selected effort is forwarded;
when effort was not selected, the isolated request uses the CLI default without
claiming to capture an unreported native effort setting. Codex reuses the supervised
ephemeral structured-request path used for titles. All Claude modes, including
App Provider snapshots, retain the default prompt: `--safe-mode` and user-level
`disableAllHooks` cannot disable managed Hooks, so zero tools alone does not prove
isolation. No Claude prediction helper is probed or started; normal task/title/
side-chat behavior and managed policy remain unchanged. Traex and OpenCode also
report unsupported; a future adapter must verify its installed
CLI's safe one-shot capability before enabling predictions. Do not create a
persistent auxiliary conversation or fall back to the main Agent loop merely to
supply a prediction. Missing isolation or changed native Provider identity fails
closed without changing the main task.

Generation treats the transcript as data and excludes hidden reasoning, tool
output and attachment contents. It makes no additional workspace reads. One
successful source turn gets at most one generation attempt, with bounded input,
output, concurrency and a deadline; empty or invalid predictions never become
user input. Optional failures are diagnosed without transcript or credential
contents and do not add ordinary conversation notices.

The shared Composer renders a non-editable, weak-grey multiline prediction only
when the actual draft is empty and normal input is available. It is not the
textarea value and does not enable Send. Unmodified Tab inserts it as a draft;
Enter or the Send button remains a separate action. IME composition, completion
menus, Shift+Tab, non-empty drafts, references, attachments, approvals and offline
states retain their existing behavior. Escape dismisses the current prediction;
acceptance and context changes cannot revive an old result. In the textarea branch,
`aria-describedby` explicitly references the full ghost body and the Tab hint with
per-Composer unique IDs. The body retains `aria-hidden` to avoid a separate browse
stop; no live announcement or value/Send-state change is introduced. Acceptance,
Escape and blocked display gates remove the description along with the ghost.
Computed accessible-description DOM checks are separate from real macOS VoiceOver
acceptance; VoiceOver behavior has not been verified for this change.

## Native session titles

Claude Code 2.1.302 is the tested CLI compatibility baseline. Earlier releases
have not been validated; this is not a claim about when individual flags were
introduced. Platform injection requires native `--append-system-prompt` support,
and unsupported optional title controls degrade to a notice rather than fail a task.

New conversations initially use the prompt prefix. After their first successful
ordinary turn, the execution host requests a friendly title using the request and
visible first-turn reply. Titles are saved in host metadata and appear through the
existing session/list polling on local and SSH hosts. Hidden reasoning is not
collected. Generation runs once per session lifetime: the request is recorded in
persisted session state, so restarts, crash recovery and reopens never re-request
it. Sessions whose first requestable turn never completed (legacy rows written
before the marker existed, or a crash before the first completion) self-heal by
generating on their next completed turn. Upgrade backfill inspects rows written
before the marker: a saved title that already differs from the stored
first-prompt prefix without being a manual rename was earned by an earlier AI
title and is marked requested, while rows still showing the prefix — including
sessions that were only opened and never messaged — keep their chance. An
imported or generated AI title likewise consumes the marker at write time.

Claude uses `generate_session_title` with `persist: true`; its bounded description
contains up to 2,048 request characters and 4,096 characters of recent visible
reply, including result-only responses. The CLI persists its AI title. Traex uses
`thread/name/generate` on the existing native history and correlates the resulting
`thread/name/generated` notification with its request and thread IDs. The suggestion
is saved as generated Work metadata, without a native manual rename.
Failed Claude turns discard their naming context before another request starts.

Codex has no equivalent generation RPC in CLI 0.162.0. A separately supervised
app-server creates an ephemeral structured turn with the same selected model,
reasoning effort and Provider, using the bounded request/reply context above. CLI
mode pins the first turn's native Provider identity and definition, including the
built-in `openai` Provider's top-level `openai_base_url`: a later active selection
cannot redirect the title request, and an endpoint/auth configuration change declines
naming instead of forwarding the transcript to the changed service.
It disables legacy `notify`, inherited stable environment/sleep tools,
environment access, built-in/extension tools, skills, hooks and every effective
MCP server, and verifies read-only or preserved custom permissions before sending.
Titles and predictions share at most two execution permits. Predictions only
try to acquire execution capacity and never queue. Titles have a wait bounded to
150 seconds and a capacity of eight jobs total, including waiting, executing and
cleanup. FIFO is provided by the existing Tokio Semaphore for titles whose
acquisition future has actually been polled into its wait queue, not by spawn or
registration order; those waiters precede later prediction acquisitions. Queue
overflow or timeout explicitly fails the once-only attempt rather than retrying.
Execution retains a 30-second deadline, 256-KiB frames, 1-MiB total output,
4,096 messages and an 8-KiB structured reply limit.

A private owner is synchronously registered before its observer handle is
returned and exclusively owns the child and permits. Caller timeout, observer
abort or handle Drop requests cancellation only; it cannot abort the owner or
its cleanup epilogue. Completion, error, cancellation and inference timeout all
terminate the owned group and wait for the direct child before releasing permits
or publishing completion. Closing/replacing the owning session or confirming a
manual native name requests the same cancellation. Group signals (including
ESRCH) and direct-child reap are distinct evidence, not proof that arbitrary
grandchildren or detached processes stopped. Cleanup errors remain explicit;
retrying a group signal must never reuse a PID after its direct child was reaped.
If signal cleanup remains unconfirmed at that point, retain the uncertainty and
owner accounting rather than signal a possibly recycled PID. Bounded observation
may return unconfirmed, but must not release permits, remove the owner inventory
or report resources Closed before cleanup is confirmed.
Generated titles remain Work metadata. This adds an optional model
request using the selected Agent's existing service; no separate Provider is needed.

None of these paths adds a turn to the visible conversation or blocks subsequent
input on the title response. Rejected, failed or invalid title requests retain
the prefix and report a notice, and are never retried within the same session:
a request that never reaches the Agent (write failure or crash) also consumes
the chance, silently.
Persisted manual names suppress generation without implicitly renaming the native
session; the once marker now survives respawn instead of being inferred from a
resumed process.
Responses are bound to the native identity, and generated names cannot overwrite
a manual name. Opening a session, discovery, slash commands, failed turns and
child results do not trigger generation.

All native title imports redact known Work Provider credentials, including raw
native records written before the generation callback. Before admitting native
output, the host stores only an identity-bound SHA-256 credential fingerprint and
byte length in a private title-guard table; no plaintext credential or raw title is
stored there. The guards survive closing/reopening and daemon restart, even for
volatile Provider snapshots. Imports examine at most 64 matching fingerprints
against the bounded title; excessive guards decline the optional import.

Focused checks: the server `agents::` unit tests and final-binary `titles_e2e`
tests cover context bounds, correlation, manual-name precedence, failures,
failed-turn context reset, Provider drift, effort forwarding, permit release,
native refresh redaction, reconnect and resume without extra visible turns, the
persisted request-once marker across restart, and legacy self-heal.
`scripts/smoke-codex-providers.py`, `scripts/smoke-traex-providers.py` and
`scripts/smoke-claude-queue.py` separately exercise installed CLIs with disposable
localhost model fixtures. These validate native protocol behavior, not live-model
title quality, native UI behavior or deployment to a configured SSH host.

Claude's `session_title_changed` reports an explicit native session name (not an AI title).
It updates the saved custom name without creating a turn, including a native-side
rename after an earlier Latte rename.
Manual Rename uses the running session's native `rename_session` control request
and commits the displayed title only after acknowledgement. Rejection preserves
the old title; timeout stays unconfirmed and does not replay the request. Closed
sessions use the official SDK's append-only `custom-title` metadata format and
read back the result; no Agent is launched and no user prompt is sent. Before a
native session exists, the requested title is passed with `--name` at creation.

Native metadata reads use the same host shell environment as execution, validate
the exact native UUID, reject escaping/symlink session files, and read bounded
incremental pages of at most 4 MiB per file. The 256-entry metadata index keeps
only titles, offsets and a partial record of at most 64 KiB, not transcript text;
it resets on file replacement or truncation. Reads continue until the current end
before applying a title, so metadata in the middle is not lost or replaced with
an older name during catch-up. Offline renames verify a bounded 64 KiB tail.
Each refresh processes at most 16 files. Custom names take priority over AI titles.
Metadata reads refresh closed sessions and unnamed live sessions, allowing
AI titles to appear without closing an Agent. Named live sessions follow native
events so stale transcript flushes cannot overwrite a rename.
File reads are debounced per session/native identity for two seconds across
all clients, with at most 2,048 entries. Repeated polls reuse the current database
projection. External native renames appear at the next eligible metadata read;
read results apply only if the native identity, title and custom-title state still
match the original snapshot; named live actors remain protected from file reads.
These semantics are shared by local and SSH hosts. Unsupported native live rename
returns an error instead of silently renaming only the Latte record.

The unified change page uses an additive `git_commits` metadata read (50 first-parent
commits per page). The returned head SHA pins subsequent offset pages; no fetch or
Git mutation occurs. `GitReviewScope::Commit` compares a selected full commit SHA
with its first parent, or the empty tree for a root commit. File reads use the
resolved base/head from the summary, the same literal project path boundary and
external-diff/textconv restrictions as branch review. Local and SSH use the same
handler; older remote servers report unsupported history and need an update.
Focused checks: `git_review::tests` and the final-binary
`git_review_wire_preserves_scope_and_branch_snapshot_after_reconnect` test.

## Agent questions

`AskUserQuestion` is translated inside the Claude adapter into generic `question`
events, independently of tool approvals. It requires user input even in
`bypassPermissions`: [native SDK user input](https://code.claude.com/docs/en/agent-sdk/user-input).
The additive `answer_question` request submits selected option indices and optional
free text, or null for an explicit skip. Answers are checked against the active
session's single-use question ID before consumption; invalid or cross-session
responses do not stop execution or consume the question. Original native questions
are retained only in the actor; the adapter returns them with the answers mapping
through `updatedInput`. Persisted question/resolution events are redacted, do not
create a user turn and are not automatically replayed after a transport failure.
Questions and approvals share the existing 32-interaction and process time bounds.
Old servers cannot accept structured answers; the client offers an explicit update
message and optional skip, never an empty approval. Focused final-binary check:
`user_questions_are_not_permissions_and_answers_are_bound_single_use_and_persisted`.

## Persistent message queue

`send_queued` is an explicit additive alternative to `send`; an idle session starts
immediately, a busy session saves the prompt in the host's SQLite FIFO. The desktop
uses this API and the same native provider injection for local and SSH hosts.
Foreground readiness is separate from safe process reconfiguration. Once the main
turn completes, same-config messages start immediately and existing FIFO messages
can drain while native children/background tasks stay alive in the same process.
Pending approvals, interrupts and unconfirmed inputs still block new foreground
turns. A model/Provider/permission/effort change that requires replacing a busy
background process fails explicitly instead of silently queueing new input or
terminating background work. A previously queued incompatible configuration pauses
the queue with its reason; user resumption remains explicit.
`message_queued` acknowledges durable admission, not execution; the user event and
request record are written only when the actor starts that turn. Starting a queued
turn and retiring its pending row share a transaction. Original admission identities
and cancellation tombstones prevent lost responses from re-enqueuing messages,
including after editing. Transport reconnect never re-sends a prompt.

Queue listing, revision-checked editing, removal, clearing and explicit resumption
share the host protocol. Drag/keyboard reordering compares the complete pending
request ID order and atomically persists its replacement. Editing into the
composer is disabled during send confirmation; an already pending take blocks
submission only for its owning draft until it settles, including across navigation.
While a submission is pending the composer textarea remounts on both conceal
transitions: a fresh DOM node carries no IME composition state, so an input
engine cannot replay the submitted text into the re-enabled field after the
draft was cleared, and events on the detached node cannot reach the store.
When the submission settles and nothing else took focus, the input refocuses.
Stale, missing or duplicate
IDs fail without mutation; a repeated identical order is idempotent. Dispatch always
uses this saved order. The session actor serializes reorder/edits/cancellation against
execution. Capacity is 16 pending messages / 512 KiB serialized content per session,
with the existing 128 KiB per-prompt limit. Queue records contain prompts and launch
option metadata, never Provider snapshots or credentials. A pending queue has one
Provider identity; each item retains its model, effort and permission choices.
Native launch configurations stay in bounded actor memory. Resumption must supply
that original Provider identity again; changed credentials/settings fail explicitly.

Normal completion drains the saved order even after the initiating client disconnects. Stop,
close, failure and daemon restart retain the remaining queue in a paused state.
Restart never replays the interrupted active request. After checking the current
conversation, the user can resume the pending messages with fresh native configuration,
or edit/remove them. Pending active queues veto idle shutdown; paused queues remain
safe to close. Closing/clearing the queue does not stop the current turn.

Focused validation: final-binary `message_queue_` tests cover FIFO, multi-client
reconnect, reordering/restart persistence, edits/removal, request identity, stop/restart, bounded admission, session
isolation, and credential-free persistence/configuration fencing. Native fixture
smoke evidence is separate from real-model behavior.

The queued-row send arrow uses `dispatch_queued_message` with `interrupt: false`.
While a native turn is running, the server writes the selected prompt to that same
Claude stream immediately, or uses Traex `turn/steer` with the active native
`expectedTurnId`; it never sends an interrupt or waits for the host queue head.
The row shows a pending indicator during its request and a local delivery/error
result, including startup/configuration failures, without replaying the action.
A persisted `queued_message_sent` receipt carries the original text and request
ID, distinct from the `user` execution-start event. The desktop immediately displays
it with the shared user-message bubble, original send time, copy and attachment controls.
For legacy histories with a later execution event, it correlates by session/request
ID and text, keeping one visible bubble at delivery time. A history page without
the receipt still displays the execution event normally. Handoffs never end an in-flight tool or disappear
inside a completed turn's folded process. Legacy prose receipts remain readable;
the UI does not infer request identity from their text. Native
completion consumes inputs by their native UUID attribution (`user_message_uuids`,
or `user_message_uuid`), with replay acknowledgements as compatibility evidence.
One result can settle several inputs folded into the same turn. Handoffs do not
create synthetic execution-start events or trigger another turn when a result arrives;
only native output starts a native follow-up. Unconfirmed inputs remain held without
replay and block host-held messages until native confirmation or explicit stop/close.
Outstanding native inputs
share the 16-message/512-KiB admission budget. Streamed handoffs cannot provide a
safe independent filesystem boundary, so overlapping turn snapshots cannot be undone.

Traex steering stays inside the current native turn while waiting for a model,
thinking, replying or awaiting approval. Its RPC acknowledgement must match the
expected turn; processing is retired only after that same turn completes
successfully (including completion before the RPC acknowledgement). Interrupt,
failure or transport loss retain uncertainty rather than infer execution. An
explicit native RPC rejection returns just that input to the host queue with a
new revision and pauses automatic drain; the current task and approval remain
intact. A missing native turn ID fails clearly and retains the queued message.
The wire protocol is unchanged; execution hosts need the updated Server.

Active native turns retain their 24-hour execution limit. Each handed-off input has
an independent 24-hour confirmation deadline measured from its delivery, including
after its original turn completes. New inputs do not extend older confirmation
deadlines or the active turn limit. A confirmation timeout identifies unconfirmed
delivery, preserves its receipt and pauses the queue without replay, instead of
reporting that an already completed turn exceeded its execution limit.

Reproduce the real CLI queue contract without a model service or login:
`python3 scripts/smoke-claude-queue.py --binary target/debug/latte-continue-server --claude ~/.local/bin/claude --output target/real-queue.json`.
The local fixture provides only Anthropic API responses. The installed CLI must
accept `--replay-user-messages` and generate its own replay/UUID receipts; the
script captures those fields, checks two delivered inputs settle together with
one native result and no duplicate execution-start event, verifies one native
title request persists AI metadata without adding a turn, and closes its isolated
Server. CLI version, binary/source hashes and the observed UUID fields are saved
separately from Python-CLI E2E evidence. This smoke is optional and outside CI.

The extra menu's “停止当前并发送” explicitly requests `interrupt: true`. With no
unconsumed native backlog that would auto-start another turn after `interrupt`
(including Codex/Traex `turn/steer` and Claude once all forwarded inputs are
replayed into the active turn), Stop and “停止当前并发送” interrupt in place
while keeping the native process open, and wait for the native result and
interrupt acknowledgement before starting the selected message. Only when
unconsumed native backlog could still start after `interrupt` (for example,
unreplayed Claude stdin messages or undelivered OpenCode steering) does
stopping reset that process and mark those inputs uncertain; they are never
replayed automatically. The selected host-held item then starts in the saved
session. Stop, close, failure and restart also quarantine unconfirmed native
inputs and preserve their original prompt receipts. Remaining host-held
messages retain their order and the queue's original paused/running choice.

Editing uses revision-bound `take_queued_message`: atomically retire the pending
item and return its exact content. A repeated take reconciles a lost response.
The client merges it into the session draft, preserving existing text and attached
references, and focuses the composer. Submitting uses a new request ID and appends
to the host queue. No in-place edit or automatic resend occurs.

Sidebar project ordering is an App-only preference (`continue.project-order.v1`),
keyed by the host/project pair rather than names or paths. Mixed-host ordering
survives project catalog refresh and restart; new projects append, and temporarily
absent hosts retain their saved slots. Pointer-based dragging shows a floating
project and insertion line, scrolls at the navigation edges, and moves the entire
project group without changing its expanded state or selected conversation.
Escape, pointer cancellation, window blur and dropping outside the project list
cancel the gesture. Option+Up/Down provides keyboard ordering. Only held primary
mouse movement beyond the threshold starts a drag; accessibility clicks and
ordinary hover must not become a drag or suppress project expansion. No Server
mutation or Agent request is used to save this display order.

Pinned conversations share the pointer/keyboard reorder implementation with projects.
Their independent App preference (`continue.pinned-order.v1`) uses host/session
identity, retaining absent entries and appending newly discovered pins after an
explicit order exists. Live timestamps, status and title refreshes do not override
this order. Reordering never sends a host request, opens a conversation or changes
project/recent ordering. Unpinning a dragged source or collapsing its section
cancels the gesture. Focused checks: SidebarReorder.test.tsx, pinnedOrder.test.ts
and the pinned-order persistence case in useWorkbench.test.tsx.

Queue dispatch failures are checked after each activation, before considering the
next item; auto-drain reads the current session status. A delayed immediate-send
confirmation pauses the queue without classifying the native process as failed or
killing it. Later interrupt acknowledgements cannot release the selected pending
message without an explicit resume. A drag uses the latest visible queue order;
removed source/target rows cancel the drop, and the Server still checks full CAS.
Previously acknowledged requests produce an informational receipt on explicit
reconciliation. Taken-for-edit and cancelled requests retain distinct explanations.
The edit/clear queue protocol requests remain for existing clients and host tests;
the desktop exposes take-to-edit and per-item deletion only.

## Traex integration

New tasks can select Claude Code or Traex above the composer. A saved task keeps
its Agent; model, effort and permission preferences are isolated per host/Agent.
The Server discovers both CLIs independently through the host shell environment.
`CONTINUE_TRAEX` overrides the executable; otherwise discovery checks
`~/.local/bin/traex` and PATH. Install on the selected execution host; native CLI
configuration additionally needs its own service login. App Providers supply their
own authentication.
Local and SSH requests use the same selected-adapter path.

Traex uses a dedicated `app-server --stdio` child, never the shared CLI daemon.
The adapter owns JSON-RPC initialize, thread start/resume, turn start/interrupt,
streamed assistant text, shell/file/MCP tool records, single-use approvals,
structured user questions, and live title changes. Approval responses use
`accept`/`decline`, without session approval caches or policy amendments. Unknown
server requests return explicit unsupported errors. EOF or a successful process
exit cannot complete a turn. Native thread/turn identities fence unrelated or
stale notifications; hidden reasoning text is not stored.
Native Agent stdout is read as complete UTF-8 lines without an application-imposed
per-record length limit. Claude can return many tool results in one message, and
Traex `thread/resume` can return persisted turns in one control response. The
runtime retains partial records across cancelled read futures and continues to
supervise cancellation, EOF, malformed messages and deadlines. Restored turns are
control metadata, not new public events or replayed prompts. Public protocol paging
and metadata-only probe limits are independent and unchanged.
Unterminated or extremely large native records can still exhaust host memory
before decoding. The absence of a per-record cap is an explicit product constraint;
public paging is not an ingestion memory bound. Bounded-memory streaming or an
isolated decoder remains separate work.
Completion-only assistant items share the bounded per-turn text deduplication set.
A completion that precedes both forms of start evidence is buffered (at most 32
turn IDs) and applied only after the start response/notification confirms its ID.
An interrupt RPC error is obsolete only after that exact turn has explicitly
completed; active-turn failures still surface, without rewriting a stopped turn.

Command items completed with native `backgrounded` status only end the foreground
wait. They emit an explicit pending-result notice with the process identity and
partial output, leaving the original tool unconfirmed rather than reporting a
successful command. Background commands remain bounded (512 items) across turns
and fence process reconfiguration, idle close and undo. A later identity-bound
terminal item, or a native polling item with the same process ID and an explicit
exit code, releases the work; declining a poll does not imply process exit.
Late original-item results must match the observed native thread, turn and item,
including after the main turn settles. Stop, EOF and missing exit evidence never
synthesize command success. The existing notice/tool-result protocol is unchanged.
Queue admission/draining distinguishes starting another turn in the same process
from replacing it. Traex can continue polling background commands with the same
configuration; configuration changes still fail without interrupting that work.

An empty Traex thread has no durable rollout until a turn is admitted. Its ID
stays in the actor until native turn admission, so closing/reconfiguring an empty
task starts another prompt-free thread rather than resuming a nonexistent file.
After admission, native identity persists; failed resumes never create a replacement
thread or replay a prompt. Completed sessions can close/reopen and continue.

Model metadata comes from bounded, prompt-free `model/list` probes of the installed
CLI, with native IDs, display names, default and per-model reasoning efforts.
Models reporting native backend variants expose a Standard / Max submenu, separate
from Effort, with catalog-reported context windows. The selected Max backend key is
stored through the existing model/request/queue identity; the host resolves it from
the current catalog to the base model and explicit `model_backend_variant` for thread
start/resume and `modelBackendVariant` for each turn. Standard explicitly resets Max;
CLI defaults resolve the current native mode rather than inheriting a saved Max mode.
Variant-specific reasoning lists take precedence. An optional `model_variants` map
extends model responses; older catalogs retain the direct model menu. App Provider
models do not synthesize native modes. Remote Servers need the updated adapter.
There are no hardcoded Traex models or inherited Claude effort levels. Probes have
a 12-second deadline, 1 MiB total output, 256 models, five pages and 128 messages,
share the host's two-probe limit, and reap their process groups. Permission discovery
reads the installed CLI help. Explicit `default` maps to on-request/workspace-write
with the user as reviewer; `bypass_permissions` maps to never/danger-full-access.
An omitted mode leaves native policy resolution intact; `auto` is not exposed.

Traex supports App-owned Anthropic Messages, OpenAI Chat Completions and OpenAI
Responses providers using native wire APIs. Provider metadata is injected through
process-local CLI config overrides; the credential uses a dedicated child environment
variable, never argv, JSON-RPC or user config. No-auth sends no authentication header.
Bare Anthropic origins gain `/v1`; explicit API prefixes are retained. Bound model
catalogs use App metadata only and expose no reasoning overrides without native
capability evidence. CLI-backed sessions resolve the current native provider through
`config/read`; thread start/resume and each turn explicitly select that provider,
so removing a binding cannot retain the preceding App provider from a rollout.
See `docs/providers.md` and `scripts/smoke-traex-providers.py` for native protocol checks.

Native slash-command discovery, offline native title edits and child transcript
reads are not implemented and fail explicitly. Running-turn input uses native
`turn/steer`; an unsupported/rejected request never falls back to interrupting.
Ordinary durable FIFO queueing and explicit stop-and-send use the shared runtime.
Native child activity fences reconfiguration; it is not inferred to be finished
when the main turn completes. No dependencies or send-request fields are added.

Focused checks: `cargo test -p continue-server --bin latte-continue-server --locked traex`
and `cargo test -p continue-server --test e2e_traex --locked traex_ -- --test-threads=1`.
The deterministic CLI fixture runs no model and requires no login.
`python3 scripts/smoke-traex.py` validates a real installed CLI's metadata and
prompt-free open in an isolated Server/project. Add `--live` for two small model
turns and close/resume verification; this uses the CLI account's model service.
`--model <native-id>` checks explicit selection, and `--live-tools` verifies a
real file write in the disposable project.
Native UI and actual SSH execution remain separate acceptance evidence.

## Skill management

The main sidebar’s Skills entry below New task reads the selected local/SSH host without starting an Agent.
`skills`, `skill_detail`, `set_skill_state` and `install_skill` are additive host
requests. Hello advertises `skill_management`; an absent/false flag keeps the client
from sending these requests and shows an upgrade instruction. Older remote Servers
must be updated before using the page.
Management is global to the selected host: only platform and system skills are
listed. Project selection never affects this page. Legacy non-null `project_id`
arguments and project-scope installs fail explicitly before project resolution;
the fields remain in the wire schema for compatibility. Project skill directories
are never scanned or modified by management. Native Agent project skill discovery
and conversation skill references remain independent of this global inventory.
The desktop keeps host identities separate and discards late responses.
The host menu has its own minimum width. Capability checks avoid unsupported wire
requests on legacy Servers; import stays disabled until inventory loads.
Reconnecting the selected host reloads inventory.
Details offer Install for uninstalled skills and a disabled Installed status for
enabled/disabled installations, alongside the enable switch, uninstall and copy
actions. The toolbar's single Add dropdown offers Create skill and Import skill;
its menu uses the shared action-menu styles and restores trigger focus on Escape
or import cancellation. The Create skill action opens a new unsaved task on the selected host with
a removable **Skill Creator** preset. It preserves existing unsent text and does
not send, create a persisted session, or start an Agent. On explicit submission,
the App-provided authoring instructions accompany the user request and direct the
Agent to the host-global `~/.agents/skills` directory. This is an authoring task,
independent of project-level skill management. If the chosen host has no project, the unsaved task stays on that host and offers an explicit working-directory action; adding/selecting a directory does not send a message. Copy preserves the complete SKILL.md, including its frontmatter, so the
result remains a reusable skill; the rendered preview and injected prompt contain
only the Markdown body. The detail description is associated with the dialog for
assistive technology. There is no skill trial or trial-project selection.

Platform skills ship in `skills/`, are embedded in the standalone Server, and are
enabled by default. Corrupt, oversized or symlinked preferences skip platform
injection without blocking Agent startup or command discovery. Inventory still
shows native skills and a diagnostic with the preferences path; the damaged file
is preserved rather than silently reset.
The initial `continue-context` skill explains host paths and attached references.
Enabled platform content is passed only to Work's Claude child through
`--append-system-prompt`, and to Traex thread start/resume through the native
`developerInstructions` field, appended to the native configured developer instructions.
Only the Markdown body is injected. With platform skills enabled Traex reads its
native configuration before opening/resuming a thread, including when an App
Provider is selected. This adds a metadata round trip; if the configuration request
fails, native session opening fails explicitly. Missing or malformed native
instruction fields omit the override with a diagnostic, preserving CLI defaults;
explicit null means no configured instructions. No native configuration or global
skill directory is written.

The checked CLI is Traex 0.210.1-alpha.3. Reproduce its schema and metadata-only
sentinel check with `make smoke-traex-skill-contract` (`TRAEX` selects the
installed executable, `TRAEX_CONTRACT_OUTPUT` selects the JSON report). It creates no
thread and sends no model prompt. The sanitized, version-bound sample under
`docs/evidence/traex-skill-contract-0.210.1-alpha.3.json` records the executable/schema
hashes and observed metadata contract; it is historical evidence, not a claim about
another installed CLI. The manually dispatched **Traex skill contract** GitHub
workflow accepts an explicit trusted Linux executable HTTPS URL, SHA256 and exact
version, checks all three, and retains its fresh report as an artifact. This is
separate from the mandatory fixture E2E and needs no model/account credentials. The smoke uses production initialize parameters (no experimental capability) and supplies a disposable `cwd` to `config/read`; the report records both parameter shapes.
The deterministic fixture asserts preservation on both start and resume and tests that disabling platform skills removes the override.
Host preferences are atomically saved in the private state directory's `skills.json`.
Changes apply to new Agent sessions; running processes and native conversation
history may retain previously loaded instructions. No session is stopped or replayed.

System roots include the shell-resolved `CLAUDE_CONFIG_DIR/skills` (otherwise
`~/.claude/skills`), `~/.agents/skills`, `~/.codex/skills` and its `.system` subfolder,
`~/.trae/skills`, and `~/.traex/skills`. Project roots, installed plugin caches
and ancestor projects are outside this inventory. System roots are trusted
user-owned configuration: native root symlinks may resolve outside HOME.
Import resolves aliases of the trusted HOME
base first, then refuses symlinks inside its destination. Conflicting installations
and invalid names are reported with names/paths. Showing a skill does not assert that every Agent supports that root;
native discovery and eligibility remain Agent-specific.

Native enable/disable moves the complete top-level directory or symlink between
`skills` and its sibling `skills.continue-disabled`; uninstall moves it to the
sibling `skills.continue-uninstalled`, retaining a recoverable copy. Codex `.system`
archives live outside `skills`, in `.codex/skills-system.continue-*` (legacy `.latte-work-*` archives remain readable on upgrade).
The UI confirms the host/path and effect on other Agent launches using that root.
The server never recursively deletes native skills, follows the top-level skill
link for mutation, or overwrites a conflicting destination. Relative links that
would break after moving are rejected. Reinstall restores the archived directory;
external removal or conflicting state copies require explicit reconciliation.
State updates compare the displayed prior state; stale actions cannot restore a
newly uninstalled skill. Identical acknowledged target states reconcile safely.

Add imports a complete directory already on the chosen host into that host's global
`~/.agents/skills`, preserving resources and source files. Imports are staged, reject
nested symlinks/special files, and allow 512 entries, 16 MiB total and eight child
directory levels below the skill root (at most nine components in a relative file
path). No download, shell expansion, package manager or skill body is executed.
The Add dialog accepts a local `SKILL.md`, folder selection or an HTML5 file/folder
drop, previews the complete file list and an editable installation name, and waits
for explicit Install. It never interprets a local selection as an SSH-host path.
Directory entry readers are drained across batches with bounded count/depth; files
are limited before content reads. Regular file contents are transferred through the
existing 64-KiB attachment protocol directly to the selected host. Uploads do not
preserve original Unix executable metadata; native host-path imports retain their
existing file-mode behavior. Completed staging follows the existing attachment
cache policy and quota; incomplete uploads are aborted on cancellation/error. Completed attachments may be referenced by saved prompts and are not deleted by skill scratch cleanup.
The additive `import_skill_files` request accepts only completed upload paths from
this host's private store, rejects traversal/duplicates/symlinks/special files and
path conflicts, then stages and installs atomically through the same skill worker.
Both files and directories count toward 512 entries; depth, 16-MiB aggregate,
64-KiB metadata and deadline limits apply. Import scratch directories carry a marker and a held file lock. Each staging allocation recovers at most eight marked, unlocked leftovers while scanning at most 512 parent entries, with bounded depth/count and cancellation checks. Active imports, symlink roots, unmarked legacy directories and completed attachments are preserved. The marker remains until payload cleanup succeeds. Existing installations are never replaced.
Hello advertises `skill_file_import` separately; absent/false keeps the client from
uploading and explains that this host needs a Server update. The existing global
inventory and native path-install request remain compatible with older clients.

Inventory reads at most 512 entries per directory, returns at most 512 skills and
half a wire frame of metadata. Copy-conflict and scan diagnostics have independent
16-message wire budgets (15 examples plus an omitted-count summary), so one class
cannot hide the other; each message is bounded to 1024 characters. Inventory bounds
SKILL.md to 64 KiB and scanning to three seconds between filesystem operations. A dedicated one-slot skill worker is
independent of Agent probe capacity; provider model reads use the metadata lane.
Requests have a 15-second response deadline. Cancellation and deadline checks run
between filesystem steps, copy chunks and before committing a move/import. A
blocking OS syscall cannot be forcibly cancelled: the worker retains its slot
until it exits, preventing abandoned threads from accumulating, while Agent probes
remain available. A timeout is unconfirmed, never auto-replayed; refresh reconciles
the actual installation state.

Focused checks: `skills::`, `skill_worker::`, `skill_admission_tests::` and
`platform_skills_` server unit tests; `skill_` final-binary tests cover inventory,
import, damaged preferences and Traex start/resume preservation. UI regressions
live in `SkillsSettings.test.tsx` and `Modal.test.tsx`. Page presentation, host
request/mutation lifecycle, and operation dialogs are separated into
`SkillsSettings`, `useSkills`, and `SkillOperationDialogs`. Catalog, detail and
operation errors have distinct state. The shared Modal falls back to a surviving
parent dialog or the trigger's nearest live region when the trigger disappears.
CLI fixtures, browser layout, native UI and actual SSH execution are separate evidence scopes.

## Codex integration

New tasks offer Codex alongside Claude Code and Traex. Discovery uses the host's
shell environment and PATH; `CONTINUE_CODEX` overrides its executable. Install
and authenticate Codex on each execution host, or select an App Responses Provider.
No account credentials are copied from the desktop to another host. Local and SSH
requests share the existing protocol, actor, durable queue and request ledger.

The shared app-server adapter launches a dedicated `codex app-server --stdio` child.
It handles prompt-free open, thread resume, streamed text, shell/file/MCP tool
records, single-use approvals, structured questions, live title edits, native
`turn/steer` and `turn/interrupt`. EOF never confirms completion. Thread and turn
IDs fence notifications; native reasoning text is discarded. The existing Traex
background-work and no-replay rules also apply to Codex. Native stdout retains
the ingestion limitation documented in the Traex section above.

Codex models and efforts come from bounded, prompt-free `model/list` probes.
Catalog `model` slugs, rather than opaque row IDs, are submitted to native turns.
Codex never receives Traex backend-variant fields or its per-turn `modelProvider`
extension. CLI `config/read` null Provider means Codex's native `openai` default;
an explicit configured Provider/model takes precedence. If no CLI model is set,
startup resolves the native catalog default before resuming a saved thread rather
than retaining an old App Provider model. Resume requests exclude historical turns;
Latte's own history remains authoritative for presentation. Platform instructions
append to the native developer instructions using the existing preservation checks.

Permission discovery verifies the installed CLI's sandbox/approval flags. Explicit
`default` selects on-request/workspace-write with the user as reviewer;
`bypass_permissions` selects never/danger-full-access. An omitted mode preserves
native configuration. App Providers support OpenAI Responses with Bearer, API-key
or no authentication. Keys use dedicated child environment variables; process-local
config overrides use fresh Provider IDs. No native user configuration is rewritten.
Custom Provider effort overrides remain unavailable without native capability evidence.
Native slash commands, offline title edits and child transcript reads remain
explicitly unsupported, as for Traex. Native child calls appear as tool activity. Codex `subAgentActivity` records also
fence process replacement and undo; late completion must match the observed child
and originating turn. This does not claim a dedicated Codex child transcript implementation.

Contract baseline: codex-cli 0.162.0 and its generated JSON schema; see
[official app-server documentation](https://learn.chatgpt.com/docs/app-server).
Focused checks:

```sh
cargo test -p continue-server --bin latte-continue-server --locked app_server
cargo test -p continue-server --bin latte-continue-server --locked codex
cargo test -p continue-server --test e2e_codex --locked codex_ -- --test-threads=1
python3 scripts/smoke-codex.py
python3 scripts/smoke-codex-providers.py
```

The first smoke uses the real installed CLI for metadata and prompt-free open.
The Provider smoke uses the real CLI against a disposable localhost Responses
fixture, covering auth, Provider/model switches, native resume and an actual shell
tool execution in the disposable project without a paid
model API. `smoke-codex.py --live` optionally sends two small actual model turns;
`--live-tools` also requests a file write in its disposable project. Fixture,
localhost-upstream, actual model, native desktop and real SSH evidence are separate.

## OpenCode integration

Install OpenCode 2.x on each execution host and restart Continue Server.
Bind an App Provider or use the host's native OpenCode configuration and login.
Discovery uses host PATH or `CONTINUE_OPENCODE` and rejects 1.x. Local and SSH
use the same host adapter.

The host launches a private `opencode acp` process per open conversation. ACP
over stdio negotiates the native session, model, effort and command catalog. A
bundled OpenCode plugin connects to a per-process Unix socket and submits
ordinary prompts with a caller-provided message ID. The plugin forwards native
output, approvals, cancellation, inbox delivery, Shell exits and title events.
Readiness waits for both channels. The owned process group and temporary files
are released when the session closes.

Open and resume are prompt-free. Latte persists requests before forwarding
them and preserves the original native session ID on resume. OpenCode pins
each native session to its recorded directory — which the agent itself can
move (`worktree_create`, `/cd`) — and rejects a resume from any other cwd.
Before relaunching a saved conversation Latte therefore asks the CLI, via a
bounded `session export`, where that session now lives, and resumes it there
when the directory still exists. The recorded directory only steers the
native process cwd; snapshots, undo and task changes stay rooted at the
project path, and child history accepts both spellings, so a turn's before
and after are always captured in the same directory. An unconfirmed close
blocks the probe exactly as it blocks the agent. Otherwise the resume runs
from the project directory, and a rejected resume is repaired in place: a
disposable native session wakes the bundled plugin, the saved session is
moved back over the sideband (`ctx.session.move`), the disposable session
is deleted, and the resume is retried exactly once before surfacing the
original error. The recorded directory is canonicalized so a symlinked
spelling still matches the process cwd. A queued input
is consumed only after a matching native inbox delivery event. A background
Shell is displayed as running until its native exit. Native execution
completion fences project slash commands and autonomous follow-up activity.
Latte correlates native execution and inbox delivery IDs to distinguish its
foreground prompts from autonomous user or synthetic inputs submitted by a
plugin. OpenCode prompt hooks see the original user text and its attachments.
Steering submissions wake native execution even if a prompt hook finishes after
the current turn. Native execution start marks a successor as running before
delivery or model output; its approvals, output, usage and terminal outcome use
the native event stream. Stopping an active execution sends a native interrupt.
If input delivery is still unconfirmed, stopping closes the owned process,
including in-flight prompt preparation, and leaves that input unreplayed.
The real CLI smoke covers delayed preparation after foreground completion,
cancellation before the successor's first output, and stop/resume.
Native usage reports turn totals separately from context occupancy. Occupancy
matches OpenCode ACP's total tokens in the latest step (input, output, reasoning
and cache); window capacity comes from that step's actual model in the native
catalog. Missing capacity stays unknown. Catalog lookup is cached until a
native model update. A lookup waits at most one second across all steps, so a
stalled catalog cannot accumulate delays before a cancellation event. A late
successful lookup restores capacity for subsequent steps. `make test-unit`
and CI also test the plugin's cache, failure and timeout behavior over a real
Unix socket without an OpenCode process.
Only a slash name in the execution session's catalog is treated as a command.
Other slash-prefixed text is sent as an ordinary prompt.
Compaction uses its ACP completion. OpenCode 2.0 implements `/compact` even
though its ACP catalog omits the command. Skill shortcuts advertised by
older catalogs are activated through ACP. A custom title set before the
first prompt is applied to the new native session before it can run.

Permission modes use a process-local OpenCode permission hook. Explicit
native denials and managed policies continue to apply. The question tool uses
its plugin interface and native permission evaluation for foreground and
autonomous executions. A 2.0 question that needs a separate native approval
is reported as unsupported. Sideband approvals settle on a native permission
decision event. A child's pending approval or question can outlive the
foreground turn.
The platform skill follows the host preference. OpenCode 2.0 receives
it through its model context hook for the lifetime of the process, and 2.3 reads
it as an ambient instruction file. ACP client filesystem and terminal RPCs
are unavailable. Tool images are limited to bounded inline raster data. Tool display input is
limited to 256 KiB of encoded JSON; oversized input is replaced by an explicit
truncation marker and preview. Output content has a 384 KiB encoded budget,
and unused event fields are not forwarded. Native inputs and approval requests
remain unchanged. The event stream waits for socket drain with a five-second
deadline, so display bursts do not exhaust the sideband write buffer.

Child text and tools are persisted separately from the parent. A child can
outlive its foreground turn. Reconfiguration and undo remain fenced
while background work is active or a child-triggered continuation is
unconfirmed. For a finished child, Latte can recover native history with a
bounded, prompt-free export. Import requires the original launch context,
matching child and ancestor IDs, and the same project directory. The stored
stream remains available if the native export is unavailable.
An export with unfinished tools is marked incomplete and preserves any
reported tool errors.

The implementation follows the [OpenCode ACP contract](https://opencode.ai/docs/cli/acp/).
The final-binary tests use a deterministic ACP peer. For an installed CLI,
`python3 scripts/smoke-opencode.py --opencode /path/to/opencode` uses an isolated
host and loopback Anthropic Messages, Chat Completions and Responses fixtures.
It exercises prompt-free metadata, native resume, Provider switching,
permissions, questions, steering, Shell exits and native commands. Native
desktop, real SSH and live model acceptance are separate checks.

### Side conversations

A host advertising `hello.side_chat_controls` supports opening multiple side chats for a
started Codex or Traex session. `hello.claude_side_chat` also enables Claude Code.
Opening a new tab reserves a UUID locally. On the first explicit send, the desktop
uses that UUID to create the child record and forks the persisted parent context in
a separate process. Closing the tab closes the child runtime and preserves its history.
Codex and Traex verify the new thread and sandbox
before sending the turn. Claude Code uses `--resume --fork-session --session-id` and
validates the requested child ID from the stream's init event. Later launches resume
the saved child ID. Provider changes apply on the next explicit send through the
existing per-turn launch configuration. The side launch checks the native source
and the saved Agent environment independently of Provider credentials and metadata.
When Codex rejects a side-chat resume because the saved Provider is unavailable
or differs from the selected one, an explicit send forks from that side chat's
native history with the selected Provider. The branch identity and permissions
are checked before sending the pending prompt once. The Latte side chat retains
its history and identity, while managed policy errors still fail normally.
A verified replacement inherits the prior thread's title credential digests
before the Server adopts its native ID.
Older records with only a combined digest require an exact launch-context
match once to establish independent evidence of their Agent environment.
An older main session without a launch record can prove the same context from
its matching request ledger. A ledger with missing digests permits only the
default CLI with an empty Agent environment and leaves the source unverified.
Codex cold resumes reuse the side thread's Provider key for the same App
Provider revision.
The side chat shares the working directory, with an independent request ledger and
transcript, and inherits the parent conversation's model, effort, and permission mode by default
(`side_chat_inherit_permission` in `Hello`; older v1 SSH Servers fall back to legacy `null` read-only).
Side chats do not take undo snapshots because main and side file activity can
overlap. The host rejects main-turn undo when write-capable side work on the
same host overlaps the main turn. Native permissions and approvals can allow
writes outside the side project's root. The host records possible writes just
before launching the native process or dispatching to a live process.
Open-only and recovery launches in a writable mode also journal a fresh interval,
with its own confirmation ID, because startup hooks can write without a user turn.
These launch records do not create user messages or change request deduplication.
Confirmed historical intervals remain closed when a later process is opened.
Any interval still awaiting confirmation blocks Undo independently of its start
time, including side work started after the main turn's snapshot completed or across
a Server restart. Once confirmed, only intervals overlapping the main turn block
historical Undo; the existing current-file conflict check still protects later edits.
Detached processes and external tools can keep writing after either normal completion
or forced close. The host keeps the write interval open until the user verifies
those tasks have stopped. A confirmed local close returns `SideChatClosed` when
writes are pending so tabs close quietly and the parent can be archived; ordinary
completed side chats hide the confirmation prompt unless interrupted (`Status::Unknown`)
or surfaced by a blocked main-turn Undo. `ConfirmSideWritesEnded` verifies the
latest pending request ID, closes an idle local runtime when needed, and records
a verified end separately from legacy inferred boundaries. Its response
acknowledges whether this request closed an actor. Retrying a verified request
preserves ownership of a reopened chat so the current App can close it on exit.
Only verified ends count, including after running an older Server.
Native resource cleanup captures a claim version before waiting for close.
Every claim or adoption gets a new version, including by the same App; an older
close acknowledgement cannot remove that newer ownership.
Claims reserve ownership for the claiming connection's next Open/Send (or terminal
creation). A close of the previous actor preserves this pending reservation.
Actual execution admission validates the connection's claim and retains its
reservation across asynchronous Open/Send, refreshing the runtime version both
before execution and when dispatch settles. Ordinary close can still interrupt
pending message delivery; it cannot erase another connection's in-flight reservation.
A connection's own explicit close or archive retires its reservation.
Undo and owned-resource exit cleanup also check durable unknown native closes,
even after the actor is gone. Configuration replacement and fault recovery share
the journaled close path; an unconfirmed reap blocks replacement until explicit
reconciliation.
When journaling a close fails before signalling the process, the actor and handle
remain managed for an explicit close retry; replacement and new work stay blocked.
Actor receipt timeouts return `admission_unknown`; side drafts
retain their request ID for polling or an explicit idempotent retry. Legacy
receipt-timeout errors are treated as uncertain as well.
Claim/adoption capacity checks prune entries no longer matching global ownership.
After eviction the connection requires explicit claims for execution, so a removed
old claim cannot be mistaken for an unowned legacy request or steal a newer owner.
A superseded claim fails before execution and never implicitly reclaims or replays
the request. Adopted resources are already active and do not reserve a future open.
Earlier overlapping turns remain protected. Side chats accept direct messages
without native steering or a message queue, derive their own title solely from
their first turn (stripping inherited parent quotes and attachment/annotation
manifests) without adopting copied parent `.jsonl` title records or startup
`session_title_changed` frames, and retain bounded in-memory transcript and
reading-position state per App run (invalidated when the host daemon identity
changes). Claude Code side chats run non-persistent `generate_session_title`
in-process on the live first-turn session (keeping its original Provider pinned
without spawning an auxiliary process), while Codex and Traex side chats run
`NativeProvider`-verified ephemeral structured title jobs over only the side
chat's first turn so native fork transcripts never leak or inherit the parent's
title. Users can also manually rename an open
side-chat tab (draft, running, or reopened from `SideChatHistory`) via the
workspace header `...` actions menu; `SideChatHistory` rows remain click-to-open
only, closed Codex and Traex side chats persist manual names in Latte's
`sessions` ledger without spawning a writable side process, and `custom_title`
prevents automatic title overwrite on later turns.
If native close itself was unconfirmed, users can verify the process and its
work on the execution host, then call `ConfirmAgentClosed` with the recorded
close ID. This works for main and side chats after Server restart, and the
Server refuses confirmation while a live actor owns the session. Side-write
verification remains a separate step when a write interval is pending.
Launch validation failures and Unix `ENOENT` launch errors leave no write
interval. The undo error identifies the side chat, so users can check its history
and use the main turn's saved diff to restore individual changes manually.
`SideChatHistory` pages through a parent's children newest first, with `next` as
the cursor for the next request. The desktop routes the same protocol through
local and SSH transports.

Project-wide close uses `project_agent_sessions` to page the current managed actors
directly, including children of closed parents outside the 500-row navigation history.
Pages contain at most 64 sessions and 256 KiB of stored metadata, ordered by session
ID; failed reads or non-advancing cursors never produce a partial close inventory.
Older Servers must update for this inventory. Processless actors remain closeable.
Successful archive retires captured resource claims for the parent and every
closed side chat. The desktop snapshots child IDs before archive, serializes it
with Agent admission on the control lane, and removes that family from its quit
records only after the archived, closed response is confirmed. Failed archive
keeps the local records for reconciliation and bounded quit cleanup.
Unsent side model, effort and permission choices remain scoped to the same
App-lifetime host/parent/side owner across main-conversation navigation.

A null side-chat permission selection blocks external tools and permission requests.
Codex and Traex use a read-only sandbox. Claude Code uses plan mode with only Read,
Glob and Grep, disables hooks and integrations, and denies any permission request.
Explicit permission choices use the corresponding native policy. The app routes
permission decisions to the child that requested them.

Codex's TUI uses an ephemeral native fork with an instruction boundary
([source](https://github.com/openai/codex/blob/10b4080/codex-rs/tui/src/app/side.rs)).
TRAE documents a parent-linked side window with separate input and history
([interaction](https://docs.trae.cn/ide_chat)). Both installed app-server schemas expose
`thread/fork`; Traex also exposes the single-question `turn/btw` RPC. Latte uses a
persistent fork for multi-turn follow-ups and reopening.

## Observability, storage concurrency, and incremental wire capabilities

`crates/continue-log` provides bounded JSON-lines rotating logging (`10 MiB` per file
across at most `5` files, `8 KiB` per entry, `0o700` directory and `0o600` non-symlink
file permissions) backed by a bounded non-blocking background writer queue (`1024`
entries, atomic drop accounting on saturation) with built-in credential/proxy redaction
and panic hooks. The host daemon writes `<state_dir>/logs/server.log` (and
`<state_dir>/logs/bootstrap.log` on pre-logger startup failures); the desktop app writes
`~/.latte/continue/logs/desktop.log` with structured `rpc_method` and `lane` diagnostics
and bridges rate-limited WebView `ErrorBoundary` / unhandled error events through
`log_frontend_error`. `continue-client` retains a bounded `8 KiB` redacted `stderr`
ring buffer from local/SSH bridge children to surface transport failure diagnostics
without logging prompts, replies, or credentials.

The server binds `control.sock` before background CLI discovery and `StartupGcGuard`-
protected deferred snapshot garbage collection, keeps SQLite in WAL mode with
`synchronous=FULL` for durable turn admissions, write fences, and undo records, isolates
read-only RPCs and session actor loop reads onto a shared repeatable-read (`BEGIN DEFERRED`)
`ReadPool` on `spawn_blocking`, offloads streaming turn event batches onto `spawn_blocking`
in single SQLite transactions while preserving per-event boundaries, and maintains indexed
`session_activity` and `state_seq_counter` watermarks (including `pinned_at`, `archived`,
`project_id`, and `parent_session_id` metadata transitions) via SQLite triggers with
mutex-ordered `runtime_seq` publication. Authoritative Undo and turn-freeze baselines
always hash live file contents before deduplicating objects via `existing_object` (with
read-only pass-1 hashing for seekable files larger than `256 KiB` so unmodified large files
never create temporary snapshot files) and syncing the snapshot directory once per capture
batch, storing follow-up turn baselines as `DeltaManifest`s against the session's initial
manifest. Read-only `ChangeSummary` streams files one at a time with pure-Rust Patience/
Histogram + Myers line diffing (zero snapshot writes, zero temporary diff directories, and
`O(single file)` memory), while single-file `TaskChangeDiff` enforces the exact snapshot
`.gitignore`, subproject, and excluded-directory rules.

`Response::Hello` advertises additive capabilities (`incremental_sync`, `binary_base64`,
`multiplexed_rpc`, `long_poll`, `event_stream`) that default to `false` on older servers:
- `event_stream`: two-tier server-push subscription over the multiplexed connection with
  lazy on-demand loading and client-initiated compensation polling. `SubscribeHost`
  registers a host-wide Layer-1 subscription that pushes lightweight `ServerEvent::SessionStates`
  frames (`SessionStateUpsert` on status transitions into `running`/`waiting`/`completed`/`failed`
  and metadata changes so collapsed projects and sessions outside the initial 200-row
  baseline never miss completion/waiting/failure indicators) without fetching transcript
  content for unopened conversations. Clicking a conversation lazily loads its bounded
  `History` (or incremental `PollSync` if cached and stale, or zero content RPCs when
  already caught up) and calls `SetFocusSession` so Layer-2 `ServerEvent::SessionEvents`
  pushes live transcript/prediction frames only for the focused conversation (coalesced at
  `30ms` with bounded writer backpressure and `ServerEvent::SessionResyncRequired` on
  oversized frames or lagged receivers). Switching away clears focus. Client-initiated
  compensation polling remains active as a safety net: `SyncSessionStates` (`wait_ms: None`)
  runs every `30s` visible / `60s` hidden and immediately on `online`, `visibilitychange`,
  or `SessionResyncRequired`, while `PollSync` (`wait_ms: None`) runs every `10s` while the
  focused conversation is active (reset whenever a push arrives). Transport EOF emits
  `continue:host-disconnected`, preserving `(server_id, state_seq, runtime_seq)` watermarks
  and `historyCache` across offline gaps, triggering bounded backoff auto-reconnect
  (`1.5s..15s`) and immediate reconnect on `online`/`visibilitychange`, and catching up
  offline completions (prioritizing unread sessions on `reset`) without ever replaying
  `Send`, `Undo`, or `Approve`. The server push task never holds the lifecycle draining read
  fence across idle waits and wakes immediately on `PrepareUpgrade` or shutdown.
- `multiplexed_rpc`: wraps post-handshake frames in `{"id", "request"}` / `{"id", "response"}`
  envelopes so `Read`, `Control`, `Metadata`, and `Sync` lanes share one SSH bridge without
  head-of-line blocking; the desktop caches an immutable multiplexed handle at connect time
  so `Send`/`Cancel` never wait on `primary`'s mutex behind a long-poll, and a single
  timed-out request releases only its own slot instead of terminating the shared tunnel.
  On legacy sequential servers, `ChangeSummary` / `TurnChangeSummary` / `TaskChangeDiff`
  route to a resettable `Metadata` auxiliary lane that evicts and reconnects with
  `server_id` verification instead of escalating auxiliary timeouts to `HOST_CONNECTION_LOST`.
  `Send` admission reservations still occur synchronously upon frame decode before
  lifecycle or file gates.
- `incremental_sync` & `long_poll`: `SyncSessionStates` reconciles host-wide session
  lists (`Sidebar`, `Pinned`, `Recent`, and settled foreground sessions) via monotonic
  `(state_seq, runtime_seq)` watermarks (`SessionStatePatch` for status/unread/runtime
  transitions, `SessionStateUpsert` for new, renamed, pinned, or unarchived sessions, and
  automatic `reset` fallback across `server_id` changes) while refreshing `active_session_id`
  liveness. State patches and upserts optionally expose durable `unread_seq` and
  `background_unread_seq` generations. The general generation advances with parent/side
  unread transitions; the dedicated background generation advances only when a background
  task settles on an already-unread main session, while ordinary main/side unread transitions
  leave it unchanged. `MarkSessionUnread` read receipts optionally carry the client-observed
  `expected_last_event_seq` and `expected_state_seq` frontiers; the event frontier is the
  events actually delivered to the foreground transcript, not the larger metadata frontier,
  and the server rejects a stale `unread: false` when newer main events or a newer
  parent/side-chat unread generation has advanced past those frontiers. Automatic receipts
  are deferred until the main conversation or the relevant side/background pane is actually
  visible, so opening one side chat does not clear reminders for unseen siblings. Viewed side
  generations stay dismissed until that side runs again or its unread generation advances,
  and an independently settled background reminder is tracked for every owner, including
  unselected sessions, and remains protected through coalesced main/side updates until the
  task pane is viewed or an authoritative `unread: false` acknowledges that generation. A
  refused receipt never marks its unread epoch complete; when the delivered cursor advanced
  during the request or metadata still advertises undelivered events, the client retries once
  the in-flight slot is released and the foreground has caught up. Recovery retries preserve
  the original observed event frontier and stop when sync
  discovers newer events, a newer parent/side generation, or another unseen pane; a newly
  settled background task also advances an already-unread owner's generation. Long-poll waits
  do not
  hold the lifecycle draining read fence and wake
  immediately on `PrepareUpgrade` or daemon shutdown. `PollSync`, `ChangeSummary`, and
  `GitReview` accept revision/prediction acknowledgements (retaining active polling while a
  composer prediction remains `pending` even under `prediction_unchanged`, and waking on
  prediction completion), immutable `TurnChange` / resolved-commit `GitReviewFile` entries
  expose path-scoped `diff_key` digests for client LRU caching (live mutable task/worktree
  diffs never populate immutable caches), and `TurnProvider::Cached` reuses verified launch
  configurations within the same connection without persisting credentials.
- `binary_base64`: encodes `SourcePreview`, `TerminalOutput`, `ImagePreviewChunk`, and
  `AttachmentChunkBase64` payloads in Base64 across SSH and Tauri `RawValue` IPC while
  remaining transparent to Rust `Client::request` callers and falling back to byte arrays
  for legacy servers.

## Unified timeout policy and parallel workspace snapshots

`continue_protocol::timeout` defines a shared `TimeoutPolicy` with five semantic classes
(`Fast`, `LongPoll`, `Control`, `HeavyIo`, plus decoupled `AsyncSnapshot`) and three
per-host profiles (`TimeoutProfile::Standard` 1x, `SlowDisk` 2x, `HighLatency` 3x) persisted
as `timeout_profile` in `hosts.json` (defaulting to `standard` on legacy records) and
editable per host in Settings. During the v1 `Hello` handshake, non-standard clients
advertise `timeout_profile` (omitted for `standard` for wire-v1 compatibility) so the server
binds a task-local `TimeoutPolicy` per request and raises daemon background snapshot budgets
via monotonic `max_with`. `TimeoutPolicy::normalize()` clamps every value to safe min/max
bounds and enforces strict non-inversion invariants across client/server, peer-bridge, and
sync-snapshot budgets (`server_* < client_*`, `peer_read_wait > peer_lock_wait + client_control`,
`peer_mutation_wait > peer_mutation_start + client_control`, and
`snapshot_sync_max < server_heavy`). Operators and CI can override defaults safely via
`CONTINUE_TIMEOUT_SCALE`, `CONTINUE_TIMEOUT_{FAST,CONTROL,HEAVY}_SECS`,
`CONTINUE_SNAPSHOT_{STALL,MAX,SYNC_MAX,INVENTORY}_SECS`, and `CONTINUE_SNAPSHOT_WORKERS`
(bounded `1..=8`).

Workspace snapshots (`Snapshot::capture_core`) and live `Snapshot::summary()` Pass 1 hash
regular files in a bounded `spawn_blocking` worker pool (`4..=8` workers, single blocking
unit per file, lock-free atomic work index, per-worker directory containment cache) guarded
by a progress-heartbeat watchdog: scans continue past slow-disk latency as long as files or
1 MiB chunks keep advancing, fail fast on genuine I/O stalls (`snapshot_stall`, default 8s)
or overall caps (`snapshot_max` 60s / `snapshot_sync_max` 40s), and abort immediately with
`SnapshotCancelled` when a turn is stopped (`Cancel`) before Agent launch so `Undo` stays
consistent without launching an orphaned turn.
