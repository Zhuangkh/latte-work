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
  let backgroundUnreadSeq = 0;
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
    combined: async (
      changes: Partial<Session>,
      events: Event[],
      related: SessionStatePatch[] = [],
    ) => {
      row = { ...row, ...changes };
      seq += 3;
      backgroundUnreadSeq = seq;
      if (events.length) {
        lastEventSeq = events.at(-1)!.seq;
        allEvents.push(...events);
      }
      await act(async () => {
        emit(state(false, related));
        if (hook.result.current.sessionId === row.id)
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
    stateWithoutEvents: async (changes: Partial<Session>, latest: number) => {
      row = { ...row, ...changes };
      seq++;
      lastEventSeq = latest;
      await act(async () => {
        emit(state(false));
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
  unread_seq: seq,
  unread: unreadValue,
  status: st,
});
async function fullSide(
  f: Awaited<ReturnType<typeof reviewFixture>>,
  id: string,
) {
  const v = f.hook.result;
  await act(async () => {
    openSideChatTab(v.current.workspaceId, id, false);
    updateWorkspace(v.current.workspaceId, {
      visible: true,
      expanded: true,
      conversationActive: false,
    });
  });
}
async function moveToOther(f: Awaited<ReturnType<typeof reviewFixture>>) {
  const v = f.hook.result;
  const other: Session = {
    ...v.current.session!,
    id: "other",
    title: "Other",
    status: "completed",
    unread: false,
  };
  const before = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (h, r: Request) => {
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
      const response = await before(h, r);
      return { ...response, sessions: [...response.sessions, other] };
    }
    return before(h, r);
  });
  await act(async () => {
    v.current.openSession({ ...other, hostId: "local" });
  });
  expect(v.current.sessionId).toBe("other");
}
it.each([
  "same background source",
  "same side source",
  "new side while parent unselected",
] as const)(
  "does not expand a manual click over an unseen completion from %s",
  async (which) => {
    const f = await reviewFixture();
    const v = f.hook.result;
    await fullSide(f, "side-A");
    if (which === "same background source") {
      await f.push({ agent_session_busy: true, unread: false });
      await f.push({ agent_session_busy: false, unread: true });
    } else {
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
    }
    expect([f.serverUnread(), f.receipts()]).toEqual([true, 0]);
    if (which === "new side while parent unselected") await moveToOther(f);
    const base = mocks.request.getMockImplementation()!;
    const stateCuts: number[] = [];
    let seq = 0;
    let syncs = 0;
    mocks.request.mockImplementation(async (h, r: Request) => {
      if (
        r.method === "mark_session_unread" &&
        r.session_id === "s" &&
        !r.unread
      ) {
        stateCuts.push(r.expected_state_seq ?? 0);
        if (stateCuts.length === 1) seq = stateCuts[0] + 4;
        if ((r.expected_state_seq ?? 0) < seq)
          return {
            kind: "session",
            session: {
              ...session(),
              id: "s",
              status: "completed",
              unread: true,
            },
          };
        return base(h, r);
      }
      if (r.method === "sync_session_states" && seq) {
        syncs++;
        const parent: SessionStatePatch = {
          id: "s",
          project_id: "p",
          archived: false,
          status: "completed",
          unread: true,
          updated_at: seq,
          last_event_seq: 1,
          background_unread_seq: which === "same background source" ? seq : 0,
          agent_session_open: true,
          agent_session_busy: false,
        };
        const side = {
          ...childPatch("completed", true, 8),
          id: which === "same side source" ? "side-B" : "side-C",
        };
        return {
          kind: "session_states",
          server_id: "fixture-srv",
          reset: false,
          state_seq: seq,
          runtime_seq: 1,
          patches:
            which === "same background source" ? [parent] : [side, parent],
          upserts: [],
        };
      }
      return base(h, r);
    });
    await act(async () => {
      await v.current.sessionAction("local", {
        method: "mark_session_unread",
        session_id: "s",
        unread: false,
      });
      await flushReadRecovery();
    });
    expect(syncs).toBe(1);
    expect([stateCuts.length, f.serverUnread()]).toEqual([1, true]);
  },
);
it("does not recreate a consumed side reminder when reopening a main reply", async () => {
  const f = await reviewFixture();
  const v = f.hook.result;
  await act(async () => {
    openSideChatTab(v.current.workspaceId, "side-B", false);
    updateWorkspace(v.current.workspaceId, {
      visible: true,
      expanded: false,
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
    await flushReadRecovery();
  });
  expect([f.receipts(), f.serverUnread()]).toEqual([1, false]);
  await act(async () =>
    updateWorkspace(v.current.workspaceId, {
      visible: false,
      expanded: false,
      conversationActive: true,
    }),
  );
  await moveToOther(f);
  await f.push({ status: "running", unread: false, agent_session_busy: true }, [
    {
      seq: 2,
      at: 2,
      session_id: "s",
      event: { kind: "user", request_id: "new", text: "new main turn" },
    },
  ]);
  await f.push(
    { status: "completed", unread: true, agent_session_busy: false },
    [
      {
        seq: 3,
        at: 3,
        session_id: "s",
        event: { kind: "text", text: "new main reply" },
      },
      {
        seq: 4,
        at: 4,
        session_id: "s",
        event: { kind: "state", status: "completed", message: null },
      },
    ],
  );
  expect([f.receipts(), f.serverUnread()]).toEqual([1, true]);
  const parent = await mocks.request("local", {
    method: "session",
    session_id: "s",
  });
  await act(async () => {
    v.current.openSession({ ...parent.session, hostId: "local" });
    await flushReadRecovery();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(2200);
  });
  expect(v.current.sessionId).toBe("s");
  expect(v.current.events.at(-1)?.seq).toBe(4);
  expect(v.current.workspace.visible).toBe(false);
  const before = [f.receipts(), f.serverUnread(), v.current.session?.unread];
  await fullSide(f, "side-B");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(before).toEqual([2, false, false]);
});
it("never acknowledges an automatic read beyond the transcript when a state hint arrives first", async () => {
  const f = await reviewFixture({
    status: "running",
    unread: false,
    agent_session_busy: true,
  });
  const v = f.hook.result;
  expect(v.current.events.at(-1)?.seq).toBe(1);
  const base = mocks.request.getMockImplementation()!;
  const sent: Array<[number | undefined, number | undefined]> = [];
  mocks.request.mockImplementation(async (h, r: Request) => {
    if (
      r.method === "history" ||
      r.method === "poll" ||
      r.method === "poll_sync"
    )
      return new Promise(() => {});
    if (r.method === "mark_session_unread" && !r.unread) {
      sent.push([r.expected_last_event_seq, r.expected_state_seq]);
      if ((r.expected_last_event_seq ?? 0) < 3)
        return {
          kind: "session",
          session: { ...v.current.session!, status: "completed", unread: true },
        };
    }
    return base(h, r);
  });
  await f.stateWithoutEvents(
    { status: "completed", unread: true, agent_session_busy: false },
    3,
  );
  expect(v.current.session?.unread).toBe(true);
  expect(v.current.events.at(-1)?.seq).toBe(1);
  await act(async () => {
    v.current.openSession({ ...v.current.session!, hostId: "local" });
    await flushReadRecovery();
  });
  expect(f.serverUnread()).toBe(true);
  expect(sent.every(([event]) => (event ?? 0) <= 1)).toBe(true);
});
it("preserves a hidden background completion when it shares a sync frame with the main completion", async () => {
  const f = await reviewFixture({
    status: "running",
    unread: false,
    agent_session_busy: true,
  });
  const v = f.hook.result;
  await f.combined(
    { status: "completed", agent_session_busy: false, unread: true },
    [
      {
        seq: 2,
        at: 2,
        session_id: "s",
        event: { kind: "text", text: "main done" },
      },
      {
        seq: 3,
        at: 3,
        session_id: "s",
        event: { kind: "state", status: "completed", message: null },
      },
    ],
  );
  await act(async () => {
    await vi.advanceTimersByTimeAsync(2100);
  });
  expect(v.current.events.at(-1)?.seq).toBe(3);
  expect(v.current.workspace.visible).toBe(false);
  const before = [f.receipts(), f.serverUnread()];
  await act(async () => {
    updateWorkspace(v.current.workspaceId, {
      visible: true,
      expanded: true,
      conversationActive: false,
      current: "subagents",
      tabs: [{ id: "subagents", kind: "subagents" }],
    });
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(before).toEqual([0, true]);
  expect([f.receipts(), f.serverUnread()]).toEqual([1, false]);
});
it("preserves a hidden background completion when it shares a sync frame with a side completion", async () => {
  const f = await reviewFixture();
  const v = f.hook.result;
  await fullSide(f, "side-A");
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
  await f.push(
    { side_chat_status: "running", unread: true },
    [],
    [{ ...childPatch("running", false, 4), id: "side-C" }],
  );
  await f.combined(
    { side_chat_status: undefined, unread: true },
    [],
    [{ ...childPatch("completed", true, 8), id: "side-C" }],
  );
  expect([f.receipts(), f.serverUnread()]).toEqual([0, true]);
  await fullSide(f, "side-B");
  await fullSide(f, "side-C");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(2000);
  });
  const before = [f.receipts(), f.serverUnread()];
  await act(async () => {
    updateWorkspace(v.current.workspaceId, {
      visible: true,
      expanded: true,
      conversationActive: false,
      current: "subagents",
      tabs: [{ id: "subagents", kind: "subagents" }],
    });
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(before).toEqual([0, true]);
  expect([f.receipts(), f.serverUnread()]).toEqual([1, false]);
});
