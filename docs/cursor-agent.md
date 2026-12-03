# Cursor Agent Integration

## Scope

Continue discovers the installed Cursor Agent CLI on the execution host and exposes conversation history, tool output, cancellation, and multi-turn resumption over the standard local/SSH server protocol. The desktop UI owns presentation and requests only; it never spawns the CLI directly. The registered Agent ID is `cursor`, display name is `Cursor Agent`, and executable override environment variable is `LATTE_WORK_CURSOR`.

Unsupported capabilities: App Providers, independent reasoning `effort`, live turn steering, interactive machine approvals/questions, side chats, subagent transcripts, and native slash-command discovery. Continue never injects `--force`, `--yolo`, `--approve-mcps`, or `--trust` by default; Cursor's native default permissions are not equivalent to read-only mode. Read-only execution is offered strictly according to the flags advertised by the installed CLI.

## Lifecycle & System Design

While Claude Code, Codex, Traex, and OpenCode retain persistent bidirectional processes, Cursor uses a persistent host actor paired with a supervised per-turn print process (`TransportLifetime::PerTurn`). Its native `session_id` is tracked separately from the Continue session ID:

- **Open**: Prepares host context only — never invokes a model, creates an empty native chat, or fabricates native readiness (`agent_session_open = false`).
- **Start**: Exact request deduplication → Cursor `argv` validation → durable request transaction → pre-turn worktree baseline → spawn `--print --output-format stream-json` → native `init` → immediate native ID persistence → event projection. The prompt is passed as a standalone `argv` entry and must be `< 128 KiB` of UTF-8 with no `NUL` bytes (a conservative single-argument guard, not a guarantee that combined OS `ARG_MAX` + `ENV` can never overflow). Per-turn `stdin` is bound to `/dev/null` (immediate EOF) rather than keeping an unused machine input pipe.
- **Completion**: Explicit native `result` → `stdout` drain → successful exit status → confirmed reap of the owned process group → durable turn settlement and snapshot → advance to the next FIFO queued request.
- **Continue**: Subsequent turns pass `--resume <saved_native_id>` without replaying prior prompts. A mismatched returned native ID fails explicitly without falling back to a fresh chat.
- **Stop / Close**: Runtime terminates the owned process group and marks the turn stopped only after confirmed reap, without claiming rollback of filesystem side effects. Unconfirmed cleanup blocks process replacement.
- **Interruption**: Daemon restarts mark active turns `Unknown` and never auto-replay delivered prompts. If an admitted first turn ends before its native ID is recorded, subsequent prompts refuse to silently start a replacement chat. Only durable, request-bound evidence of an exact pre-exec `Command::spawn` `ENOENT` or `E2BIG` failure allows retrying under a fresh request ID (the old request ID still only deduplicates and never replays); started-without-init runs, unknown failures, legacy rows, and failed evidence writes remain conservative.

The frontend tracks host-prepared state separately from native-open evidence while keeping liveness rules for persistent Agents unchanged. Disconnect, reconnect, close, and late responses follow existing host/session/version fencing.

## Wire & Discovery Contract

Cursor stream-JSON decoding lives strictly inside `agents/cursor.rs` (`agents/cursor/`); `Runtime` consumes generic `Action` values and owns persistence, process groups, deadlines, queues, and authorization. Partial token deltas are not enabled: complete assistant segments project sequentially without duplicating the final aggregated `result`. Tool `started` and `completed` frames pair by `call_id` (unique within a turn, bounded to at most `512` calls). Per-frame `stdout` reads are capped at `1 MiB`, rejecting oversized newline-free chunks at the reader boundary without altering other adapters' limits.

Generic `tool_call.function` (`name` and string `arguments`) projects without forcing opaque `arguments` to parse as JSON. Because Cursor does not publish a stable completion schema for generic function calls, paired completions emit an unconfirmed `Notice` rather than fabricating a successful `ToolResult`; turn settlement still requires an explicit native terminal `result`. Known `*ToolCall` variants require structured `success` or `error` object payloads; unknown fields are ignored, while malformed critical fields fail rather than inferring success.

Metadata discovery uses the host shell environment snapshot, bounded output, deadlines, and owned process-group cleanup, merging `ENV` as `OsString` before diagnostic formatting so non-UTF-8 values never panic the server. Automatic discovery probes `cursor-agent` then `agent` across standard install locations and `PATH` in lexical order without pre-scanning the filesystem: file checks interleave with immediate `--version` / `--help` probes, stopping fallback once a candidate settles. Actual initial `--version` `Command::spawn` serves as the execution-permission authority rather than file mode bits — only a precise pre-start `EACCES` advances to the next same-name `PATH` entry, whereas an incompatible version/help output or subsequent `--help` failure never swaps in a lower-priority binary. Explicit `LATTE_WORK_CURSOR` command names search `PATH` for that name only; values containing `/` bind to that exact path without fallback. The verified absolute executable path is retained for metadata and turns even if a session overrides `PATH`. Model IDs and labels come exclusively from the CLI without guessing effort or context windows from model names; historical opens tolerate delisted saved model IDs while new sends validate current membership. `stderr` is continuously drained, bounded, and redacted against child `ENV` and Provider secrets; prompts pass via `argv` without a shell.

References:
- [Cursor CLI Output Format](https://cursor.com/docs/cli/reference/output-format)
- [Cursor Headless CLI](https://cursor.com/docs/cli/headless)

## Verification Boundaries

Automated suites must cover: prompt-free `Open`, admission before spawn, two turns across distinct PIDs sharing one native ID, non-duplicated assistant prose, tool errors, `--resume` ID mismatch, EOF without `result`, non-zero exit or hang after `result`, cancellation, `stderr` truncation/redaction, configuration isolation, FIFO waiting on process-group reap, disconnect deduplication, and no-replay across daemon restarts.

Deterministic CLI fixtures, live Cursor metadata discovery, real-account multi-turn/cancel smoke, native macOS WebKit UI, and live SSH runs are reported as distinct evidence tiers; passing fixture tests does not substitute for live CLI contract checks or coverage gates. Final-binary harnesses pass explicit fixture `ENV` overrides across server launch, client bridges, and upgrade bootstraps so spawned daemons never fall back to machine-default Agents.
