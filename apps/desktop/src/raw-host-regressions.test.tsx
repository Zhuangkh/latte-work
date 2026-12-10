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
  boot?: { baseline: any; events: Event[] },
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
  let seq = boot?.baseline.state_seq ?? 1;
  let lastEventSeq = boot?.events.at(-1)?.seq ?? 1;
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
  const allEvents: Event[] = boot
    ? [...boot.events]
    : [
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
    runtime_seq: boot?.baseline.runtime_seq ?? 1,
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
    if (req.method === "subscribe_host" && boot) return boot.baseline;
    if (req.method === "sync_session_states" && boot)
      return {
        kind: "session_states",
        server_id: "fixture-srv",
        reset: false,
        state_seq: seq,
        runtime_seq: boot.baseline.runtime_seq,
        patches: [],
        upserts: [],
      };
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
    rawState: async (
      frame: any,
      changes: Partial<Session>,
      history?: Event[],
    ) => {
      row = { ...row, ...changes };
      seq = frame.state_seq;
      const meta = [...frame.patches, ...frame.upserts].find(
        (x: any) => (x.id ?? x.session?.id) === "s",
      );
      if (meta) {
        lastEventSeq = meta.last_event_seq;
        backgroundUnreadSeq = meta.background_unread_seq ?? 0;
      }
      if (history) allEvents.splice(0, allEvents.length, ...history);
      await act(async () => {
        emit(frame);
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

import capture from "./review-host-frames.json";
const wire: any = capture;

it("preserves a second unseen turn using actual SQLite state frames for the same side", async () => {
  const t = wire.side;
  const parent = t.baseline.upserts[0].session;
  const f = await reviewFixture(parent, "local", true, {
    baseline: t.baseline,
    events: t.main_events,
  });
  const v = f.hook.result;
  await fullSide(f, "side-A");
  expect(v.current.events.at(-1)?.seq).toBe(t.main_events.at(-1).seq);
  await f.rawState(t.running, {
    ...parent,
    side_chat_status: "running",
    unread: false,
  });
  await f.rawState(t.first, {
    ...parent,
    side_chat_status: undefined,
    unread: true,
  });
  expect([f.serverUnread(), f.receipts()]).toEqual([true, 0]);
  const before = mocks.request.getMockImplementation()!;
  const sent: number[][] = [];
  let refreshed = false;
  mocks.request.mockImplementation(async (h, r: Request) => {
    if (r.method === "mark_session_unread" && !r.unread) {
      sent.push([r.expected_last_event_seq ?? -1, r.expected_state_seq ?? -1]);
      if ((r.expected_state_seq ?? 0) < t.second.state_seq)
        return { kind: "session", session: { ...parent, unread: true } };
    }
    if (r.method === "sync_session_states" && sent.length) {
      refreshed = true;
      return t.second;
    }
    return before(h, r);
  });
  await act(async () => {
    await v.current.sessionAction("local", {
      method: "mark_session_unread",
      session_id: "s",
      unread: false,
    });
    await flushReadRecovery();
  });
  expect(refreshed).toBe(true);
  expect(sent).toEqual([[t.main_events.at(-1).seq, t.first.state_seq]]);
  expect(f.serverUnread()).toBe(true);
});

it.each([
  "main selected",
  "another parent selected",
  "another parent patch",
] as const)(
  "keeps coalesced background unread using actual host frames for %s",
  async (which) => {
    const t = wire.coalesced;
    const f = await reviewFixture(t.before_row, "local", true, {
      baseline: t.baseline,
      events: t.before,
    });
    const v = f.hook.result;
    const latest = t.after.at(-1).seq;
    expect(v.current.events.at(-1)?.seq).toBe(t.before.at(-1).seq);
    if (which !== "main selected") await moveToOther(f);
    const impl = mocks.request.getMockImplementation()!;
    const sent: number[][] = [];
    mocks.request.mockImplementation(async (h, r: Request) => {
      if (
        r.method === "mark_session_unread" &&
        r.session_id === "s" &&
        !r.unread
      ) {
        sent.push([
          r.expected_last_event_seq ?? -1,
          r.expected_state_seq ?? -1,
        ]);
        if (
          (r.expected_last_event_seq !== undefined &&
            r.expected_last_event_seq < latest) ||
          (r.expected_state_seq ?? 0) < t.update.state_seq
        )
          return { kind: "session", session: t.early };
      }
      return impl(h, r);
    });
    const update =
      which === "another parent patch"
        ? {
            ...t.update,
            patches: t.update.upserts.map((upsert: any) => ({
              ...upsert.session,
              updated_at: upsert.updated_at,
              last_event_seq: upsert.last_event_seq,
              unread_seq: upsert.unread_seq,
              background_unread_seq: upsert.background_unread_seq,
            })),
            upserts: [],
          }
        : t.update;
    await f.rawState(update, t.after_row, t.after);
    if (which !== "main selected")
      await act(async () => {
        v.current.openSession({ ...t.after_row, hostId: "local" });
      });
    else
      await f.emitSessionEvents(
        t.after_row,
        t.after.filter((e: Event) => e.seq > t.before.at(-1).seq),
      );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2500);
    });
    expect(v.current.events.at(-1)?.seq).toBe(latest);
    expect(v.current.workspace.visible).toBe(false);
    const before = [f.receipts(), f.serverUnread(), v.current.session?.unread];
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
    expect(before).toEqual([0, true, true]);
    expect([f.receipts(), f.serverUnread()]).toEqual([1, false]);
  },
);

it.each(["already selected main", "return from full-width side"] as const)(
  "finishes read after main delivery using actual host reply for %s",
  async (which) => {
    const t = wire.main;
    const f = await reviewFixture(t.before_row, "local", true, {
      baseline: t.baseline,
      events: t.before,
    });
    const v = f.hook.result;
    const old = t.before.at(-1).seq,
      latest = t.after.at(-1).seq;
    expect(v.current.events.at(-1)?.seq).toBe(t.before.at(-1).seq);
    if (which === "return from full-width side") await fullSide(f, "side-A");
    const impl = mocks.request.getMockImplementation()!;
    const sent: number[] = [];
    let delay = true,
      release!: () => void;
    const wait = new Promise<void>((res) => {
      release = res;
    });
    mocks.request.mockImplementation(async (h, r: Request) => {
      if (delay && ["history", "poll", "poll_sync"].includes(r.method))
        await wait;
      if (r.method === "mark_session_unread" && !r.unread) {
        sent.push(r.expected_last_event_seq ?? -1);
        if (
          r.expected_last_event_seq !== undefined &&
          r.expected_last_event_seq < latest
        )
          return { kind: "session", session: t.early };
      }
      if (r.method === "sync_session_states")
        return {
          kind: "session_states",
          server_id: "fixture-srv",
          state_seq: t.update.state_seq,
          runtime_seq: t.update.runtime_seq,
          patches: [],
          upserts: [],
          reset: false,
        };
      return impl(h, r);
    });
    await f.rawState(t.update, t.after_row, t.after);
    expect([v.current.session?.status, v.current.session?.unread]).toEqual([
      "completed",
      true,
    ]);
    if (which === "already selected main")
      await act(async () => {
        v.current.openSession({ ...t.after_row, hostId: "local" });
        await flushReadRecovery();
      });
    else
      await act(async () => {
        updateWorkspace(v.current.workspaceId, {
          visible: false,
          expanded: false,
          conversationActive: true,
        });
        await flushReadRecovery();
      });
    expect(v.current.events.at(-1)?.seq).toBe(old);
    expect(f.serverUnread()).toBe(true);
    await f.emitSessionEvents(
      t.after_row,
      t.after.filter((e: Event) => e.seq > old),
    );
    delay = false;
    await act(async () => {
      release();
      await vi.advanceTimersByTimeAsync(10000);
    });
    const after = [
      v.current.events.at(-1)?.seq,
      f.serverUnread(),
      v.current.session?.unread,
    ];
    expect(after).toEqual([latest, false, false]);
    expect(sent.at(-1)).toBe(latest);
  },
);
