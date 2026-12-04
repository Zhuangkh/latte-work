// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useSubagents } from "./useSubagents";
import type { Event, Subagent } from "./protocol";
const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({ request: mocks.request, message: String }));
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  mocks.request.mockReset();
});
const task: Subagent = {
  id: "child",
  native_id: "child",
  title: "检查",
  tool_use_id: null,
  status: "running",
  summary: null,
  last_tool: null,
  started_at: 1,
  updated_at: 1,
};
it("ignores late snapshots after host/session switching and marks disconnected live evidence unknown", async () => {
  let first!: (value: unknown) => void;
  mocks.request
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          first = resolve;
        }),
    )
    .mockResolvedValue({ kind: "subagents", tasks: [task], truncated: false });
  const hook = renderHook(
    ({ host, session, connected }) =>
      useSubagents(host, session, connected, []),
    { initialProps: { host: "local", session: "one", connected: true } },
  );
  hook.rerender({ host: "remote", session: "two", connected: true });
  await act(async () => {});
  expect(hook.result.current.tasks[0].id).toBe("child");
  await act(async () =>
    first({
      kind: "subagents",
      tasks: [{ ...task, id: "stale" }],
      truncated: false,
    }),
  );
  expect(hook.result.current.tasks[0].id).toBe("child");
  hook.rerender({ host: "remote", session: "two", connected: false });
  expect(hook.result.current.tasks[0].status).toBe("unknown");
  expect(mocks.request).toHaveBeenCalledTimes(2);
});

it("refreshes a visible list without parent events, stops periodic reads when hidden, and resumes immediately", async () => {
  vi.useFakeTimers();
  mocks.request
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: [task],
      truncated: false,
    })
    .mockResolvedValue({
      kind: "subagents",
      tasks: [{ ...task, status: "completed" }],
      truncated: false,
    });
  const hook = renderHook(
    ({ visible }) => useSubagents("local", "s", true, [], 0, visible),
    { initialProps: { visible: true } },
  );
  await act(async () => {});
  expect(hook.result.current.tasks[0].status).toBe("running");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(650);
  });
  expect(hook.result.current.tasks[0].status).toBe("completed");
  hook.rerender({ visible: false });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10000);
  });
  expect(mocks.request).toHaveBeenCalledTimes(2);
  hook.rerender({ visible: true });
  await act(async () => {});
  expect(mocks.request).toHaveBeenCalledTimes(3);
});
it("queues event refreshes behind a slow snapshot, and fences old connection snapshots", async () => {
  let resolve!: (v: unknown) => void;
  mocks.request
    .mockImplementationOnce(
      () =>
        new Promise((r) => {
          resolve = r;
        }),
    )
    .mockResolvedValue({ kind: "subagents", tasks: [task], truncated: false });
  const hook = renderHook(
    ({ revision, version }) =>
      useSubagents(
        "local",
        "s",
        true,
        [
          {
            session_id: "s",
            seq: revision,
            at: 0,
            event: {
              kind: "subagent",
              update: {
                id: "child",
                status: "running",
                tool_use_id: null,
                title: null,
                summary: null,
                last_tool: null,
              },
            },
          },
        ],
        version,
        false,
      ),
    { initialProps: { revision: 0, version: 0 } },
  );
  hook.rerender({ revision: 1, version: 0 });
  hook.rerender({ revision: 2, version: 0 });
  expect(mocks.request).toHaveBeenCalledTimes(1);
  hook.rerender({ revision: 2, version: 1 });
  await act(async () => {});
  await act(async () =>
    resolve({ kind: "subagents", tasks: [], truncated: false }),
  );
  expect(hook.result.current.tasks).toEqual([task]);
  expect(mocks.request).toHaveBeenCalledTimes(2);
});

it("aggregates all subagent pages beyond 128 items via next_offset without sending offset on the first page", async () => {
  const page1 = Array.from({ length: 512 }, (_, i) => ({
    ...task,
    id: `child-${i}`,
    native_id: `child-${i}`,
    status: i < 5 ? ("running" as const) : ("completed" as const),
  }));
  const page2 = [
    // Duplicate boundary item updated to completed must keep its original rank and update status
    { ...page1[511], summary: "updated" },
    ...Array.from({ length: 88 }, (_, i) => ({
      ...task,
      id: `child-${512 + i}`,
      native_id: `child-${512 + i}`,
      status: "completed" as const,
    })),
  ];
  mocks.request
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: page1,
      truncated: true,
      next_offset: 512,
    })
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: page2,
      truncated: false,
      next_offset: null,
    });

  const hook = renderHook(() => useSubagents("local", "s-600", true, []));
  await act(async () => {});

  expect(mocks.request).toHaveBeenNthCalledWith(1, "local", {
    method: "subagents",
    session_id: "s-600",
  });
  expect(mocks.request).toHaveBeenNthCalledWith(2, "local", {
    method: "subagents",
    session_id: "s-600",
    offset: 512,
  });
  expect(hook.result.current.tasks).toHaveLength(600);
  // Per-page `truncated: true` on page 1 clears once the final page (`truncated: false`) arrives.
  expect(hook.result.current.truncated).toBe(false);
  expect(hook.result.current.tasks[511].summary).toBe("updated");
});

it("restarts pagination from fresh Page 1 when the server signals reset=true on an expired snapshot cursor", async () => {
  const initialPage1 = Array.from({ length: 512 }, (_, i) => ({
    ...task,
    id: `item-${512 - i}`,
    native_id: `item-${512 - i}`,
    status: "completed" as const,
    updated_at: 513 - i,
  }));
  const restartedPage1 = [
    {
      ...task,
      id: "item-0",
      native_id: "item-0",
      status: "running" as const,
      updated_at: 9999,
    },
    ...initialPage1.slice(0, 511),
  ];
  const restartedPage2 = [initialPage1[511]];

  // Even when the replacement snapshot ID wraps around `0x7FF` (so `next_offset < offset`),
  // `reset: true` clears stale Page 1 and continues cleanly through the new snapshot.
  mocks.request
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: initialPage1,
      truncated: true,
      next_offset: (0x7ff << 20) | 512,
    })
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: restartedPage1,
      truncated: true,
      reset: true,
      next_offset: (1 << 20) | 512,
    })
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: restartedPage2,
      truncated: false,
      next_offset: null,
    });

  const hook = renderHook(() => useSubagents("local", "s-513", true, []));
  await act(async () => {});

  expect(mocks.request).toHaveBeenCalledTimes(3);
  expect(hook.result.current.truncated).toBe(false);
  expect(hook.result.current.tasks).toHaveLength(513);
  expect(hook.result.current.tasks[0]).toMatchObject({
    id: "item-0",
    status: "running",
  });
});

it("preserves truncated=true for legacy single-page servers without next_offset and sorts active/updated tasks first", async () => {
  mocks.request.mockResolvedValueOnce({
    kind: "subagents",
    tasks: [
      { ...task, id: "older-done", status: "completed", updated_at: 10 },
      { ...task, id: "newer-done", status: "completed", updated_at: 20 },
      { ...task, id: "late-running", status: "running", updated_at: 5 },
    ],
    truncated: true,
  });
  const hook = renderHook(() => useSubagents("local", "s-legacy", true, []));
  await act(async () => {});

  expect(hook.result.current.truncated).toBe(true);
  expect(hook.result.current.tasks.map((t) => t.id)).toEqual([
    "late-running",
    "newer-done",
    "older-done",
  ]);
});

it("tracks server background_tasks, polls while pollWhenActive has live work, and downgrades on disconnect", async () => {
  vi.useFakeTimers();
  mocks.request
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: [],
      truncated: false,
      background_tasks: [
        {
          id: "bg-1",
          native_id: "bg-1",
          tool_use_id: "tool-1",
          title: "Run tests",
          command: "cargo test",
          status: "running",
          summary: null,
          started_at: 10,
          updated_at: 12,
        },
      ],
    })
    .mockResolvedValueOnce({
      kind: "subagents",
      tasks: [],
      truncated: false,
      background_tasks: [
        {
          id: "bg-1",
          native_id: "bg-1",
          tool_use_id: "tool-1",
          title: "Run tests",
          command: "cargo test",
          status: "running",
          summary: null,
          started_at: 10,
          updated_at: 15,
        },
      ],
    })
    .mockResolvedValue({
      kind: "subagents",
      tasks: [],
      truncated: false,
      background_tasks: [],
    });

  const hook = renderHook(
    ({ connected }) =>
      useSubagents("local", "s-bg", connected, [], 0, false, undefined, true),
    { initialProps: { connected: true } },
  );
  await act(async () => {});
  expect(hook.result.current.backgroundTasks).toHaveLength(1);
  expect(hook.result.current.backgroundTasks?.[0].status).toBe("running");

  // Disconnecting marks unconfirmed running background tasks as unknown
  hook.rerender({ connected: false });
  expect(hook.result.current.backgroundTasks?.[0].status).toBe("unknown");

  // Reconnecting resumes active polling until background_tasks becomes empty, then stops
  hook.rerender({ connected: true });
  await act(async () => {});
  expect(hook.result.current.backgroundTasks).toEqual([]);
  const callsAfterSettled = mocks.request.mock.calls.length;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5_000);
  });
  expect(mocks.request).toHaveBeenCalledTimes(callsAfterSettled);
});

it("falls back to unresolved background-command notices only when legacy servers omit background_tasks", async () => {
  mocks.request.mockResolvedValue({
    kind: "subagents",
    tasks: [],
    truncated: false,
  });

  const initialEvents: Event[] = [
    {
      seq: 1,
      session_id: "s-old",
      at: 1000,
      event: {
        kind: "tool",
        id: "call-1",
        name: "Bash",
        input: {
          command: "python3 -m http.server",
          description: "启动测试服务",
        },
      },
    },
    {
      seq: 2,
      session_id: "s-old",
      at: 1100,
      event: {
        kind: "notice",
        text: "命令已转入后台继续运行，结果待确认（工具 ID：call-1，进程 ID：9021）",
      },
    },
  ];
  const hook = renderHook(
    ({ events }: { events: Event[] }) =>
      useSubagents("ssh-legacy", "s-old", true, events),
    {
      initialProps: { events: initialEvents },
    },
  );
  await act(async () => {});
  expect(hook.result.current.backgroundTasks).toHaveLength(1);
  expect(hook.result.current.backgroundTasks?.[0]).toMatchObject({
    id: "call-1",
    title: "启动测试服务",
    command: "python3 -m http.server",
    status: "running",
  });

  // Once ToolResult arrives, legacy fallback clears the active task
  hook.rerender({
    events: [
      ...initialEvents,
      {
        seq: 3,
        session_id: "s-old",
        at: 2000,
        event: {
          kind: "tool_result",
          id: "call-1",
          content: "done",
          is_error: false,
        },
      },
    ],
  });
  await act(async () => {});
  expect(hook.result.current.backgroundTasks).toEqual([]);
});

it("detects Claude Bash(run_in_background) and Monitor tasks on legacy hosts and clears them when idle or stopped", async () => {
  mocks.request.mockResolvedValue({
    kind: "subagents",
    tasks: [],
    truncated: false,
  });

  const claudeEvents: Event[] = [
    {
      seq: 1,
      session_id: "s-claude-legacy",
      at: 1000,
      event: {
        kind: "tool",
        id: "call-bg-1",
        name: "Bash",
        input: {
          command: "sleep 15",
          description: "bg-task-1（15s 节奏）",
          run_in_background: true,
        },
      },
    },
    {
      seq: 2,
      session_id: "s-claude-legacy",
      at: 1050,
      event: {
        kind: "tool_result",
        id: "call-bg-1",
        content:
          "Command running in background with ID: brjg82at4. Output is being written to: /tmp/brjg82at4.output",
        is_error: false,
      },
    },
    {
      seq: 3,
      session_id: "s-claude-legacy",
      at: 1100,
      event: {
        kind: "tool",
        id: "call-mon-1",
        name: "Monitor",
        input: {
          command: "tail -f log",
          description: "bg-task-2（20s 节奏）",
        },
      },
    },
    {
      seq: 4,
      session_id: "s-claude-legacy",
      at: 1150,
      event: {
        kind: "tool_result",
        id: "call-mon-1",
        content: "Monitor started",
        is_error: false,
      },
    },
  ];

  const hook = renderHook(
    ({ events, busy }: { events: Event[]; busy: boolean }) =>
      useSubagents(
        "devbox",
        "s-claude-legacy",
        true,
        events,
        0,
        false,
        undefined,
        false,
        {
          status: "completed",
          agent_session_busy: busy,
          agent_session_open: true,
        },
      ),
    { initialProps: { events: claudeEvents, busy: true } },
  );
  await act(async () => {});
  expect(hook.result.current.backgroundTasks).toHaveLength(2);
  expect(hook.result.current.backgroundTasks?.map((t) => t.title)).toEqual([
    "bg-task-2（20s 节奏）",
    "bg-task-1（15s 节奏）",
  ]);

  // TaskStop settles a specific background task while others stay active
  hook.rerender({
    busy: true,
    events: [
      ...claudeEvents,
      {
        seq: 5,
        session_id: "s-claude-legacy",
        at: 1500,
        event: {
          kind: "tool",
          id: "call-stop-1",
          name: "TaskStop",
          input: { task_id: "brjg82at4" },
        },
      },
      {
        seq: 6,
        session_id: "s-claude-legacy",
        at: 1550,
        event: {
          kind: "tool_result",
          id: "call-stop-1",
          content: "Successfully stopped task: brjg82at4",
          is_error: false,
        },
      },
    ],
  });
  expect(hook.result.current.backgroundTasks).toHaveLength(1);
  expect(hook.result.current.backgroundTasks?.[0].title).toBe(
    "bg-task-2（20s 节奏）",
  );

  // Once the server reports agent_session_busy=false after turn completion, remaining legacy tasks clear
  hook.rerender({
    busy: false,
    events: claudeEvents,
  });
  expect(hook.result.current.backgroundTasks).toEqual([]);
});

it("waits for the current connection's first response before enabling legacy background_tasks fallback", async () => {
  let resolveFirst!: (value: unknown) => void;
  let resolveReconnect!: (value: unknown) => void;
  mocks.request
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveFirst = resolve;
        }),
    )
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveReconnect = resolve;
        }),
    );

  const historicalEvents: Event[] = [
    {
      seq: 1,
      session_id: "s-pending",
      at: 1000,
      event: {
        kind: "tool",
        id: "old",
        name: "Bash",
        input: {
          command: "sleep 10",
          description: "old",
          run_in_background: true,
        },
      },
    },
    {
      seq: 2,
      session_id: "s-pending",
      at: 1050,
      event: {
        kind: "tool_result",
        id: "old",
        content: "Command running in background with ID: bg-old",
        is_error: false,
      },
    },
  ];

  const hook = renderHook(
    ({ version }: { version: number }) =>
      useSubagents(
        "local",
        "s-pending",
        true,
        historicalEvents,
        version,
        false,
        undefined,
        true,
        {
          status: "running",
          agent_session_busy: true,
          agent_session_open: true,
        },
      ),
    { initialProps: { version: 0 } },
  );

  // While the initial RPC for connection 0 is still pending, historical task `old`
  // MUST NOT be flashed as running (or unknown) before confirming server capabilities.
  expect(hook.result.current.backgroundTasks).toEqual([]);

  // Server replies with an empty `background_tasks: []` -> stays empty.
  await act(async () => {
    resolveFirst({
      kind: "subagents",
      tasks: [],
      truncated: false,
      background_tasks: [],
    });
  });
  expect(hook.result.current.backgroundTasks).toEqual([]);

  // On a new connection (`version: 1`) whose first response is delayed, still empty
  // until that connection confirms `background_tasks` is omitted.
  hook.rerender({ version: 1 });
  expect(hook.result.current.backgroundTasks).toEqual([]);

  await act(async () => {
    resolveReconnect({
      kind: "subagents",
      tasks: [],
      truncated: false,
    });
  });
  expect(hook.result.current.backgroundTasks).toHaveLength(1);
  expect(hook.result.current.backgroundTasks?.[0]).toMatchObject({
    title: "old",
    status: "running",
  });
});

it("ignores background-launch marker text inside non-Bash/Monitor Read tool results on legacy servers", async () => {
  mocks.request.mockResolvedValue({
    kind: "subagents",
    tasks: [],
    truncated: false,
  });

  const readLogEvents: Event[] = [
    {
      seq: 1,
      session_id: "s-read-log",
      at: 1000,
      event: {
        kind: "tool",
        id: "read-1",
        name: "Read",
        input: { file_path: "/repo/agent.log" },
      },
    },
    {
      seq: 2,
      session_id: "s-read-log",
      at: 1001,
      event: {
        kind: "tool_result",
        id: "read-1",
        content: "Command running in background with ID: quoted_log_id",
        is_error: false,
      },
    },
  ];

  const hook = renderHook(() =>
    useSubagents(
      "local",
      "s-read-log",
      true,
      readLogEvents,
      0,
      false,
      undefined,
      true,
      { status: "running", agent_session_busy: true, agent_session_open: true },
    ),
  );
  await act(async () => {});
  expect(hook.result.current.backgroundTasks).toEqual([]);
});
