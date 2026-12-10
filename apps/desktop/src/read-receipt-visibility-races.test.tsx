// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useWorkbench } from "./useWorkbench";
import { openSideChatTab, updateWorkspace } from "./workspaceState";
import { HOST_STREAM_EVENT } from "./api";
import type { SessionStatePatch, Event, Request, Session } from "./protocol";
const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  connect: vi.fn(),
  loadHosts: vi.fn(),
}));
vi.mock("./api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./api")>()),
  native: true,
  localHost: { id: "local", name: "Local" },
  loadHosts: mocks.loadHosts,
  connect: mocks.connect,
  saveHosts: vi.fn().mockResolvedValue(undefined),
  disconnect: vi.fn().mockResolvedValue(undefined),
  request: mocks.request,
  message: String,
}));
let unread: boolean;
let hasMore: boolean;
let focused: boolean;
let status: Session["status"];
const session = (): Session => ({
  id: "s",
  project_id: "p",
  title: "Task",
  agent: "claude",
  native_id: null,
  model: null,
  effort: null,
  permission_mode: null,
  status,
  created_at: 1,
  custom_title: false,
  title_requested: false,
  pinned_at: null,
  unread,
  archived: false,
  agent_session_open: true,
  agent_session_busy: false,
});
beforeEach(() => {
  localStorage.clear();
  vi.useFakeTimers();
  vi.clearAllMocks();
  mocks.loadHosts.mockResolvedValue([{ id: "local", name: "Local" }]);
  mocks.connect.mockImplementation(async (host: { id: string }) => ({
    kind: "hello",
    server_id: `server-${host.id}`,
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "fixture",
        provider_protocols: ["anthropic_messages"],
      },
    ],
  }));
  unread = true;
  hasMore = false;
  focused = false;
  status = "completed";
  vi.spyOn(document, "hasFocus").mockImplementation(() => focused);
  mocks.request.mockImplementation(async (_host: string, r: Request) => {
    if (r.method === "open_agent_session" || r.method === "close_agent_session")
      return { kind: "ok" };
    if (r.method === "projects")
      return {
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      };
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [session()] };
    if (r.method === "pinned_sessions")
      return { kind: "sessions", sessions: [] };
    if (r.method === "poll")
      return {
        kind: "events",
        session: session(),
        events: [],
        has_more: hasMore,
      };
    if (r.method === "mark_session_unread") {
      unread = r.unread;
      return { kind: "session", session: session() };
    }
    throw new Error(r.method);
  });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
async function reviewFixture(
  initial: Partial<Session> = {},
  testHost = "local",
  startFocused = true,
) {
  if (testHost !== "local")
    mocks.loadHosts.mockResolvedValue([
      { id: "local", name: "Local" },
      { id: testHost, name: "Devbox", target: "devbox" },
    ]);
  unread = false;
  focused = startFocused;
  let row: Session = {
    ...session(),
    status: "completed",
    unread: false,
    ...initial,
  };
  let seq = 1;
  let lastEventSeq = 1;
  let backgroundUnreadSeq = 7;
  let receipts = 0;
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "fixture-srv",
    agents: [{ id: "claude", available: true }],
    history_window: true,
    event_stream: true,
    multiplexed_rpc: true,
    incremental_sync: true,
  });
  const allEvents: Event[] = [
    {
      seq: 1,
      at: 1,
      session_id: "s",
      event: { kind: "user", request_id: "old", text: "previous turn" },
    },
  ];
  const state = (
    reset: boolean,
    related: SessionStatePatch[] = [],
    includeParent = true,
  ) => ({
    kind: "session_states",
    server_id: "fixture-srv",
    reset,
    state_seq: seq,
    runtime_seq: 1,
    patches: reset
      ? []
      : [
          ...related,
          ...(includeParent
            ? [
                {
                  id: row.id,
                  project_id: row.project_id,
                  status: row.status,
                  unread: row.unread,
                  archived: row.archived,
                  updated_at: seq,
                  last_event_seq: lastEventSeq,
                  background_unread_seq: backgroundUnreadSeq,
                  agent_session_open: row.agent_session_open,
                  agent_session_busy: row.agent_session_busy,
                  ...(row.side_chat_status
                    ? { side_chat_status: row.side_chat_status }
                    : {}),
                },
              ]
            : []),
        ],
    upserts: reset
      ? [
          {
            session: { ...row },
            last_event_seq: lastEventSeq,
            background_unread_seq: backgroundUnreadSeq,
            updated_at: seq,
          },
        ]
      : [],
  });
  mocks.request.mockImplementation(async (host, req: Request) => {
    if (req.method === "sessions")
      return { kind: "sessions", sessions: [{ ...row }] };
    if (req.method === "subscribe_host" || req.method === "sync_session_states")
      return state(req.method === "subscribe_host");
    if (req.method === "history")
      return {
        kind: "history",
        session: { ...row },
        events: [...allEvents],
        has_more: false,
        before: null,
        needs_earlier: false,
      };
    if (req.method === "poll" || req.method === "poll_sync")
      return {
        kind: "events",
        session: { ...row },
        events: allEvents.filter((e) => e.seq > req.after),
        has_more: false,
      };
    if (req.method === "set_focus_session") return { kind: "ok" };
    if (req.method === "session")
      return { kind: "session", session: { ...row } };
    if (req.method === "send" || req.method === "send_queued")
      return { kind: "accepted", duplicate: false };
    if (req.method === "mark_session_unread") {
      receipts++;
      row = { ...row, unread: req.unread };
      const ack = { kind: "session", session: { ...row } };
      return ack;
    }
    return base(host, req);
  });
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...row, hostId: testHost }),
  );
  await act(async () =>
    updateWorkspace(hook.result.current.workspaceId, {
      tabs: [],
      current: "",
      visible: false,
      expanded: false,
      conversationActive: false,
    }),
  );
  const emit = (event: object) =>
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: { host_id: testHost, server_id: "fixture-srv", event },
      }),
    );
  return {
    hook,
    receipts: () => receipts,
    serverUnread: () => row.unread,
    push: async (
      changes: Partial<Session>,
      events: Event[] = [],
      related: SessionStatePatch[] = [],
    ) => {
      row = { ...row, ...changes };
      seq++;
      if (events.length) lastEventSeq = events.at(-1)!.seq;
      allEvents.push(...events);
      const focusFrame = {
        kind: "session_events",
        session_id: "s",
        session: { ...row },
        events,
        has_more: false,
        composer_prediction: null,
      };
      await act(async () => {
        emit(state(false, related));
        if (hook.result.current.sessionId === row.id) emit(focusFrame);
      });
    },
    emitSessionEvents: async (changes: Partial<Session>, events: Event[]) => {
      row = { ...row, ...changes };
      if (events.length) lastEventSeq = events.at(-1)!.seq;
      allEvents.push(...events);
      await act(async () => {
        emit({
          kind: "session_events",
          session_id: "s",
          session: { ...row },
          events,
          has_more: false,
          composer_prediction: null,
        });
      });
    },
    pushChildState: async (patch: SessionStatePatch) => {
      seq++;
      await act(async () => {
        emit(state(false, [patch], false));
      });
    },
  };
}

async function flushReadRecovery() {
  for (let i = 0; i < 20; i++) await Promise.resolve();
}

const checks = (events: Event[]) => events.map((e) => e.seq);
const childPatch = (
  st: "running" | "completed",
  unreadValue: boolean,
  seq: number,
): SessionStatePatch => ({
  id: "side-B",
  parent_session_id: "s",
  project_id: "p",
  archived: false,
  updated_at: seq,
  last_event_seq: seq,
  unread: unreadValue,
  status: st,
});
it.each(["side chat", "background tasks"] as const)(
  "clears only what was viewed in a full-width %s pane",
  async (kind) => {
    const f = await reviewFixture();
    const v = f.hook.result;
    if (kind === "side chat") {
      await act(async () => {
        openSideChatTab(v.current.workspaceId, "side-B", false);
      });
      await act(async () => {
        updateWorkspace(v.current.workspaceId, {
          expanded: true,
          conversationActive: false,
        });
      });
      await f.push(
        { side_chat_status: "running", unread: false },
        [],
        [childPatch("running", false, 2)],
      );
      await f.push(
        { side_chat_status: undefined, unread: true },
        [],
        [childPatch("completed", true, 3)],
      );
      await act(async () => {
        v.current.notifySideChatStatus(
          "local",
          "p",
          "s",
          "completed",
          "side-B",
        );
        await flushReadRecovery();
      });
    } else {
      await f.push({ agent_session_busy: true, unread: false });
      await f.push({ agent_session_busy: false, unread: true });
      expect([f.receipts(), f.serverUnread()]).toEqual([0, true]);
      await act(async () => {
        updateWorkspace(v.current.workspaceId, {
          visible: true,
          expanded: true,
          conversationActive: false,
          current: "subagents",
          tabs: [{ id: "subagents", kind: "subagents" }],
        });
      });
    }
    await act(async () => {
      await flushReadRecovery();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect([f.receipts(), f.serverUnread(), v.current.session?.unread]).toEqual(
      [1, false, false],
    );
  },
);
it.each(["automatic main", "manual sidebar"] as const)(
  "does not acknowledge unseen content discovered during recovery for %s",
  async (mode) => {
    const f = await reviewFixture();
    const v = f.hook.result;
    focused = false;
    await f.push({ unread: true }, [
      {
        seq: 2,
        at: 2,
        session_id: "s",
        event: { kind: "text", text: "Already read before clicking" },
      },
    ]);
    expect(checks(v.current.events).at(-1)).toBe(2);
    if (mode === "manual sidebar") {
      await act(async () => {
        openSideChatTab(v.current.workspaceId, "side-A", false);
        updateWorkspace(v.current.workspaceId, {
          expanded: true,
          conversationActive: false,
        });
      });
    }
    const base = mocks.request.getMockImplementation()!;
    const reads: Array<[number | undefined, number | undefined]> = [];
    let durableUnread = true;
    let syncCount = 0;
    let newerState = 0;
    const expectedEvent = mode === "automatic main" ? 3 : 2;
    mocks.request.mockImplementation(async (host, r: Request) => {
      if (r.method === "mark_session_unread" && !r.unread) {
        const e = r.expected_last_event_seq,
          s = r.expected_state_seq;
        reads.push([e, s]);
        if (reads.length === 1) newerState = (s ?? 1) + 1;
        if ((s ?? 0) >= newerState && (e ?? 0) >= expectedEvent)
          durableUnread = false;
        return {
          kind: "session",
          session: { ...v.current.session!, unread: durableUnread },
        };
      }
      if (r.method === "sync_session_states" && reads.length) {
        syncCount++;
        const parent: SessionStatePatch = {
          id: "s",
          project_id: "p",
          archived: false,
          updated_at: 3,
          last_event_seq: expectedEvent,
          unread: true,
          status: "completed",
          agent_session_open: true,
          agent_session_busy: false,
        };
        return {
          kind: "session_states",
          server_id: "fixture-srv",
          state_seq: newerState,
          runtime_seq: 1,
          reset: false,
          upserts: [],
          patches:
            mode === "automatic main"
              ? [parent]
              : [childPatch("completed", true, 3), parent],
        };
      }
      if (
        r.method === "poll" ||
        r.method === "poll_sync" ||
        r.method === "history"
      )
        return new Promise(() => {});
      return base(host, r);
    });
    focused = true;
    await act(async () => {
      if (mode === "automatic main")
        v.current.openSession({ ...v.current.session!, hostId: "local" });
      else
        await v.current.sessionAction("local", {
          method: "mark_session_unread",
          session_id: "s",
          unread: false,
        });
      await flushReadRecovery();
    });
    expect(syncCount).toBe(1);
    expect(checks(v.current.events).at(-1)).toBe(2);
    expect([reads.length, durableUnread]).toEqual([1, true]);
  },
);
it("keeps side B unread when it finished while another parent was selected", async () => {
  const f = await reviewFixture();
  const v = f.hook.result;
  await act(async () => {
    openSideChatTab(v.current.workspaceId, "side-A", false);
  });
  const other: Session = {
    ...v.current.session!,
    id: "other",
    title: "Other",
    status: "completed",
    unread: false,
  };
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r: Request) => {
    if ("session_id" in r && r.session_id === "other") {
      if (r.method === "history")
        return {
          kind: "history",
          session: other,
          events: [],
          has_more: false,
          before: null,
          needs_earlier: false,
        };
      if (r.method === "poll" || r.method === "poll_sync")
        return { kind: "events", session: other, events: [], has_more: false };
      if (r.method === "session") return { kind: "session", session: other };
    }
    if (r.method === "sessions") {
      const response = await base(host, r);
      return { ...response, sessions: [...response.sessions, other] };
    }
    return base(host, r);
  });
  await act(async () => {
    v.current.openSession({ ...other, hostId: "local" });
  });
  expect(v.current.sessionId).toBe("other");
  await f.push(
    { side_chat_status: "running", unread: false },
    [],
    [childPatch("running", false, 2)],
  );
  await f.push(
    { side_chat_status: undefined, unread: true },
    [],
    [childPatch("completed", true, 3)],
  );
  expect([f.receipts(), f.serverUnread()]).toEqual([0, true]);
  const parent = await base("local", { method: "session", session_id: "s" });
  await act(async () => {
    v.current.openSession({ ...parent.session, hostId: "local" });
    await flushReadRecovery();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1200);
  });
  expect(v.current.sessionId).toBe("s");
  expect(v.current.workspace.current).toBe("sideChat:side-A");
  expect([f.receipts(), f.serverUnread(), v.current.session?.unread]).toEqual([
    0,
    true,
    true,
  ]);
});

it("keeps an already-unread background completion protected until the tasks pane is viewed", async () => {
  const f = await reviewFixture({ unread: true }, "local", false);
  const v = f.hook.result;
  const base = mocks.request.getMockImplementation()!;
  const reads: Array<number | undefined> = [];
  let durableUnread = true;
  let recovering = false;
  let newerState = 0;
  let syncCount = 0;
  mocks.request.mockImplementation(async (host, r: Request) => {
    if (r.method === "mark_session_unread" && !r.unread) {
      reads.push(r.expected_state_seq);
      if (reads.length === 1) {
        newerState = (r.expected_state_seq ?? 1) + 1;
        recovering = true;
        durableUnread = true;
      } else {
        durableUnread = false;
      }
      return {
        kind: "session",
        session: { ...v.current.session!, unread: durableUnread },
      };
    }
    if (r.method === "sync_session_states" && recovering) {
      recovering = false;
      syncCount++;
      const parent: SessionStatePatch = {
        id: "s",
        project_id: "p",
        archived: false,
        status: "completed",
        unread: true,
        updated_at: newerState,
        last_event_seq: 1,
        background_unread_seq: 8,
        agent_session_open: true,
        agent_session_busy: false,
      };
      return {
        kind: "session_states",
        server_id: "fixture-srv",
        reset: false,
        state_seq: newerState,
        runtime_seq: 1,
        patches: [parent],
        upserts: [],
      };
    }
    if (
      r.method === "poll" ||
      r.method === "poll_sync" ||
      r.method === "history"
    ) {
      return new Promise(() => {});
    }
    return base(host, r);
  });

  focused = true;
  await act(async () => {
    v.current.openSession({ ...v.current.session!, hostId: "local" });
    await flushReadRecovery();
  });

  expect([reads.length, syncCount, durableUnread]).toEqual([1, 1, true]);

  await act(async () => {
    updateWorkspace(v.current.workspaceId, {
      tabs: [{ id: "subagents", kind: "subagents" }],
      current: "subagents",
      visible: true,
      expanded: true,
      conversationActive: false,
    });
    await flushReadRecovery();
  });

  expect(reads).toHaveLength(2);
  expect(durableUnread).toBe(false);
  expect(v.current.session?.unread).toBe(false);
});

it("does not treat an already-observed main completion as a new background generation", async () => {
  const f = await reviewFixture({ status: "running", unread: false });
  const v = f.hook.result;
  const base = mocks.request.getMockImplementation()!;
  const reads: Array<number | undefined> = [];
  let durableUnread = true;
  let recovering = false;
  let newerState = 0;
  let syncCount = 0;
  mocks.request.mockImplementation(async (host, r: Request) => {
    if (r.method === "mark_session_unread" && !r.unread) {
      reads.push(r.expected_state_seq);
      if (reads.length === 1) {
        newerState = (r.expected_state_seq ?? 1) + 1;
        recovering = true;
        durableUnread = true;
      } else {
        durableUnread = false;
      }
      return {
        kind: "session",
        session: { ...v.current.session!, unread: durableUnread },
      };
    }
    if (r.method === "sync_session_states" && recovering) {
      recovering = false;
      syncCount++;
      return {
        kind: "session_states",
        server_id: "fixture-srv",
        reset: false,
        state_seq: newerState,
        runtime_seq: 1,
        patches: [
          {
            id: "s",
            project_id: "p",
            archived: false,
            status: "completed",
            unread: true,
            updated_at: newerState,
            last_event_seq: 2,
            background_unread_seq: 7,
            agent_session_open: true,
            agent_session_busy: false,
          },
        ],
        upserts: [],
      };
    }
    if (
      r.method === "poll" ||
      r.method === "poll_sync" ||
      r.method === "history"
    ) {
      return new Promise(() => {});
    }
    return base(host, r);
  });

  await act(async () => {
    await f.emitSessionEvents({ status: "completed", unread: true }, [
      {
        seq: 2,
        at: 2,
        session_id: "s",
        event: { kind: "state", status: "completed", message: null },
      },
    ]);
    await flushReadRecovery();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1200);
  });

  expect([reads.length, syncCount, durableUnread]).toEqual([2, 1, false]);
  expect(v.current.session?.unread).toBe(false);
});

it("does not leave a background reminder after viewing the settled side chat", async () => {
  const f = await reviewFixture({ unread: true }, "local", false);
  const v = f.hook.result;
  const base = mocks.request.getMockImplementation()!;
  await f.pushChildState(childPatch("running", false, 2));

  const reads: Array<number | undefined> = [];
  let durableUnread = true;
  let recovering = false;
  let newerState = 0;
  let syncCount = 0;
  mocks.request.mockImplementation(async (host, r: Request) => {
    if (r.method === "mark_session_unread" && !r.unread) {
      reads.push(r.expected_state_seq);
      if (reads.length === 1) {
        newerState = (r.expected_state_seq ?? 2) + 1;
        recovering = true;
        durableUnread = true;
      } else {
        durableUnread = false;
      }
      return {
        kind: "session",
        session: { ...v.current.session!, unread: durableUnread },
      };
    }
    if (r.method === "sync_session_states" && recovering) {
      recovering = false;
      syncCount++;
      return {
        kind: "session_states",
        server_id: "fixture-srv",
        reset: false,
        state_seq: newerState,
        runtime_seq: 1,
        patches: [
          childPatch("completed", true, newerState),
          {
            id: "s",
            project_id: "p",
            archived: false,
            status: "completed",
            unread: true,
            updated_at: newerState,
            last_event_seq: 1,
            background_unread_seq: 7,
            agent_session_open: true,
            agent_session_busy: false,
          },
        ],
        upserts: [],
      };
    }
    if (
      r.method === "poll" ||
      r.method === "poll_sync" ||
      r.method === "history"
    ) {
      return new Promise(() => {});
    }
    return base(host, r);
  });

  focused = true;
  await act(async () => {
    openSideChatTab(v.current.workspaceId, "side-B", false);
    updateWorkspace(v.current.workspaceId, {
      visible: true,
      expanded: true,
      conversationActive: false,
    });
    await flushReadRecovery();
    await v.current.sessionAction("local", {
      method: "mark_session_unread",
      session_id: "s",
      unread: false,
    });
    await flushReadRecovery();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1200);
  });

  expect([reads.length, syncCount, durableUnread]).toEqual([2, 1, false]);
  expect(v.current.session?.unread).toBe(false);
});
