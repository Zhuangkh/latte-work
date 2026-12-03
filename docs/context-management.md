# Context Management & Pluggable Connector Architecture

> Status: Architecture RFC (design specification for phased implementation; current shipped behavior is defined in `docs/architecture.md`, `docs/remote.md`, and `docs/providers.md`).

## 1. Motivation & Design Goals

Continue supervises multiple native coding agents (Claude Code, Codex, Traex, OpenCode, and Cursor Agent) across local workspaces and remote SSH machines. In daily engineering workflows, the context an agent needs spans three sources with fundamentally different physical properties:

1. **Code Agent Session & Change History**: Prior debugging conclusions, executed commands and exit codes, exact per-turn modified paths (`turn_changes`), file co-change coupling, and ruled-out dead ends.
2. **External Knowledge & Collaboration Systems**: Internal R&D platforms (such as `merlin` training/evaluation jobs and `codebase` MRs/issues), Lark/Feishu workspaces (`lark` docs/wikis/bases, `group` chats), `email` threads, and third-party tools.
3. **Active Task State**: The current session's goal, explicit user constraints, plan breakdown, open loops, and pinned reference materials.

This design unifies heterogeneous sources into one orthogonal, unidirectional pipeline:

```text
Connector (out-of-tree ingestion & domain denoising)
  → Context (three-tier scoped storage, redaction & full-duplex SSH federation)
    → CLI + Skill (read-only `latte-context` CLI & built-in platform skill)
      → Code Agent (pull-on-demand consumption with lightweight URI pointers)
```

### 1.1 Core Principles & Non-Goals

- **Preserve the two-level mental model (no `Workspace` wrapper container)**: Keep `Global` and `Project` (bound to execution host + directory) unchanged. Cross-project and cross-host references are expressed as graph edges — ad-hoc `@host/project` mentions in a session or persistent `Linked Peers` — avoiding extra hierarchy tax on single-repo workflows.
- **Vendor-neutral core with out-of-tree pluggable connectors**: Continue's repository hardcodes zero `merlin`, `bytedcli`, or `lark-cli` logic. External connectors are defined, pre-provisioned, and updated independently under `~/.latte/continue/`.
- **Never rewrite native transcripts or bulk-stuff every turn**: Supervised CLIs manage their own context windows and prompt caches. Rather than injecting multi-kilobyte dynamic blocks into every prompt, Continue exposes a read-only local CLI paired with the built-in platform skill for progressive, paginated pull reads.
- **Disconnect autonomy & fault isolation**: Preserves `docs/remote.md` invariants — an unavailable local server never blocks remote SSH turns, and closing the desktop bridge leaves active remote turns running against host-resident context and staged snapshots.

---

## 2. System Architecture & Crate Ownership

![Context Management & Pluggable Connector Architecture](assets/context-management-architecture.png)

Responsibilities across workspace members:

- `latte-work-config`: Parses and validates `connector.toml` plugin manifests, `connectors.toml` user settings, in-repo declarative `.latte/context.toml` watched-doc rules, `Linked Peers` edges, and path containment.
- `latte-work-protocol`: Defines `ContextUri`, `ContextUnit` summaries, project watched-directory configs, mount manifests, `Hello` `duplex_context` negotiation, and read-only `ReverseRequest / ReverseResponse` frames.
- `latte-work-client`: Splits reader/writer loops for frame-multiplexed full-duplex RPC over a single SSH or local pipe while preserving forward-request timeout invalidation and no-auto-replay guarantees.
- `latte-work-server`: Owns host-local `context.db` (FTS5), TCB state, scoped project-doc watching and indexing, sandboxed connector subprocess scheduling, non-blocking `hook` ingestion, `latte-context` CLI handlers, and adapter launch `ENV`/allowlist injection.
- `apps/desktop`: Presentation and user intent only — watched-directory settings, Composer `@` cross-project/global picker, pasted-URL unfurl chips, right-pane context drawer, and Split-Flow connector auth prompts.

---

## 3. Three-Tier Scope Hierarchy, Addressing, & Storage

### 3.1 Global / Project / Task Tiers

| Tier | Binding & Physical Location | Stored Content | Retrieval Strategy |
| --- | --- | --- | --- |
| **Global Tier**<br>*(User-bound, host-independent)* | Desktop local singleton<br>`~/.latte/continue/data/global_context.db` | • Normalized slices from `merlin`, `lark`, `group`, `email`, etc.<br>• Cross-project personal engineering conventions and notes | **SQLite FTS5 + Optional Embedding Vectors (RRF fusion)**; degrades gracefully to pure FTS5 when no embedding provider is configured. |
| **Project Tier**<br>*(Environment-bound)* | Execution host `latte-continue-server`<br>`~/.latte/continue/data/context.db` | • **Watched internal doc directories** (`docs/`, `specs/`) indexed by heading & line range<br>• Agent session history, conclusions & `TaskSummaryCard`s<br>• `turn_changes` paths, co-change coupling, and error-to-fix pairs | **Pure bundled SQLite FTS5 lexical index** (`project_doc` ranked above chat turns); zero external model dependencies on isolated Linux Devboxes. |
| **Task Tier**<br>*(Session-bound)* | Session state tables inside the execution host's `context.db` | • Active Task Control Block (goal, hard constraints, open loops, active files)<br>• Redacted snapshots staged from Global or peer hosts (`Working Mounts`) | **Deterministic state projection + direct `uri` lookup**, bypassing probabilistic ranking. |

**Multi-Worktree Sharing vs. Isolation on One Host**: On each execution host, `git rev-parse --path-format=absolute --git-common-dir` derives a logical `repo_key`:
- **Settled Session History (Shared across sibling worktrees)**: Archived/completed session takeaways, `TaskSummaryCard`s, and file co-change statistics bind to `repo_key` for read-only inheritance so newly created feature worktrees never start with Day-Zero amnesia.
- **Watched Internal Docs & In-Flight State (Isolated per worktree branch view)**: Because sibling worktrees check out different branches (e.g., an unmerged RFC in a feature worktree must not pollute `main`), document chunk payloads deduplicate by `content_hash` across the host while `(project_id, rel_path -> content_hash)` manifests and `Task` state remain strictly isolated per `project_id`.

### 3.2 Universal Context URI (`ctx://`)

```text
# Host-resident project docs, sessions, changes, and tasks
ctx://<host_id>/<project_slug>/doc/<rel_path>[#<heading_slug>]
ctx://<host_id>/<project_slug>/session/<session_id>[#turn-<seq>]
ctx://<host_id>/<project_slug>/change/<request_id>
ctx://<host_id>/<project_slug>/task/<session_id>

# Global connector resources
ctx://global/<connector_id>/<resource_kind>/<external_id>[#<section_or_msg>]
# Examples:
# ctx://local/continue/doc/docs/providers.md#claude-1m
# ctx://global/merlin/job/j_88214
# ctx://global/lark-doc/docx/doxcnAbCdEf#h2-auth
# ctx://global/lark-group/chat/oc_12345/thread/omt_678
# ctx://global/lark-mail/thread/th_9981
```

### 3.3 Dedicated SQLite Schema (`context.db`)

To keep indexing and sync off the single-connection write lock of `state.sqlite` (`store.rs`), context tables live in a dedicated WAL database (`busy_timeout = 5000`), offloading redacted bodies `> 16 KiB` into `snapshot_storage`:

- `context_items`: `uri PRIMARY KEY`, `scope_kind` (`global | repo | project | task`), `scope_id`, `kind` (`project_doc` boosted over `session_turn`), `title_breadcrumb`, `summary`, `symbols_and_paths`, `related_uris_json`, `trust_tier`, `staleness_anchor` (`content_hash`/`revision` or Git `HEAD`), `snapshot_hash`, `source_updated_at`, `ingested_at`.
- `project_doc_manifests`: `(project_id, rel_path, mtime_ns, byte_len, content_hash, PRIMARY KEY(project_id, rel_path))` paired with a per-project `filter_digest` over active ignore/config files (`.latte/context.toml`, host override, worktree `.gitignore` chain, and `.git/info/exclude`) for millisecond `stat` short-circuiting, rule-change eviction, and branch-isolated worktree views over deduplicated chunks.
- `context_fts`: FTS5 virtual table with column-weighted BM25 (`symbols_and_paths` > `title_breadcrumb` > `summary` > body slice; CJK + code-identifier tokenization).
- `context_vectors` (local `global_context.db` only): `(uri, chunk_seq, model_id, content_hash, embedding_blob)`, reusing vectors across unchanged `content_hash` values.
- `task_context_state`: Keyed by `session_id` (`goal`, `constraints_json`, `plan_items_json`, `open_loops_json`, `pinned_uris_json`, `active_files_json`), paired with `native_session_contexts` digests so persistent processes never receive duplicate context blocks.
- `connector_cursors`: `(connector_id, subscription_id, cursor_blob, last_sync_at, last_error)`, advancing atomically inside the same transaction as item + FTS commits.
- `project_links`: Stores authorized peer edges `(project_id, path_fingerprint, peer_host_id, peer_project_id, peer_path_fingerprint)` and `linked_global_scopes` filters so company chats/emails never bleed into unrelated or open-source projects. Because editing a project's directory (`store.rs` `UPDATE projects SET name=?1, path=?2 WHERE id=?3`) preserves `project_id`, every peer link and active session `@` grant binds to the SHA-256 `path_fingerprint` of the canonicalized `project.path`; changing either project's directory invalidates existing links and grants until the user explicitly re-authorizes the new path.

---

## 4. Out-of-Tree Pluggable Connector Engine

### 4.1 Directory Layout & Trust Boundary

Connectors and user subscriptions live outside the Continue binary and can be pre-populated by dotfiles or team setup scripts before launching the app:

```text
~/.latte/continue/
 ├─ connectors/
 │   ├─ merlin/connector.toml
 │   ├─ lark-doc/{connector.toml, normalize.py}
 │   ├─ lark-group/{connector.toml, bin/lark-group}
 │   └─ lark-mail/{connector.toml, mail_sync.mjs}
 └─ config/
     └─ connectors.toml          # enabled flags, parameter overrides & subscriptions
```

**Execution Trust Boundary**: Executable connector plugins load **exclusively from `~/.latte/continue/connectors/`** (verified free of symlink escapes and owned by the current user). Checked-out repositories (`<repo>/.latte/context.toml`) may declare pure data subscription keys only and **must never execute repository-supplied scripts or binaries**.

### 4.2 Three Runtime Tiers & `connector.toml`

1. **`runtime = "command"` (Zero-code declarative `argv` template)**: Wraps CLIs that already emit structured `--json` (`bytedcli`, `gh`, `codebase`). Substitutes variables into discrete `argv` slots without `sh -c` interpolation, preventing command injection.
2. **`runtime = "stdio"` (Stateless NDJSON subprocess)**: Supports arbitrary languages for heavy domain denoising (chat thread clustering, email quote stripping). Reads one JSON request line, writes one `ContextBatch` JSON line.
3. **`runtime = "mcp"` (Read-only ecosystem bridge)**: Connects to third-party or internal MCP servers, exposing only `resources/read` and explicitly read-only query tools while blocking mutating tools.

```toml
[connector]
id = "merlin"
name = "Merlin Jobs & Evaluations"
scope = "global"
runtime = "command"
capabilities = ["resolve", "search"]

[sandbox]
binary = "bytedcli"
allow_env = ["HOME", "PATH", "USER", "BYTEDCLI_NETWORK_PROFILE"]
fixed_env = { BYTEDCLI_NO_AUTO_UPGRADE = "1" }
timeout_ms = 15000
max_output_bytes = 2097152
max_concurrency = 2

[[match_urls]]
pattern = '^https://merlin\.[^/]+/.*/jobs/(?P<job_id>[A-Za-z0-9_-]+)'
target_uri = "ctx://global/merlin/job/{job_id}"

[commands.health]
argv = ["bytedcli", "--json", "auth", "status"]

[commands.resolve]
argv = ["bytedcli", "--json", "merlin", "job", "get", "--id", "{job_id}"]
```

### 4.3 Capabilities & Non-Blocking Split-Flow Auth

Every connector implements `health` plus any subset of `resolve`, `sync`, and `search`:

- `health`: Checks binary availability and auth status. On expired tokens or missing domain scopes (e.g., `lark-cli` `permission_violations` when `docs` is authorized but `mail` is not), plugins **must never block waiting for interactive terminal input**; they return `{ error_code: "auth_required" | "scope_missing", auth_action: { url, qrcode_hint, verify_step } }` for non-blocking Split-Flow authorization in the UI.
- `resolve(uri_or_url)`: Unfurls pasted URLs or explicit URIs into a summary card plus structured chunks.
- `sync(subscription, cursor, budget)`: Incremental cursor polling for active project subscriptions (lazy refresh on demand for inactive sources).
- `search(query, filters, budget)`: Federated remote search returning lightweight candidates without mirroring unbounded external corpora locally.

### 4.4 Domain Denoising Rules

- **`merlin`**: Indexes job/trial status, key `trial.yaml` hyperparameters/image diffs, Tracking metrics summary, and `trial diagnose` root causes; extracts only the first Fatal/Traceback window plus the last `80` stderr lines as error signatures, leaving multi-hundred-MB logs behind paginated sub-URIs.
- **`lark` (Docs / Wiki / Base)**: Short-circuits unchanged docs via remote `revision` / edit timestamp; splits along `H1 > H2 > H3` AST headings with `[Space > Doc > Section]` breadcrumbs while keeping tables and code fences intact; indexes Base schemas and view summaries rather than dumping raw tables.
- **`group` (Group Chats)**: Never indexes isolated single-line messages. Clusters by native `thread_id / root_id` or `15`-minute active conversation windows into `ChatEpisode`s, drops reactions/`+1` noise, and extracts embedded doc/Merlin/MR URLs into `related_uris` so chat conclusions surface alongside referenced artifacts.
- **`email` (Mail)**: Enforces `--as user` read-only commands (physically omitting send, reply, delete, or read-receipt operations), groups by `thread_id`, and strips HTML styling, legal footers, and nested `>` quoted history to retain chronological net-new prose and attachment metadata.
- **Headless Debugging**: `latte-continue-server connector list | doctor <id> | test <id> --resolve <url>` validates manifests, auth, denoising, and redaction from the terminal without launching the GUI.

---

## 5. Endogenous Project & Task Ingestion: Live Hooks, Async Consolidation, & Watched Docs

### 5.1 T0 Live Perception: `AgentAdapter` Stream + Lightweight Hooks

1. **Managed Sessions**: Consumes `Runtime`'s live `AgentAdapter` stream directly — mapping structured planning tool calls (`TodoWrite`, `update_plan`, `ExitPlanMode`) into live `task_context_state` progress while tracking touched files and failing commands.
2. **Lifecycle Hooks & Standalone Terminals**: Provides `latte-context hook <session-start | prompt | pre-tool | post-tool | pre-compact | stop>`:
   - For managed sessions: injects `PreCompact` hooks via temporary launch settings where supported (locking open loops, hard constraints, and pinned `ctx://` URIs right before context compaction) and deduplicates against Adapter events via `LATTE_SESSION_ID`.
   - For standalone `claude` / `codex` runs in external terminals or sidebar PTYs: routes live file/plan activity into the owning project's tracker (enabling parallel-edit conflict warnings across concurrent sessions).
3. **Fail-Open Latency Budget**: `latte-context hook` posts sub-kilobyte datagrams over the local Unix socket under a strict `20 ms` timeout, exiting `0` silently on any error so coding loops never stall.

### 5.2 T-1 Async Consolidation: Session History Collector

Upon turn settlement (`Action::Finished` + `turn_changes` commit), session idle, or `Archive`, a background collector indexes user intent, final conclusions, `confirmed_child_report` summaries, and exact modified file paths into `context_fts`, distilling a high-weight `TaskSummaryCard` upon archive (and optionally scanning external `.claude` / `.codex` transcripts via byte-offset + header-hash cursors).

### 5.3 Project Watched Document Directories

Projects can designate internal subdirectories (such as `docs/`, `specs/`, `adr/`, `skills/`) for automatic heading-level indexing and live change tracking so authoritative repo contracts outrank older chat discussions:

1. **Dual Configuration**:
   - **Git-shared declarative `.latte/context.toml`** (data-only, zero command execution):
     ```toml
     [project_docs]
     dirs = ["docs", "skills"]
     include = ["*.md", "*.mdx", "*.txt", "*.openapi.yaml", "*.proto"]
     exclude = ["docs/archive/**", "docs/drafts/**"]
     respect_gitignore = true
     ```
   - **Host-local project override**: Configurable in Continue's project settings inside `context.db` for external repositories where committing `.latte/context.toml` is undesirable.
2. **Scoped Watcher + Rule-File Tracking + `stat` Reconciliation**: Registers OS watchers (macOS `FSEvents` / Linux `inotify`) strictly on declared doc subdirectories plus the project's root `.gitignore`, `.git/info/exclude`, and `.latte/context.toml` (avoiding full-tree Linux `inotify` handle exhaustion), coalesces editor atomic saves and `git switch / pull / rebase` bursts within a `300–500 ms` debounce window, and performs millisecond `(rel_path, mtime_ns, byte_len)` plus `filter_digest` checks on project open, `search`, `read`, and daemon restart so NFS/network mounts and out-of-band rule edits stay consistent.
3. **Heading AST Slices & Dual Local/Cross-Host Resolution**: Splits Markdown along `H1 > H2 > H3` headings with `[rel_path > breadcrumb]` prefixes and exact line spans. Same-host `latte-context search` returns both the `ctx://` URI and `rel_path:start-end` line numbers; cross-host queries read slices transparently over the §6 duplex channel.
4. **`.gitignore` Semantics, Retroactive Eviction, & Resource Caps**:
   - **Deterministic `.gitignore` evaluation**: In Git repositories and linked worktrees (`respect_gitignore = true` by default), traversal evaluates worktree-scoped `.gitignore` files and `.git/info/exclude` from the worktree root down to each declared `dirs` subtree (deliberately ignoring the host user's global `~/.config/git/ignore` so indexed document sets remain reproducible across machines) before applying `include` and `exclude` globs (`exclude` always wins over `include`). Non-Git project directories skip `.gitignore` evaluation and apply `include`/`exclude` directly.
   - **Retroactive eviction on ignore/config changes**: Whenever `filter_digest` changes (for example, adding a rule to the repository root `.gitignore`, `.git/info/exclude`, or `.latte/context.toml` without modifying `docs/draft.md`'s own timestamp or size), reconciliation re-evaluates every already-indexed `rel_path` in `project_doc_manifests` for that `project_id` and transactionally deletes newly ignored or removed paths from `project_doc_manifests`, `context_items`, and `context_fts`. Direct reads (`latte-context read` and cross-host `ContextRead` for `ctx://<host>/<project>/doc/...`) require a live `project_doc_manifests` entry after `filter_digest` validation and never fall back to raw disk files or orphaned chunk blobs, ensuring newly ignored documents disappear simultaneously from both search results and direct `ctx://` reads.
   - **Hard denylist & bounds**: Regardless of configuration, traversal enforces canonical containment inside `project.path` (rejecting `..` traversal and skipping symlinks via `symlink_metadata`), unconditionally skips `.git`, `node_modules`, `target`, `dist`, and binary files (NUL-byte header check), and caps per-file size (`≤ 1 MiB`) and watched file count (`≤ 2,000` files/project).

---

## 6. Cross-Host & Cross-Project Federation (Single-Pipe Full-Duplex SSH)

### 6.1 Physical Topology & Frame-Multiplexed Duplex Upgrade

While the local machine can initiate SSH connections to Devboxes, Devboxes cannot dial back into a developer's laptop behind NAT/firewalls (and Continue opens zero public TCP listeners). The local Desktop Hub is the sole node holding simultaneous connections to `local` and all active SSH hosts.

Currently, `latte-work-client` runs a half-duplex lockstep loop over `ssh -T <host> latte-continue-server connect`, even though the underlying OS `ChildStdin` and `ChildStdout` pipes are already full-duplex. Rather than relying on `ssh -R` socket forwarding (frequently blocked by bastion `sshd_config` rules and prone to stale `.sock` files) or spawning a second SSH process (triggering duplicate TouchID / YubiKey prompts), Continue upgrades the existing single `connect` stream to **frame-multiplexed full-duplex RPC**:

1. **Capability Handshake**: `Hello` adds `duplex_context: bool`. Legacy servers retain lockstep behavior; peers advertising `duplex_context` enter split async reader/writer mode keyed by request IDs.
2. **Bidirectional Envelopes**:
   - Forward frames (`req` / `res`): Carry all existing client-to-server operations while preserving request deduplication, timeout invalidation, and **never auto-replaying `Send` on disconnect**.
   - Reverse frames (`rev_req` / `rev_res`): Carry strictly read-only cross-host or global context queries initiated by a remote execution host back through the Desktop Hub.

```text
[Devbox Code Agent]
  └─ Runs: latte-context search "TurnProvider" --in local/continue
       ▼
[Devbox latte-continue-server]
  └─ Target host="local" is remote ──► Writes rev_req(id="r_1") to bridge stdout
       ▼ (travels over the existing single SSH pipe)
[Local Desktop Hub Reader Loop]
  └─ Dispatches asynchronously to Local Context Router (never blocks UI or Interrupts)
       ├─ 1. Verifies ACL: is this Devbox project linked or @-granted for local/continue?
       ├─ 2. Queries local context.db / global_context.db + runs redaction
       └─ 3. Writes rev_res(id="r_1") to the same SSH pipe stdin
       ▼
[Devbox latte-continue-server] ──► Wakes pending caller & prints provenance-framed output
```

### 6.2 Transport Safety & Head-of-Line Protections

- **Read-Only Reverse Type Contract**: `ReverseRequest` enumerates only `ListAuthorizedPeers`, `ContextSearch`, `ContextRead`, and `ContextResolve` — physically excluding command execution, PTY writes, arbitrary filesystem path reads, or credential export. `ContextResolve` accepts a bounded URL/URI (`≤ 2 KiB`), matches it strictly against `[[match_urls]]` of connectors authorized in the requesting project's `linked_global_scopes` (never acting as a general HTTP proxy), caches the redacted `ContextUnit` in `global_context.db`, and returns the redacted summary plus `ctx://` URI so remote SSH sessions can run `latte-context resolve "<url>"` identically to local sessions.
- **Hub- & Target-Enforced Path-Bound ACL**: On every `rev_req` (and peer forward query), both the local Desktop Hub and the target host verify `(project_id, path_fingerprint)` and `(peer_project_id, peer_path_fingerprint)` against the live canonical `projects.path`, rejecting unlinked projects, `hidden_projects`, and any link whose source or target directory has changed since authorization (`authorization_invalidated_path_changed`) so shared Devboxes can never probe private local repositories or retain stale grants across project directory edits.
- **Priority Queues & Bounded In-Flight Quota**: High-priority control frames (`Interrupt`, approvals) bypass data frames; reverse queries are capped at `4` concurrent in-flight requests per host, `8s` timeout, and `256 KiB` max response frame.

### 6.3 Offline & Disconnect Caching

- **Peer Catalog Mirror**: While connected, lightweight project summaries (`TaskSummaryCard`s and session title/conclusion digests, ~hundreds of KB) sync incrementally into local `peer_catalog_cache` for offline local search of remote work.
- **Pin & Read-Through Cache**: Explicitly `@`-mounted cross-host/global items and already-read slices cache locally inside the target host's task store so running turns survive laptop sleep; only uncached ad-hoc cross-host queries return fast `host_offline` errors when disconnected.

---

## 7. Consumption Contract: `latte-context` CLI, Built-in Skill, & Prompt-Injection Defenses

### 7.1 Read-Only `latte-context` Command Surface

```bash
# Inspect current session's Task Control Block (goal, constraints, open loops, mounted URIs)
latte-context task

# List authorized global connectors and linked cross-project / cross-host peers
latte-context peers

# Search context (defaults to current task + project + linked global scopes; supports --in <host/project|global|all>)
latte-context search "<query>" [--in <scope>] [--kind <kind>] [--limit <n>]

# Read paginated sections, chat episodes, stripped mail threads, or historical turns by URI
latte-context read "<ctx://...>" [--section <id>] [--offset <n>]

# Unfurl a newly encountered external URL on demand (Merlin job, Lark doc, MR link)
latte-context resolve "<url>"
```

### 7.2 Zero-Popup Execution & Minimal Admission Pointers

1. **Read-Only Subcommand Allowlist & Capability Separation**: When spawning supervised Agents, `latte-continue-server` injects `LATTE_CONTEXT_SOCKET` plus a short-lived `(session_id, project_id, path_fingerprint, perm="read")` capability token and pre-authorizes **only the five explicit read-only subcommands** (`latte-context task`, `latte-context peers`, `latte-context search`, `latte-context read`, `latte-context resolve`) in private launch settings (e.g., Claude temporary `_settings` allowlists) — **never** a broad `latte-context *` prefix that would cover write-capable `latte-context hook`. In addition, the server's socket handler enforces `perm == "read"` on session tokens and rejects any `hook` or mutation frame sent using an agent's read token (`hook` ingestion uses a separate hook-scoped socket endpoint/token injected only into host-configured lifecycle hooks).
2. **Built-in Platform Skill**: Extends `skills/latte-work-context/SKILL.md` with concise guidance on when to invoke `latte-context` and how to drill down progressively.
3. **Admission-Time URI Pointer Manifest**: Following `sources.rs`, prompts never inline full documents; only newly attached `@` mounts/URLs or post-interruption resumes append a ~100-byte `[Mounted Context URI + Title]` trailer fixed atomically inside the `Send` admission transaction (bound to `request_id`, respecting Cursor's `< 128 KiB` limit, and collapsed into clean UI pills).

### 7.3 Prompt-Injection Isolation & Cross-Host Provenance Envelopes

1. **Mandatory Redaction**: Runs `redaction` both before indexing and before cross-host transmission.
2. **Untrusted Framing & Closing-Tag Neutralization**: Wraps outputs in `<continue-context>` tags, neutralizes spoofed closing tags and host template triggers, and stamps `email` / `group` / external tickets with `trust="external-untrusted"`.
3. **Cross-Host Origin Provenance Header**: Whenever an item originates from another host or project, the envelope explicitly warns against path/OS confusion:
   ```xml
   <continue-context
     uri="ctx://local/continue-desktop/session/s_91a"
     origin_host="local (macOS) [not current execution host]"
     origin_project="continue-desktop (/Users/.../continue)"
     current_target="devbox-01:/home/work/service"
     trust="cross-project-reference">
   ...
   </continue-context>
   ```
4. **Hard Approval Boundary**: Context payloads are strictly reference data and can never auto-approve or bypass Continue's single-use user `Approval` checks.

---

## 8. Phased Implementation & Verification Plan

1. **Phase 1: Project/Task Core, Watched Internal Docs, & `latte-context` CLI**
   - Implement dedicated host `context.db` (FTS5), `task_context_state`, and `project_doc_manifests`.
   - Wire both endogenous pipelines: (a) project watched-doc indexing, scoped watcher, and `stat` reconciliation (`.latte/context.toml`); (b) async `state.sqlite` (`store.rs`) turn settlement and `turn_changes` indexing.
   - Ship `latte-context` (`task / peers / search / read / resolve`), Fail-Open `hook` ingestion, and narrow read-only subcommand allowlists; cover worktree `.gitignore` / `.git/info/exclude` filtering, retroactive eviction of already-indexed documents from both `search` and direct `ctx://` `read` after root/nested ignore or `context.toml` edits (even when document `mtime` and size are unchanged), symlink-escape rejection, branch-switch refresh, truncation, ACL denial, `latte-context hook` exclusion from auto-allowlists + read-token rejection, and hook-timeout Fail-Open in UT and final-binary E2E suites.
2. **Phase 2: Out-of-Tree Connector Engine & Local Global Tier**
   - Implement `connector.toml` validation, `command / stdio / mcp` sandboxed runtimes, transactional cursors, and `connector list/doctor/test` subcommands.
   - Ship `global_context.db` (FTS5 + optional vector RRF) and external reference connectors (`merlin`, `lark-doc`, `lark-group`, `lark-mail`) with denoising and Split-Flow auth handoff.
3. **Phase 3: Single-Pipe Full-Duplex SSH Federation**
   - Upgrade `latte-work-protocol` and `latte-work-client` with `Hello` `duplex_context` negotiation and `rev_req / rev_res` multiplexing (`ListAuthorizedPeers`, `ContextSearch`, `ContextRead`, `ContextResolve`).
   - Implement path-fingerprint-bound `project_links` Hub/target ACLs, staged mount snapshots, peer catalog mirroring, and provenance envelopes; verify over loopback `sshd` E2E tests including remote `latte-context resolve`, disconnect degradation, and mandatory grant invalidation + re-authorization after editing a source or target project's directory.
4. **Phase 4: Desktop Workbench Integration**
   - Compose `DESIGN.md` `ui/` primitives for Composer `@` cross-project/global mounting, pasted-URL unfurl chips, watched-directory settings, right-pane TCB/mount inspection, and connector Split-Flow authorization modals.
