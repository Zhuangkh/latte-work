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

it.each([
  "response before the transcript",
  "transcript before the response",
] as const)("finishes the main acknowledgement for %s", async (order) => {
  const t = wire.main;
  const old = t.before.at(-1).seq;
  const latest = t.after.at(-1).seq;
  const f = await reviewFixture(t.before_row, "local", true, {
    baseline: t.baseline,
    events: t.before,
  });
  const v = f.hook.result;
  await fullSide(f, "side-A");
  const base = mocks.request.getMockImplementation()!;
  const sent: number[] = [];
  let releaseReceipt!: () => void;
  const waitReceipt = new Promise<void>((resolve) => {
    releaseReceipt = resolve;
  });
  let releaseFetch!: () => void;
  const waitFetch = new Promise<void>((resolve) => {
    releaseFetch = resolve;
  });
  let fetchAllowed = false;
  mocks.request.mockImplementation(async (h, r: Request) => {
    if (!fetchAllowed && ["history", "poll", "poll_sync"].includes(r.method))
      await waitFetch;
    if (r.method === "mark_session_unread" && !r.unread) {
      sent.push(r.expected_last_event_seq ?? -1);
      if (
        r.expected_last_event_seq !== undefined &&
        r.expected_last_event_seq < latest
      ) {
        await waitReceipt;
        return { kind: "session", session: t.early };
      }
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
    return base(h, r);
  });
  await f.rawState(t.update, t.after_row, t.after);
  await act(async () => {
    updateWorkspace(v.current.workspaceId, {
      visible: false,
      expanded: false,
      conversationActive: true,
    });
    await flushReadRecovery();
  });
  expect([v.current.events.at(-1)?.seq, f.serverUnread(), sent]).toEqual([
    old,
    true,
    [old],
  ]);
  if (order === "response before the transcript")
    await act(async () => {
      releaseReceipt();
      await flushReadRecovery();
    });
  await f.emitSessionEvents(
    t.after_row,
    t.after.filter((e: Event) => e.seq > old),
  );
  expect(v.current.events.at(-1)?.seq).toBe(latest);
  if (order === "transcript before the response")
    await act(async () => {
      releaseReceipt();
      await flushReadRecovery();
    });
  await act(async () => {
    fetchAllowed = true;
    releaseFetch();
    await vi.advanceTimersByTimeAsync(60000);
  });
  const end = [
    v.current.events.at(-1)?.seq,
    f.serverUnread(),
    v.current.session?.unread,
  ];
  const all = [...sent];
  expect(end).toEqual([latest, false, false]);
  expect(all.at(-1)).toBe(latest);
});
it.each([
  "completion arrives as an upsert",
  "completion arrives as a patch",
] as const)(
  "retires an unselected owner's obsolete task reason after an authoritative read, %s",
  async (mode) => {
    const t = wire.coalesced;
    const f = await reviewFixture(t.before_row, "local", true, {
      baseline: t.baseline,
      events: t.before,
    });
    const v = f.hook.result;
    await moveToOther(f);
    const pr = t.update.upserts[0];
    const bg = pr.background_unread_seq;
    const frame = (
      state: number,
      row: Session,
      events: Event[],
      unreadSeq: number,
      asPatch = false,
    ) => {
      const fields = {
        updated_at: pr.updated_at + state,
        last_event_seq: events.at(-1)!.seq,
        unread_seq: unreadSeq,
        background_unread_seq: bg,
      };
      return {
        kind: "session_states",
        server_id: "fixture-srv",
        state_seq: state,
        runtime_seq: t.update.runtime_seq,
        reset: false,
        upserts: asPatch ? [] : [{ session: row, ...fields }],
        patches: asPatch
          ? [
              {
                id: row.id,
                project_id: row.project_id,
                status: row.status,
                unread: row.unread,
                archived: false,
                ...fields,
              },
            ]
          : [],
      };
    };
    const state = t.update.state_seq;
    await f.rawState(
      mode === "completion arrives as an upsert"
        ? t.update
        : frame(state, t.after_row, t.after, bg, true),
      t.after_row,
      t.after,
    );
    expect([v.current.sessionId, f.receipts(), f.serverUnread()]).toEqual([
      "other",
      0,
      true,
    ]);
    // A second connected client explicitly acknowledged this existing task on the server.
    await f.rawState(
      frame(state + 1, t.current, t.after, bg, true),
      t.current,
      t.after,
    );
    expect(f.serverUnread()).toBe(false);
    const ev = (seq: number, event: any) => ({
      seq,
      at: seq,
      session_id: "s",
      event,
    });
    const next = t.after.at(-1).seq + 1;
    const running: Session = {
      ...t.before_row,
      status: "running",
      unread: false,
    };
    const active = [
      ...t.after,
      ev(next, {
        kind: "user",
        request_id: "turn-2",
        text: "another main turn",
      }),
      ev(next + 1, { kind: "state", status: "running", message: null }),
    ];
    await f.rawState(frame(state + 4, running, active, bg), running, active);
    const end = [
      ...active,
      ev(next + 2, { kind: "text", text: "new main-only reply" }),
      ev(next + 3, { kind: "state", status: "completed", message: null }),
    ];
    await f.rawState(
      frame(state + 8, t.after_row, end, state + 7),
      t.after_row,
      end,
    );
    await act(async () => {
      v.current.openSession({ ...t.after_row, hostId: "local" });
      await vi.advanceTimersByTimeAsync(1000);
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(v.current.events.at(-1)?.seq).toBe(next + 3);
    const before = [f.receipts(), f.serverUnread(), v.current.session?.unread];
    await act(async () => {
      updateWorkspace(v.current.workspaceId, {
        visible: true,
        expanded: true,
        conversationActive: false,
        current: "subagents",
        tabs: [{ id: "subagents", kind: "subagents" }],
      });
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(before).toEqual([1, false, false]);
  },
);
