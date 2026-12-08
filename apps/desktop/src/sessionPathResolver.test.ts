import { describe, expect, it } from "vitest";
import { referencePrompt } from "./referenceMessage";
import type { Event, EventKind, TurnChanges } from "./protocol";
import {
  buildSessionPathIndex,
  createSessionPathIndexReader,
  createSessionPathResolver,
  extractShellCdOutcome,
  type DirectoryProber,
  type DirectoryProbeResult,
} from "./sessionPathResolver";

function makeEvents(sessionId: string, ...items: EventKind[]): Event[] {
  return items.map((event, idx) => ({
    seq: idx + 1,
    session_id: sessionId,
    at: idx * 1000,
    event,
  }));
}

function mockFilesystem(
  tree: Record<string, Record<string, "file" | "dir">>,
): DirectoryProber {
  return async (dir: string): Promise<DirectoryProbeResult> => {
    const clean = dir.replace(/^\/+|\/+$/g, "");
    const folder = tree[clean];
    if (!folder) {
      return { missing: true, truncated: false, entries: new Map() };
    }
    return {
      missing: false,
      truncated: false,
      entries: new Map(Object.entries(folder)),
    };
  };
}

describe("sessionPathResolver", () => {
  it("extracts subshell and chained cd targets without leaking subshell cwd", () => {
    const subshells = extractShellCdOutcome(
      '(cd bench-a && make test) && (set -e && cd "bench b" && pytest)',
      { kind: "project", dir: "" },
      false,
      "/data00/projects/evaluation",
    );
    expect(subshells.visitedDirs).toEqual([
      { kind: "project", dir: "bench-a" },
      { kind: "project", dir: "bench b" },
    ]);
    expect(subshells.outerCwd).toEqual({ kind: "project", dir: "" });
    expect(subshells.changedOuterCwd).toBe(false);

    const chained = extractShellCdOutcome(
      "FOO=1 cd packages && pushd web/app && npm test",
      { kind: "project", dir: "" },
      false,
      "/repo",
    );
    expect(chained.visitedDirs).toEqual([
      { kind: "project", dir: "packages" },
      { kind: "project", dir: "packages/web/app" },
    ]);
    expect(chained.outerCwd).toEqual({
      kind: "project",
      dir: "packages/web/app",
    });
    expect(chained.changedOuterCwd).toBe(true);
  });

  it("resolves SHARE.md to the session cd subdirectory when missing at workspace root", async () => {
    const events = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: "整理结论" },
      {
        kind: "tool",
        id: "t1",
        name: "Bash",
        input: { command: "cd game-policy-bench && python3 summarize.py" },
      },
      { kind: "tool_result", id: "t1", content: "ok", is_error: false },
      { kind: "text", text: "现在 `SHARE.md` 只保留核心结论。" },
    );
    const index = buildSessionPathIndex(events, "/data00/projects/evaluation");
    const probeDir = mockFilesystem({
      "": { "README.md": "file", "game-policy-bench": "dir" },
      "game-policy-bench": { "SHARE.md": "file" },
    });
    const resolver = createSessionPathResolver({ index, probeDir });

    const resolved = await resolver.resolve(
      { kind: "projectPath", path: "SHARE.md", line: "12-20" },
      "s1:1",
    );
    expect(resolved).toEqual({
      kind: "projectPath",
      path: "game-policy-bench/SHARE.md",
      line: "12-20",
    });
  });

  it("keeps workspace-root files at the root even while cd is inside a subdirectory", async () => {
    const events = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: "跑子目录测试" },
      {
        kind: "tool",
        id: "t1",
        name: "Bash",
        input: { command: "(cd crates/latte-work-server && cargo test)" },
      },
      { kind: "tool_result", id: "t1", content: "ok", is_error: false },
    );
    const index = buildSessionPathIndex(events, "/repo");
    const probeDir = mockFilesystem({
      "": { Makefile: "file", crates: "dir" },
      "crates/latte-work-server": { "Cargo.toml": "file" },
    });
    const resolver = createSessionPathResolver({ index, probeDir });

    await expect(
      resolver.resolve({ kind: "projectPath", path: "Makefile" }, "s1:1"),
    ).resolves.toEqual({ kind: "projectPath", path: "Makefile" });
    await expect(
      resolver.resolve({ kind: "projectPath", path: "Cargo.toml" }, "s1:1"),
    ).resolves.toEqual({
      kind: "projectPath",
      path: "crates/latte-work-server/Cargo.toml",
    });
  });

  it("ignores failed cd tool calls and avoids double-prefixing already-scoped paths", async () => {
    const events = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: "检查目录" },
      {
        kind: "tool",
        id: "bad",
        name: "Bash",
        input: { command: "cd wrong-bench && ls" },
      },
      {
        kind: "tool_result",
        id: "bad",
        content: "No such file or directory",
        is_error: true,
      },
      {
        kind: "tool",
        id: "ok",
        name: "Bash",
        input: { command: "cd game-policy-bench && ls" },
      },
      { kind: "tool_result", id: "ok", content: "SHARE.md", is_error: false },
    );
    const index = buildSessionPathIndex(events, "/data00/projects/evaluation");
    const probeDir = mockFilesystem({
      "": { "wrong-bench": "dir", "game-policy-bench": "dir" },
      "wrong-bench": { "SHARE.md": "file" },
      "game-policy-bench": { "SHARE.md": "file" },
    });
    const resolver = createSessionPathResolver({ index, probeDir });

    await expect(
      resolver.resolve({ kind: "projectPath", path: "SHARE.md" }, "s1:1"),
    ).resolves.toEqual({
      kind: "projectPath",
      path: "game-policy-bench/SHARE.md",
    });

    await expect(
      resolver.resolve(
        { kind: "projectPath", path: "game-policy-bench/SHARE.md" },
        "s1:1",
      ),
    ).resolves.toEqual({
      kind: "projectPath",
      path: "game-policy-bench/SHARE.md",
    });
  });

  it("resolves synchronously and via disk from user @directory references, file edits, and shell/glob observations", async () => {
    const promptWithDir = referencePrompt("看下这个目录", [
      {
        name: "game-policy-bench",
        path: "/data00/projects/evaluation/game-policy-bench",
        directory: true,
        inlineOffset: 6,
      },
    ]);
    const events = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: promptWithDir },
      {
        kind: "tool",
        id: "e1",
        name: "Edit",
        input: {
          file_path: "/data00/projects/evaluation/game-policy-bench/SHARE.md",
        },
      },
      { kind: "tool_result", id: "e1", content: "updated", is_error: false },
      {
        kind: "tool",
        id: "g1",
        name: "Glob",
        input: { pattern: "**/NOTES.md" },
      },
      {
        kind: "tool_result",
        id: "g1",
        content: "/data00/projects/evaluation/other-bench/NOTES.md\n",
        is_error: false,
      },
    );
    const index = buildSessionPathIndex(events, "/data00/projects/evaluation");
    const probeDir = mockFilesystem({
      "": { "game-policy-bench": "dir", "other-bench": "dir" },
      "game-policy-bench": { "SHARE.md": "file", "DESIGN.md": "file" },
      "other-bench": { "NOTES.md": "file" },
    });
    const resolver = createSessionPathResolver({ index, probeDir });

    // Explicitly edited file resolves immediately even on synchronous lookup.
    expect(
      resolver.resolveSync({ kind: "projectPath", path: "SHARE.md" }, "s1:1"),
    ).toEqual({
      kind: "projectPath",
      path: "game-policy-bench/SHARE.md",
    });

    // Unedited sibling inside the @directory resolves via disk verification.
    await expect(
      resolver.resolve({ kind: "projectPath", path: "DESIGN.md" }, "s1:1"),
    ).resolves.toEqual({
      kind: "projectPath",
      path: "game-policy-bench/DESIGN.md",
    });

    // Path observed in Glob output resolves via disk verification.
    await expect(
      resolver.resolve({ kind: "projectPath", path: "NOTES.md" }, "s1:1"),
    ).resolves.toEqual({
      kind: "projectPath",
      path: "other-bench/NOTES.md",
    });
  });

  it("scopes cd resolution per turn and breaks root vs subdir ties using turn evidence", async () => {
    const events = makeEvents(
      "s1",
      // Turn 1 (`s1:1`): works in bench-a
      { kind: "user", request_id: "r1", text: "先看 bench-a" },
      {
        kind: "tool",
        id: "t1",
        name: "Bash",
        input: { command: "(cd bench-a && ls)" },
      },
      { kind: "tool_result", id: "t1", content: "SHARE.md", is_error: false },
      { kind: "text", text: "见 `SHARE.md` 与 `README.md`。" },
      // Turn 2 (`s1:5`): works in bench-b, explicitly reads root README.md
      { kind: "user", request_id: "r2", text: "再看 bench-b 和根 README" },
      {
        kind: "tool",
        id: "t2",
        name: "Bash",
        input: { command: "(cd bench-b && ls)" },
      },
      { kind: "tool_result", id: "t2", content: "SHARE.md", is_error: false },
      {
        kind: "tool",
        id: "t3",
        name: "Read",
        input: { file_path: "/repo/README.md" },
      },
      { kind: "tool_result", id: "t3", content: "# Root", is_error: false },
      { kind: "text", text: "见 `SHARE.md` 与 `README.md`。" },
    );
    const index = buildSessionPathIndex(events, "/repo");
    const probeDir = mockFilesystem({
      "": { "README.md": "file", "bench-a": "dir", "bench-b": "dir" },
      "bench-a": { "SHARE.md": "file", "README.md": "file" },
      "bench-b": { "SHARE.md": "file", "README.md": "file" },
    });
    const resolver = createSessionPathResolver({ index, probeDir });

    await expect(
      resolver.resolve({ kind: "projectPath", path: "SHARE.md" }, "s1:1"),
    ).resolves.toEqual({ kind: "projectPath", path: "bench-a/SHARE.md" });
    await expect(
      resolver.resolve({ kind: "projectPath", path: "README.md" }, "s1:1"),
    ).resolves.toEqual({ kind: "projectPath", path: "bench-a/README.md" });

    await expect(
      resolver.resolve({ kind: "projectPath", path: "SHARE.md" }, "s1:5"),
    ).resolves.toEqual({ kind: "projectPath", path: "bench-b/SHARE.md" });
    await expect(
      resolver.resolve({ kind: "projectPath", path: "README.md" }, "s1:5"),
    ).resolves.toEqual({ kind: "projectPath", path: "README.md" });
  });

  it("supports external worktree cd outside projectRoot, ExitWorktree reset,parent fallback, and streaming index reuse", async () => {
    const reader = createSessionPathIndexReader();
    const baseEvents = makeEvents(
      "parent",
      { kind: "user", request_id: "r1", text: "切到外部 worktree" },
      {
        kind: "tool",
        id: "w1",
        name: "Bash",
        input: { command: "cd ../.oh-my-code/worktree/continue/feat && make" },
      },
      { kind: "tool_result", id: "w1", content: "ok", is_error: false },
    );
    const index1 = reader(baseEvents, "/workspace/continue");
    const streamingEvents: Event[] = [
      ...baseEvents,
      {
        seq: 4,
        session_id: "parent",
        at: 4000,
        event: { kind: "text", text: "正在整理 `SHARE.md`…" },
      },
      {
        seq: 5,
        session_id: "parent",
        at: 5000,
        event: { kind: "state", status: "completed", message: null },
      },
    ];
    // Pure text/state deltas reuse the exact SessionPathIndex object reference.
    const index2 = reader(streamingEvents, "/workspace/continue");
    expect(index2).toBe(index1);

    const probeDir = mockFilesystem({
      "": { "Cargo.toml": "file" },
    });
    const resolver = createSessionPathResolver({
      index: index2,
      probeDir,
    });
    await expect(
      resolver.resolve({ kind: "projectPath", path: "SHARE.md" }, "parent:1"),
    ).resolves.toEqual({
      kind: "externalPath",
      path: "/workspace/.oh-my-code/worktree/continue/feat/SHARE.md",
    });

    // Side chat inherits parent cd context via fallbackIndex when its own transcript has none.
    const sideIndex = buildSessionPathIndex(
      makeEvents("side", { kind: "user", request_id: "s1", text: "解释一下" }),
      "/data00/projects/evaluation",
    );
    const parentSubdirIndex = buildSessionPathIndex(
      makeEvents(
        "parent2",
        { kind: "user", request_id: "p1", text: "进入子目录" },
        {
          kind: "tool",
          id: "p-cd",
          name: "EnterWorktree",
          input: { name: "feat-branch" },
        },
        { kind: "tool_result", id: "p-cd", content: "ok", is_error: false },
      ),
      "/data00/projects/evaluation",
    );
    const sideResolver = createSessionPathResolver({
      index: sideIndex,
      fallbackIndex: parentSubdirIndex,
      probeDir: mockFilesystem({
        "": { ".claude": "dir" },
        ".claude/worktrees/feat-branch": { "SHARE.md": "file" },
      }),
    });
    await expect(
      sideResolver.resolve({ kind: "projectPath", path: "SHARE.md" }, "side:1"),
    ).resolves.toEqual({
      kind: "projectPath",
      path: ".claude/worktrees/feat-branch/SHARE.md",
    });

    // ExitWorktree resets active turn preference back to workspace root when both exist.
    const exitedIndex = buildSessionPathIndex(
      makeEvents(
        "s3",
        { kind: "user", request_id: "r3", text: "退出 worktree" },
        {
          kind: "tool",
          id: "enter",
          name: "EnterWorktree",
          input: { name: "feat-branch" },
        },
        { kind: "tool_result", id: "enter", content: "ok", is_error: false },
        {
          kind: "tool",
          id: "exit",
          name: "ExitWorktree",
          input: {},
        },
        { kind: "tool_result", id: "exit", content: "ok", is_error: false },
      ),
      "/data00/projects/evaluation",
    );
    const exitedResolver = createSessionPathResolver({
      index: exitedIndex,
      probeDir: mockFilesystem({
        "": { "README.md": "file" },
        ".claude/worktrees/feat-branch": { "README.md": "file" },
      }),
    });
    await expect(
      exitedResolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "s3:1",
      ),
    ).resolves.toEqual({ kind: "projectPath", path: "README.md" });
  });

  it("keeps historical turn link targets immutable after later turns read subdirectory files", async () => {
    const turn1Events = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: "看根目录文档" },
      { kind: "text", text: "请先看 `README.md`。" },
    );
    const probeDir = mockFilesystem({
      "": { "README.md": "file", site: "dir" },
      site: { "README.md": "file" },
    });

    const resolverAtTurn1 = createSessionPathResolver({
      index: buildSessionPathIndex(turn1Events, "/repo"),
      probeDir,
    });
    expect(
      await resolverAtTurn1.resolve(
        { kind: "projectPath", path: "README.md" },
        "s1:1",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });

    // Turn 2 (`s1:3`) reads `site/README.md` and enters `site`.
    const afterTurn2Events: Event[] = [
      ...turn1Events,
      {
        seq: 3,
        session_id: "s1",
        at: 3000,
        event: { kind: "user", request_id: "r2", text: "现在看站点文档" },
      },
      {
        seq: 4,
        session_id: "s1",
        at: 4000,
        event: {
          kind: "tool",
          id: "read-site",
          name: "Read",
          input: { file_path: "/repo/site/README.md" },
        },
      },
      {
        seq: 5,
        session_id: "s1",
        at: 5000,
        event: {
          kind: "tool_result",
          id: "read-site",
          content: "# Site",
          is_error: false,
        },
      },
      {
        seq: 6,
        session_id: "s1",
        at: 6000,
        event: { kind: "text", text: "站点说明在 `README.md`。" },
      },
    ];

    const resolverAfterTurn2 = createSessionPathResolver({
      index: buildSessionPathIndex(afterTurn2Events, "/repo"),
      probeDir,
    });

    // Historical Turn 1 (`s1:1`) MUST still resolve `README.md` to root `README.md`.
    expect(
      resolverAfterTurn2.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "s1:1",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await resolverAfterTurn2.resolve(
        { kind: "projectPath", path: "README.md" },
        "s1:1",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });

    // Also verify async candidate path when Turn 1 passively observed `site/README.md`
    // in Glob output (activeInTurn=false, untouched) before Turn 2 read `site/README.md`.
    const observedTurn1Events = makeEvents(
      "s2",
      { kind: "user", request_id: "r1", text: "列出文档" },
      {
        kind: "tool",
        id: "g1",
        name: "Glob",
        input: { pattern: "**/README.md" },
      },
      {
        kind: "tool_result",
        id: "g1",
        content: "/repo/README.md\n/repo/site/README.md\n",
        is_error: false,
      },
      { kind: "text", text: "主入口见 `README.md`。" },
      { kind: "user", request_id: "r2", text: "读取站点说明" },
      {
        kind: "tool",
        id: "r-site",
        name: "Read",
        input: { file_path: "/repo/site/README.md" },
      },
      {
        kind: "tool_result",
        id: "r-site",
        content: "# Site",
        is_error: false,
      },
    );
    const observedResolver = createSessionPathResolver({
      index: buildSessionPathIndex(observedTurn1Events, "/repo"),
      probeDir,
    });
    expect(
      await observedResolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "s2:1",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await observedResolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "s2:5",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });

    // Turn 2 (`s1:3`) resolves its own `README.md` to `site/README.md`.
    expect(
      resolverAfterTurn2.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "s1:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
    expect(
      await resolverAfterTurn2.resolve(
        { kind: "projectPath", path: "README.md" },
        "s1:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
  });

  it("honors explicit projectRoot cwd on shell commands over earlier cd subdirectories", async () => {
    const events = makeEvents(
      "s1",
      // Turn 1 (`s1:1`): `cd site` and edits `site/README.md`
      { kind: "user", request_id: "r1", text: "进入 site" },
      {
        kind: "tool",
        id: "t1",
        name: "Bash",
        input: { command: "cd site && ls" },
      },
      {
        kind: "tool_result",
        id: "t1",
        content: "README.md\n",
        is_error: false,
      },
      {
        kind: "tool",
        id: "t2",
        name: "Edit",
        input: { file_path: "README.md" },
      },
      { kind: "tool_result", id: "t2", content: "edited", is_error: false },
      // Turn 2 (`s1:6`): runs `cat README.md` with explicit `cwd: "/repo"`
      { kind: "user", request_id: "r2", text: "回到根目录看 README" },
      {
        kind: "tool",
        id: "t3",
        name: "Bash",
        input: { command: "cat README.md", cwd: "/repo" },
      },
      {
        kind: "tool_result",
        id: "t3",
        content: "# Root README\n",
        is_error: false,
      },
      { kind: "text", text: "根目录的 `README.md` 已核对。" },
    );

    const index = buildSessionPathIndex(events, "/repo");
    const probeDir = mockFilesystem({
      "": { "README.md": "file", site: "dir" },
      site: { "README.md": "file" },
    });
    const resolver = createSessionPathResolver({ index, probeDir });

    await expect(
      resolver.resolve({ kind: "projectPath", path: "README.md" }, "s1:1"),
    ).resolves.toEqual({ kind: "projectPath", path: "site/README.md" });

    expect(
      resolver.resolveSync({ kind: "projectPath", path: "README.md" }, "s1:6"),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    await expect(
      resolver.resolve({ kind: "projectPath", path: "README.md" }, "s1:6"),
    ).resolves.toEqual({ kind: "projectPath", path: "README.md" });
  });

  it("ignores unexecuted conditional cd branches while preserving abort-guarded cd", async () => {
    for (const cmd of [
      "true || cd site",
      "true || (cd site && ls)",
      "[ -d site ] && cd site || true",
      "false && cd site",
      "if [ -d site ]; then cd site; fi",
      "cd site | cat",
      "cd site &",
    ]) {
      const outcome = extractShellCdOutcome(
        cmd,
        { kind: "project", dir: "" },
        false,
        "/repo",
      );
      expect(outcome.visitedDirs, `command: ${cmd}`).toEqual([]);
      expect(outcome.changedOuterCwd, `command: ${cmd}`).toBe(false);
    }

    const abortGuarded = extractShellCdOutcome(
      "cd site || exit 1",
      { kind: "project", dir: "" },
      false,
      "/repo",
    );
    expect(abortGuarded.visitedDirs).toEqual([
      { kind: "project", dir: "site" },
    ]);
    expect(abortGuarded.outerCwd).toEqual({ kind: "project", dir: "site" });
    expect(abortGuarded.changedOuterCwd).toBe(true);

    const events = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: "测试条件分支" },
      {
        kind: "tool",
        id: "t1",
        name: "Bash",
        input: { command: "true || cd site" },
      },
      { kind: "tool_result", id: "t1", content: "", is_error: false },
      { kind: "text", text: "查看 `README.md`。" },
    );
    const resolver = createSessionPathResolver({
      index: buildSessionPathIndex(events, "/repo"),
      probeDir: mockFilesystem({
        "": { "README.md": "file", site: "dir" },
        site: { "README.md": "file" },
      }),
    });
    expect(
      await resolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "s1:1",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
  });

  it("bounds parent-session fallback evidence to each side-chat turn so later parent reads never flip old side-chat links", async () => {
    const probeDir = mockFilesystem({
      "": { "README.md": "file", site: "dir" },
      site: { "README.md": "file" },
    });

    const parentInitial: Event[] = [
      {
        seq: 1,
        session_id: "parent",
        at: 1000,
        event: { kind: "user", request_id: "p1", text: "初始化" },
      },
    ];
    const sideTurn1: Event[] = [
      {
        seq: 2,
        session_id: "side",
        at: 2000,
        event: { kind: "user", request_id: "s1", text: "总结根目录文档" },
      },
      {
        seq: 3,
        session_id: "side",
        at: 2100,
        event: { kind: "text", text: "请阅读 `README.md`。" },
      },
    ];

    // Before parent touches `site/README.md`, side-chat turn 1 resolves `README.md` to root.
    const beforeParentRead = createSessionPathResolver({
      index: buildSessionPathIndex(sideTurn1, "/repo"),
      fallbackIndex: buildSessionPathIndex(parentInitial, "/repo"),
      probeDir,
    });
    expect(
      beforeParentRead.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:2",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await beforeParentRead.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:2",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });

    // Parent subsequently reads `site/README.md` without changing side-chat messages or disk.
    const parentAfterRead: Event[] = [
      ...parentInitial,
      {
        seq: 4,
        session_id: "parent",
        at: 3000,
        event: { kind: "user", request_id: "p2", text: "读取站点说明" },
      },
      {
        seq: 5,
        session_id: "parent",
        at: 3100,
        event: {
          kind: "tool",
          id: "parent-read-site",
          name: "Read",
          input: { file_path: "/repo/site/README.md" },
        },
      },
      {
        seq: 6,
        session_id: "parent",
        at: 3200,
        event: {
          kind: "tool_result",
          id: "parent-read-site",
          content: "# Site README",
          is_error: false,
        },
      },
    ];

    // Even on a fresh resolver (no warm cache) and both with/without explicit turnKey,
    // side-chat turn 1 (`side:2`) MUST stay anchored to root `README.md`.
    const afterParentRead = createSessionPathResolver({
      index: buildSessionPathIndex(sideTurn1, "/repo"),
      fallbackIndex: buildSessionPathIndex(parentAfterRead, "/repo"),
      probeDir,
    });
    expect(
      afterParentRead.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:2",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await afterParentRead.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:2",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });

    // A later side-chat turn 2 (`side:7`) started AFTER parent read `site/README.md`
    // can see parent's `site/README.md` while turn 1 (`side:2`) remains at root `README.md`.
    const sideTurn1And2: Event[] = [
      ...sideTurn1,
      {
        seq: 7,
        session_id: "side",
        at: 4000,
        event: { kind: "user", request_id: "s2", text: "那刚才读的那份呢" },
      },
      {
        seq: 8,
        session_id: "side",
        at: 4100,
        event: { kind: "text", text: "站点说明在 `README.md`。" },
      },
    ];
    const multiTurnResolver = createSessionPathResolver({
      index: buildSessionPathIndex(sideTurn1And2, "/repo"),
      fallbackIndex: buildSessionPathIndex(parentAfterRead, "/repo"),
      probeDir,
    });
    expect(
      multiTurnResolver.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:2",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await multiTurnResolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:2",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      multiTurnResolver.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:7",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
    expect(
      await multiTurnResolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:7",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
  });

  it("keeps side-chat links stable when an earlier parent read fails or resolves after the side-turn cutoff", async () => {
    const probeDir = mockFilesystem({
      "": { "README.md": "file", site: "dir" },
      site: { "README.md": "file" },
    });

    const parentInFlight: Event[] = [
      {
        seq: 1,
        session_id: "parent",
        at: 1000,
        event: { kind: "user", request_id: "p1", text: "检查站点说明" },
      },
      {
        seq: 2,
        session_id: "parent",
        at: 1100,
        event: {
          kind: "tool",
          id: "parent-read-site",
          name: "Read",
          input: { file_path: "/repo/site/README.md" },
        },
      },
    ];

    const sideTurn1: Event[] = [
      {
        seq: 3,
        session_id: "side",
        at: 2000,
        event: { kind: "user", request_id: "s1", text: "现在在读哪个文件" },
      },
      {
        seq: 4,
        session_id: "side",
        at: 2100,
        event: { kind: "text", text: "正在查看 `README.md`。" },
      },
    ];
    const cutoffs = new Map([["side:3", { maxSeq: 2 }]]);

    const beforeFailure = createSessionPathResolver({
      index: buildSessionPathIndex(sideTurn1, "/repo"),
      fallbackIndex: buildSessionPathIndex(parentInFlight, "/repo"),
      fallbackCutoffs: cutoffs,
      probeDir,
    });
    expect(
      beforeFailure.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
    expect(
      await beforeFailure.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });

    // Append ONLY a late failure receipt on the parent session (`seq: 5 > maxSeq`),
    // keeping side-chat messages, `fallbackCutoffs`, and disk contents unchanged.
    const parentAfterLateFailure: Event[] = [
      ...parentInFlight,
      {
        seq: 5,
        session_id: "parent",
        at: 3000,
        event: {
          kind: "tool_result",
          id: "parent-read-site",
          content: "Error: ENOENT",
          is_error: true,
        },
      },
    ];

    const afterLateFailure = createSessionPathResolver({
      index: buildSessionPathIndex(sideTurn1, "/repo"),
      fallbackIndex: buildSessionPathIndex(parentAfterLateFailure, "/repo"),
      fallbackCutoffs: cutoffs,
      probeDir,
    });
    expect(
      afterLateFailure.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
    expect(
      await afterLateFailure.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });

    // Even without explicit `fallbackCutoffs` (e.g. after reloading persisted history),
    // timestamp/seq cutoffs preserve `site/README.md` for turn 1 while turn 2 sees the failure.
    const sideTurn1And2: Event[] = [
      ...sideTurn1,
      {
        seq: 6,
        session_id: "side",
        at: 4000,
        event: { kind: "user", request_id: "s2", text: "读取失败之后呢" },
      },
      {
        seq: 7,
        session_id: "side",
        at: 4100,
        event: { kind: "text", text: "回退到了 `README.md`。" },
      },
    ];
    const reloaded = createSessionPathResolver({
      index: buildSessionPathIndex(sideTurn1And2, "/repo"),
      fallbackIndex: buildSessionPathIndex(parentAfterLateFailure, "/repo"),
      probeDir,
    });
    expect(
      reloaded.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
    expect(
      await reloaded.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:3",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
    expect(
      reloaded.resolveSync(
        { kind: "projectPath", path: "README.md" },
        "side:6",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await reloaded.resolve(
        { kind: "projectPath", path: "README.md" },
        "side:6",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
  });

  it("aligns autonomous turn keys with TurnTranscript so later directory changes do not hijack earlier report links", async () => {
    const probeDir = mockFilesystem({
      "": { "README.md": "file", site: "dir" },
      site: { "README.md": "file" },
    });
    const reader = createSessionPathIndexReader();

    const turn0 = makeEvents(
      "s1",
      { kind: "user", request_id: "r1", text: "开始监控" },
      { kind: "text", text: "已开启定时汇报" },
      { kind: "state", status: "completed", message: null },
    );
    const afterTurn0 = reader(turn0, "/repo");

    // Autonomous run starts at `state("running")` (seq 4), reads root README.md, and completes.
    const autonomousStart: Event[] = [
      ...turn0,
      {
        seq: 4,
        session_id: "s1",
        at: 10_000,
        event: { kind: "state", status: "running", message: null },
      },
    ];
    const afterAutoStart = reader(autonomousStart, "/repo");
    expect(afterAutoStart).not.toBe(afterTurn0);
    expect(afterAutoStart.turns.has("s1:4")).toBe(true);

    const allEvents: Event[] = [
      ...autonomousStart,
      {
        seq: 5,
        session_id: "s1",
        at: 11_000,
        event: {
          kind: "tool",
          id: "t-auto-read",
          name: "Read",
          input: { file_path: "README.md" },
        },
      },
      {
        seq: 6,
        session_id: "s1",
        at: 12_000,
        event: {
          kind: "tool_result",
          id: "t-auto-read",
          content: "# Root README",
          is_error: false,
        },
      },
      {
        seq: 7,
        session_id: "s1",
        at: 13_000,
        event: { kind: "text", text: "进度汇报见 `README.md`" },
      },
      {
        seq: 8,
        session_id: "s1",
        at: 14_000,
        event: { kind: "state", status: "completed", message: null },
      },
      {
        seq: 9,
        session_id: "s1",
        at: 20_000,
        event: { kind: "user", request_id: "r2", text: "切到 site 看下" },
      },
      {
        seq: 10,
        session_id: "s1",
        at: 21_000,
        event: {
          kind: "tool",
          id: "t-cd-site",
          name: "Bash",
          input: { command: "cd site && ls" },
        },
      },
      {
        seq: 11,
        session_id: "s1",
        at: 22_000,
        event: {
          kind: "tool_result",
          id: "t-cd-site",
          content: "README.md",
          is_error: false,
        },
      },
      {
        seq: 12,
        session_id: "s1",
        at: 23_000,
        event: { kind: "text", text: "见 `README.md`" },
      },
      {
        seq: 13,
        session_id: "s1",
        at: 24_000,
        event: { kind: "state", status: "completed", message: null },
      },
    ];

    const index = reader(allEvents, "/repo");
    expect(index.turnOrder).toEqual(["s1:1", "s1:4", "s1:9"]);
    expect(index.turns.has("s1:4")).toBe(true);
    const resolver = createSessionPathResolver({ index, probeDir });

    expect(
      resolver.resolveSync({ kind: "projectPath", path: "README.md" }, "s1:4"),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await resolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "s1:4",
      ),
    ).toEqual({ kind: "projectPath", path: "README.md" });
    expect(
      await resolver.resolve(
        { kind: "projectPath", path: "README.md" },
        "s1:9",
      ),
    ).toEqual({ kind: "projectPath", path: "site/README.md" });
  });

  it("does not attribute a cross-turn undo turn_changes snapshot to a later autonomous report", async () => {
    const probeDir = mockFilesystem({
      "": { site: "dir", docs: "dir" },
      site: { "index.md": "file" },
      docs: { "index.md": "file" },
    });
    const turn0Changes: TurnChanges = {
      request_id: "r1",
      summary: {
        entries: [
          {
            path: "site/index.md",
            status: "M",
            added: 2,
            removed: 1,
          },
        ],
        added: 2,
        removed: 1,
        binary_files: 0,
        truncated: false,
        unavailable: null,
        baseline_at: 1_000,
      },
      interrupted: false,
      background_pending: false,
      undo: "ready",
    };
    const beforeUndo: Event[] = [
      {
        seq: 1,
        session_id: "s1",
        at: 1_000,
        event: { kind: "user", request_id: "r1", text: "修改 site/index.md" },
      },
      {
        seq: 2,
        session_id: "s1",
        at: 2_000,
        event: { kind: "text", text: "已修改 `index.md`" },
      },
      {
        seq: 3,
        session_id: "s1",
        at: 3_000,
        event: { kind: "turn_changes", changes: turn0Changes },
      },
      {
        seq: 4,
        session_id: "s1",
        at: 4_000,
        event: { kind: "state", status: "completed", message: null },
      },
      {
        seq: 5,
        session_id: "s1",
        at: 10_000,
        event: { kind: "state", status: "running", message: null },
      },
      {
        seq: 6,
        session_id: "s1",
        at: 11_000,
        event: {
          kind: "tool",
          id: "t-docs-read",
          name: "Read",
          input: { file_path: "docs/index.md" },
        },
      },
      {
        seq: 7,
        session_id: "s1",
        at: 12_000,
        event: {
          kind: "tool_result",
          id: "t-docs-read",
          content: "# Docs Index",
          is_error: false,
        },
      },
      {
        seq: 8,
        session_id: "s1",
        at: 13_000,
        event: { kind: "text", text: "自动报告见 `index.md`" },
      },
      {
        seq: 9,
        session_id: "s1",
        at: 14_000,
        event: { kind: "state", status: "completed", message: null },
      },
    ];
    const reader = createSessionPathIndexReader();
    const resolverBefore = createSessionPathResolver({
      index: reader(beforeUndo, "/repo"),
      probeDir,
    });
    expect(
      await resolverBefore.resolve(
        { kind: "projectPath", path: "index.md" },
        "s1:5",
      ),
    ).toEqual({ kind: "projectPath", path: "docs/index.md" });

    // Undoing `r1` appends `unknown` then `reverted` `turn_changes` snapshots
    // after the autonomous turn (matching `UndoTurnChanges` on the server).
    const afterUndoUnknown: Event[] = [
      ...beforeUndo,
      {
        seq: 10,
        session_id: "s1",
        at: 19_000,
        event: {
          kind: "turn_changes",
          changes: { ...turn0Changes, undo: "unknown" },
        },
      },
    ];
    const afterUndo: Event[] = [
      ...afterUndoUnknown,
      {
        seq: 11,
        session_id: "s1",
        at: 20_000,
        event: {
          kind: "turn_changes",
          changes: { ...turn0Changes, undo: "reverted" },
        },
      },
    ];
    const resolverLive = createSessionPathResolver({
      index: reader(afterUndo, "/repo"),
      probeDir,
    });
    const resolverReopened = createSessionPathResolver({
      index: buildSessionPathIndex(afterUndo, "/repo"),
      probeDir,
    });

    for (const resolver of [resolverLive, resolverReopened]) {
      expect(
        await resolver.resolve(
          { kind: "projectPath", path: "index.md" },
          "s1:5",
        ),
      ).toEqual({ kind: "projectPath", path: "docs/index.md" });
      expect(
        await resolver.resolve(
          { kind: "projectPath", path: "index.md" },
          "s1:1",
        ),
      ).toEqual({ kind: "projectPath", path: "site/index.md" });
    }

    // Paginated tail starting at the autonomous turn (missing Turn 0's `ready`,
    // so `unknown` is `firstSeq` on this page) must keep `docs/index.md` for
    // both completed undo (`unknown` + `reverted`) and failed undo (`unknown` only).
    for (const paginatedSlice of [
      afterUndo.slice(4),
      afterUndoUnknown.slice(4),
    ]) {
      const resolverPaginated = createSessionPathResolver({
        index: buildSessionPathIndex(paginatedSlice, "/repo"),
        probeDir,
      });
      expect(
        await resolverPaginated.resolve(
          { kind: "projectPath", path: "index.md" },
          "s1:5",
        ),
      ).toEqual({ kind: "projectPath", path: "docs/index.md" });
    }
  });
});

it("resolves drive-letter paths against a Windows project without crossing drive boundaries", async () => {
  const { resolveDirectoryAgainst } = await import("./sessionPathResolver");
  const root = { kind: "project", dir: "" } as const;
  expect(
    resolveDirectoryAgainst(root, "c:\\WORK\\app\\src", "C:/work/app"),
  ).toEqual({ kind: "project", dir: "src" });
  expect(resolveDirectoryAgainst(root, "lib\\..\\src", "C:/work/app")).toEqual({
    kind: "project",
    dir: "src",
  });
  expect(resolveDirectoryAgainst(root, "D:/src", "C:/work/app")).toEqual({
    kind: "external",
    dir: "D:/src",
  });
});
