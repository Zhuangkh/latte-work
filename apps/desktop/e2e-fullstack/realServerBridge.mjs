import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "../../..");

const CONTROL_METHODS = new Set([
  "open_agent_session",
  "close_agent_session",
  "confirm_side_writes_ended",
  "confirm_agent_closed",
  "update_project",
  "send",
  "send_queued",
  "resume_message_queue",
  "take_queued_message",
  "dispatch_queued_message",
  "reorder_message_queue",
  "edit_queued_message",
  "cancel_queued_message",
  "clear_message_queue",
  "approve",
  "answer_question",
  "cancel",
]);

const METADATA_METHODS = new Set([
  "skills",
  "skill_detail",
  "set_skill_state",
  "install_skill",
  "import_skill_files",
  "skill_info",
  "agent_commands",
  "agent_permissions",
  "models",
  "models_for_provider",
  "read_file",
  "subagent_transcript",
  "diff",
  "changes",
  "change_diff",
  "last_turn_changes",
  "git_repositories",
  "git_info",
  "git_commits",
  "git_review",
  "git_review_diff",
  "terminal_workdir",
]);

const SYNC_METHODS = new Set([
  "sync_session_states",
  "subscribe_host",
  "set_focus_session",
]);

const PROVIDER_CONFIG_METHODS = new Set([
  "send",
  "send_queued",
  "dispatch_queued_message",
  "resume_message_queue",
  "open_agent_session",
  "rename_session",
  "subagent_history",
]);

function laneForRequest(request) {
  if (request.method === "archive_session" && request.archived === true) {
    return "control";
  }
  if (CONTROL_METHODS.has(request.method)) return "control";
  if (METADATA_METHODS.has(request.method)) return "metadata";
  if (SYNC_METHODS.has(request.method)) return "sync";
  return "read";
}

function sanitizedEnv(overrides = {}) {
  const clean = { ...process.env };
  for (const key of Object.keys(clean)) {
    if (key.startsWith("GIT_")) {
      delete clean[key];
    }
  }
  delete clean.OPENCODE_CONFIG_CONTENT;
  return { ...clean, ...overrides };
}

function resolveServerBinary() {
  if (process.env.CONTINUE_SERVER_BIN) {
    return path.resolve(process.env.CONTINUE_SERVER_BIN);
  }
  const targetDir = process.env.CARGO_TARGET_DIR
    ? path.resolve(process.env.CARGO_TARGET_DIR)
    : path.join(REPO_ROOT, "target");
  const candidate = path.join(targetDir, "debug", "latte-continue-server");
  if (!fs.existsSync(candidate)) {
    throw new Error(
      `latte-continue-server binary not found at ${candidate}; build it first with \`cargo build -p continue-server --locked\``,
    );
  }
  return candidate;
}

class JsonLineLane {
  constructor(binary, stateDir, env) {
    this.child = spawn(binary, ["connect", "--state-dir", stateDir], {
      env,
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.stderr = "";
    this.closed = false;
    this.queue = Promise.resolve();
    this.pending = [];

    this.child.stderr.setEncoding("utf8");
    this.child.stderr.on("data", (chunk) => {
      this.stderr += chunk;
    });

    this.rl = readline.createInterface({ input: this.child.stdout });
    this.rl.on("line", (line) => {
      const waiter = this.pending.shift();
      if (!waiter) return;
      try {
        waiter.resolve(JSON.parse(line));
      } catch (error) {
        waiter.reject(
          new Error(`invalid JSON from latte-continue-server: ${line}`),
        );
      }
    });

    const failPending = (reason) => {
      this.closed = true;
      while (this.pending.length > 0) {
        this.pending.shift().reject(new Error(reason));
      }
    };
    this.child.on("error", (err) => failPending(err.message));
    this.child.on("exit", (code, signal) =>
      failPending(
        `HOST_CONNECTION_LOST:bridge exited (code=${code}, signal=${signal}): ${this.stderr.trim()}`,
      ),
    );
  }

  request(payload) {
    const task = this.queue.then(
      () =>
        new Promise((resolve, reject) => {
          if (this.closed) {
            reject(new Error("HOST_CONNECTION_LOST:bridge closed"));
            return;
          }
          this.pending.push({ resolve, reject });
          this.child.stdin.write(`${JSON.stringify(payload)}\n`, (err) => {
            if (!err) return;
            const idx = this.pending.findIndex((p) => p.resolve === resolve);
            if (idx >= 0) this.pending.splice(idx, 1);
            reject(new Error(`HOST_CONNECTION_LOST:${err.message}`));
          });
        }),
    );
    this.queue = task.catch(() => undefined);
    return task;
  }

  close() {
    this.closed = true;
    try {
      this.rl.close();
      this.child.stdin.end();
      this.child.kill("SIGTERM");
    } catch {
      /* Ignore already-exited bridge process. */
    }
  }
}

export class RealServerBridge {
  constructor({ binary, stateDir, homeDir, projectDir, daemon, env }) {
    this.binary = binary;
    this.stateDir = stateDir;
    this.homeDir = homeDir;
    this.projectDir = projectDir;
    this.daemon = daemon;
    this.env = env;
    this.lanes = new Map();
    this.hello = null;
  }

  static async start() {
    const binary = resolveServerBinary();
    // Keep stateDir short under /tmp so macOS Unix socket paths never exceed 104 bytes.
    const stateDir = fs.mkdtempSync("/tmp/ce-s-");
    const homeDir = fs.mkdtempSync("/tmp/ce-h-");
    const projectDir = fs.mkdtempSync("/tmp/ce-p-");
    const claudeConfigDir = path.join(stateDir, "claude-config");
    fs.mkdirSync(claudeConfigDir, { recursive: true });

    // Initialize a real Git repository in projectDir so Git review & files use real data.
    fs.writeFileSync(
      path.join(projectDir, "README.md"),
      "# Fullstack Project\nBaseline line.\n",
      "utf8",
    );
    const gitEnv = sanitizedEnv({
      HOME: homeDir,
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_CONFIG_GLOBAL: "/dev/null",
    });
    const git = (args) =>
      execFileSync("git", args, {
        cwd: projectDir,
        env: gitEnv,
        stdio: "ignore",
      });
    git(["init", "-q", "-b", "main"]);
    git(["config", "user.name", "Fullstack E2E"]);
    git(["config", "user.email", "fullstack@example.test"]);
    git(["add", "README.md"]);
    git(["-c", "commit.gpgsign=false", "commit", "-qm", "initial baseline"]);

    const fixtures = path.join(
      REPO_ROOT,
      "crates/continue-server/tests/fixtures",
    );
    const env = sanitizedEnv({
      HOME: homeDir,
      CLAUDE_CONFIG_DIR: claudeConfigDir,
      CONTINUE_AGENT_ENV: "inherit",
      CONTINUE_CLAUDE: path.join(fixtures, "claude.py"),
      CONTINUE_CODEX: path.join(fixtures, "codex.py"),
      CONTINUE_TRAEX: path.join(fixtures, "traex.py"),
      CONTINUE_OPENCODE: path.join(fixtures, "opencode.py"),
      CONTINUE_CURSOR: path.join(fixtures, "cursor.py"),
      CONTINUE_AGY: path.join(fixtures, "agy.py"),
    });

    const daemon = spawn(binary, ["serve", "--state-dir", stateDir], {
      env,
      stdio: "ignore",
    });

    const socketPath = path.join(stateDir, "control.sock");
    const deadline = Date.now() + 10_000;
    while (!fs.existsSync(socketPath)) {
      if (daemon.exitCode !== null) {
        throw new Error(
          `latte-continue-server exited early with code ${daemon.exitCode}`,
        );
      }
      if (Date.now() > deadline) {
        daemon.kill("SIGKILL");
        throw new Error(`timed out waiting for ${socketPath}`);
      }
      await new Promise((r) => setTimeout(r, 25));
    }

    const bridge = new RealServerBridge({
      binary,
      stateDir,
      homeDir,
      projectDir,
      daemon,
      env,
    });
    bridge.hello = await bridge.ensureLane("read").then((l) => l.hello);
    await bridge.request({
      method: "add_project",
      name: "fullstack-demo",
      path: projectDir,
    });
    return bridge;
  }

  async ensureLane(name) {
    let entry = this.lanes.get(name);
    if (entry && !entry.lane.closed) return entry;
    const lane = new JsonLineLane(this.binary, this.stateDir, this.env);
    const hello = await lane.request({ method: "hello", version: 1 });
    entry = { lane, hello };
    this.lanes.set(name, entry);
    return entry;
  }

  async request(payload) {
    const outgoing =
      PROVIDER_CONFIG_METHODS.has(payload.method) && payload.provider == null
        ? { ...payload, provider: { kind: "cli" } }
        : payload;
    const { lane } = await this.ensureLane(laneForRequest(outgoing));
    return lane.request(outgoing);
  }

  async install(page) {
    await page.exposeBinding(
      "__continueMockInvoke",
      async (_source, cmd, args = {}) => {
        try {
          return { ok: true, value: await this.handleInvoke(cmd, args) };
        } catch (cause) {
          return {
            ok: false,
            error: cause instanceof Error ? cause.message : String(cause),
          };
        }
      },
    );

    await page.addInitScript(() => {
      const callbacks = new Map();
      const listeners = new Map();
      let nextId = 1;

      function transformCallback(callback, once = false) {
        const id = nextId++;
        callbacks.set(id, (data) => {
          if (once) callbacks.delete(id);
          return callback?.(data);
        });
        return id;
      }

      function unregisterCallback(id) {
        callbacks.delete(id);
      }

      function runCallback(id, data) {
        callbacks.get(id)?.(data);
      }

      async function invoke(cmd, args = {}) {
        if (cmd === "plugin:event|listen") {
          const event = String(args.event ?? "");
          const handler = Number(args.handler);
          const list = listeners.get(event) ?? [];
          list.push(handler);
          listeners.set(event, list);
          return handler;
        }
        if (cmd === "plugin:event|unlisten") {
          const event = String(args.event ?? "");
          const id = Number(args.eventId ?? args.id);
          const list = listeners.get(event);
          if (list) {
            const idx = list.indexOf(id);
            if (idx >= 0) list.splice(idx, 1);
          }
          return null;
        }
        if (cmd === "plugin:event|emit") {
          const event = String(args.event ?? "");
          for (const handler of listeners.get(event) ?? []) {
            runCallback(handler, { event, id: handler, payload: args.payload });
          }
          return null;
        }
        const result = await window.__continueMockInvoke(cmd, args);
        if (!result.ok) throw result.error;
        return result.value;
      }

      Object.assign(window, {
        __TAURI_INTERNALS__: {
          invoke,
          transformCallback,
          unregisterCallback,
          runCallback,
          callbacks,
          metadata: {
            currentWindow: { label: "main" },
            currentWebview: { windowLabel: "main", label: "main" },
          },
        },
        __TAURI_EVENT_PLUGIN_INTERNALS__: {
          unregisterListener(_event, id) {
            unregisterCallback(id);
          },
        },
      });
    });
  }

  async handleInvoke(cmd, args) {
    if (cmd === "load_hosts") return [];
    if (cmd === "save_hosts") return [];
    if (cmd === "disconnect_host") return null;
    if (cmd === "choose_project_folder") return this.projectDir;
    if (cmd === "connect_host") {
      const { hello } = await this.ensureLane("read");
      // The Playwright bridge uses sequential JSON-line `connect` lanes without a native
      // push-event task, so advertise polling mode to the browser while keeping all other
      // real server capabilities (including incremental_sync and binary_base64) intact.
      return {
        ...hello,
        multiplexed_rpc: false,
        long_poll: false,
        event_stream: false,
      };
    }
    if (cmd === "provider_request" || cmd === "agent_providers") {
      return { kind: "providers", providers: [], bindings: [] };
    }
    if (cmd === "agent_environments") return {};
    if (cmd === "save_agent_environment") return args.environment ?? {};
    if (cmd === "host_request") {
      return this.request(args.request);
    }
    return { kind: "ok" };
  }

  readProjectFile(relativePath) {
    const full = path.join(this.projectDir, relativePath);
    return fs.existsSync(full) ? fs.readFileSync(full, "utf8") : null;
  }

  writeProjectFile(relativePath, content) {
    fs.writeFileSync(path.join(this.projectDir, relativePath), content, "utf8");
  }

  readStateFile(relativePath) {
    const full = path.join(this.stateDir, relativePath);
    return fs.existsSync(full) ? fs.readFileSync(full, "utf8") : null;
  }

  async close() {
    for (const { lane } of this.lanes.values()) {
      lane.close();
    }
    this.lanes.clear();

    if (this.daemon.exitCode === null) {
      this.daemon.kill("SIGTERM");
      const deadline = Date.now() + 5_000;
      while (this.daemon.exitCode === null && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 30));
      }
      if (this.daemon.exitCode === null) {
        this.daemon.kill("SIGKILL");
      }
    }

    for (const dir of [this.stateDir, this.homeDir, this.projectDir]) {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
}

export async function verifyGitEnvIsolation() {
  const callerRepo = fs.mkdtempSync("/tmp/ce-caller-");
  const cleanGitEnv = sanitizedEnv({
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: "/dev/null",
  });
  const callerGit = (args) =>
    execFileSync("git", args, {
      cwd: callerRepo,
      env: cleanGitEnv,
      encoding: "utf8",
    }).trim();

  const saved = {
    GIT_DIR: process.env.GIT_DIR,
    GIT_WORK_TREE: process.env.GIT_WORK_TREE,
    GIT_INDEX_FILE: process.env.GIT_INDEX_FILE,
    GIT_COMMON_DIR: process.env.GIT_COMMON_DIR,
  };
  let server = null;
  try {
    fs.writeFileSync(
      path.join(callerRepo, "caller.txt"),
      "untouched\n",
      "utf8",
    );
    callerGit(["init", "-q", "-b", "main"]);
    callerGit(["config", "user.name", "Caller"]);
    callerGit(["config", "user.email", "caller@example.test"]);
    callerGit(["add", "caller.txt"]);
    callerGit(["-c", "commit.gpgsign=false", "commit", "-qm", "caller base"]);
    const headBefore = callerGit(["rev-parse", "HEAD"]);

    process.env.GIT_DIR = path.join(callerRepo, ".git");
    process.env.GIT_WORK_TREE = callerRepo;
    process.env.GIT_INDEX_FILE = path.join(callerRepo, ".git", "index");
    process.env.GIT_COMMON_DIR = path.join(callerRepo, ".git");

    server = await RealServerBridge.start();

    const fixtureHead = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: server.projectDir,
      env: cleanGitEnv,
      encoding: "utf8",
    }).trim();

    return {
      callerHeadUnchanged: callerGit(["rev-parse", "HEAD"]) === headBefore,
      callerCommitCount: Number(callerGit(["rev-list", "--count", "HEAD"])),
      callerUserName: callerGit(["config", "--local", "user.name"]),
      callerStatus: callerGit(["status", "--short"]),
      fixtureHasDistinctHead:
        fixtureHead.length === 40 && fixtureHead !== headBefore,
    };
  } finally {
    for (const [key, val] of Object.entries(saved)) {
      if (val === undefined) delete process.env[key];
      else process.env[key] = val;
    }
    if (server) await server.close();
    fs.rmSync(callerRepo, { recursive: true, force: true });
  }
}
