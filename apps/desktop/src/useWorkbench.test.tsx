// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  renderHook,
  screen,
} from "@testing-library/react";
import { MessageQueue } from "./MessageQueue";
import { renderWithStatus } from "./test/renderWithStatus";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  HOST_DISCONNECTED_EVENT,
  HostConnectionError,
} from "./connectionErrors";
import { useWorkbench } from "./useWorkbench";
import {
  openSideChatTab,
  openSubagents,
  SIDEBAR_HANDLE_WIDTH,
  STAGE_ISLAND_INSET,
  updateWorkspace,
  WORKSPACE_HANDLE_WIDTH,
} from "./workspaceState";
import { HOST_STREAM_EVENT, ServerRequestError } from "./api";
import { HOST_SESSION_STATES_EVENT } from "./sessionStateSync";
import type {
  ComposerPredictionSnapshot as Snapshot,
  Event,
  Request,
  Response as ProtocolResponse,
  Session,
  SessionStatePatch,
} from "./protocol";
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
const ready = (source = "A", seq = 10, text = "补充测试"): Snapshot => ({
  status: "ready",
  source_request_id: source,
  source_user_seq: seq,
  generation_id: `generation-${source}`,
  suggestion: text,
});
const userEvent = (source: string, seq: number): Event => ({
  seq,
  at: 1,
  session_id: "s",
  event: { kind: "user", request_id: source, text: source },
});
const standaloneReads = () =>
  mocks.request.mock.calls.filter(
    ([, r]) => r.method === "composer_prediction",
  );
function predictionFixture(windowed = false) {
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "server-local",
    composer_predictions: true,
    history_window: windowed,
    agents: [{ id: "claude", available: true }],
  });
  const base = mocks.request.getMockImplementation()!;
  const frame: { snapshot: Snapshot | null | undefined; events: Event[] } = {
    snapshot: ready(),
    events: [userEvent("A", 10)],
  };
  mocks.request.mockImplementation(async (host, r) => {
    // A standalone optional read would never return (and used to block the live loop).
    if (r.method === "composer_prediction") return new Promise(() => {});
    if (r.method === "poll" || r.method === "history")
      return {
        kind: r.method === "history" ? "history" : "events",
        session: session(),
        events: frame.events,
        has_more: windowed && r.method === "history" && r.before === null,
        needs_earlier: false,
        before: 20,
        ...(frame.snapshot === undefined
          ? {}
          : { composer_prediction: frame.snapshot }),
      };
    return base(host, r);
  });
  return frame;
}
async function openPredictionFixture() {
  const view = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    view.result.current.openSession({ ...session(), hostId: "local" }),
  );
  return view;
}
it("consumes piggyback predictions while a standalone read would hang, without blocking main polls or creating turns", async () => {
  const frame = predictionFixture();
  frame.snapshot = { ...ready(), status: "pending", suggestion: null };
  const view = await openPredictionFixture();
  expect(standaloneReads()).toHaveLength(0);
  frame.snapshot = ready();
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toMatchObject({
    suggestion: "补充测试",
    source_request_id: "A",
  });
  frame.events = [
    {
      seq: 11,
      at: 1,
      session_id: "s",
      event: { kind: "text", text: "Live output" },
    },
  ];
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(view.result.current.events.at(-1)?.seq).toBe(11);
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "poll").length,
  ).toBeGreaterThan(3);
  expect(standaloneReads()).toHaveLength(0);
  expect(
    mocks.request.mock.calls.some(([, r]) =>
      ["send", "send_queued", "create_session"].includes(r.method),
    ),
  ).toBe(false);
});
it.each(["pending", "failed", "mismatch"])(
  "clears the previous ready prediction when a fast external turn snapshot is %s",
  async (outcome) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    expect(view.result.current.composerPrediction?.suggestion).toBe("补充测试");
    frame.events = [userEvent("B", 30)];
    frame.snapshot =
      outcome === "mismatch"
        ? ready("A", 10)
        : {
            ...ready("B", 30),
            status: outcome as "pending" | "failed",
            suggestion: null,
          };
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(
      view.result.current.composerPrediction?.suggestion ?? null,
    ).toBeNull();
    expect(standaloneReads()).toHaveLength(0);
  },
);
it.each(["none", "unsupported", "failed", "missing", "null"])(
  "keeps main polling and the default composer for %s, never falling back despite Hello true",
  async (outcome) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    expect(view.result.current.composerPrediction?.suggestion).toBe("补充测试");
    frame.snapshot =
      outcome === "missing"
        ? undefined
        : outcome === "null"
          ? null
          : {
              ...ready(),
              status: outcome as "none" | "unsupported" | "failed",
              suggestion: null,
            };
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    expect(
      view.result.current.composerPrediction?.suggestion ?? null,
    ).toBeNull();
    expect(standaloneReads()).toHaveLength(0);
    frame.snapshot = ready();
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe("补充测试");
  },
);
it("does not impose the old 35s pending deadline and suppresses hidden composer snapshots", async () => {
  const frame = predictionFixture();
  frame.snapshot = { ...ready(), status: "pending", suggestion: null };
  const view = await openPredictionFixture();
  act(() => view.result.current.setPredictionVisible(false));
  frame.snapshot = ready();
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
  act(() => view.result.current.setPredictionVisible(true));
  frame.snapshot = { ...ready(), status: "pending", suggestion: null };
  await act(async () => vi.advanceTimersByTimeAsync(60_000));
  frame.snapshot = ready();
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe("补充测试");
  expect(standaloneReads()).toHaveLength(0);
});
it("accepts the latest window snapshot without its source User event or loading older history", async () => {
  const frame = predictionFixture(true);
  frame.events = [
    {
      seq: 100,
      at: 1,
      session_id: "s",
      event: { kind: "text", text: "Truncated final reply" },
    },
  ];
  const view = await openPredictionFixture();
  expect(view.result.current.composerPrediction?.suggestion).toBe("补充测试");
  expect(view.result.current.hasEarlierHistory).toBe(true);
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "history"),
  ).toHaveLength(1);
});
it("advances known A10 to server B30 without User B and rejects a late A10 snapshot", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  frame.events = [];
  frame.snapshot = ready("B", 30, "New suggestion");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.source_request_id).toBe("B");
  frame.snapshot = ready("A", 10, "Old suggestion");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.source_request_id).toBe("B");
});
it("rejects same-seq different-source conflicts", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  frame.events = [];
  frame.snapshot = ready("B", 10, "Conflicting suggestion");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.source_request_id).toBe("A");
});
it("does not let an invalid observed User request ID poison the source frontier", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  frame.events = [userEvent("", 90), userEvent("   ", 100)];
  frame.snapshot = ready("B", 30, "New suggestion");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.source_request_id).toBe("B");
});
it.each(["A", "B"])(
  "earlier page %s only changes transcript, not the live source frontier or prediction",
  async (source) => {
    const frame = predictionFixture(true);
    frame.events = [userEvent("B", 30)];
    frame.snapshot = ready("B", 30, "Live suggestion");
    const view = await openPredictionFixture();
    frame.events = [userEvent(source, source === "A" ? 10 : 100)];
    frame.snapshot = ready(
      source,
      source === "A" ? 10 : 100,
      "Page suggestion",
    );
    await act(async () => view.result.current.loadEarlierHistory());
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Live suggestion",
    );
    frame.events = [];
    frame.snapshot = ready("B", 30, "Refreshed live suggestion");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Refreshed live suggestion",
    );
  },
);
it("keeps a source frontier monotonic across same-connection navigation", async () => {
  const frame = predictionFixture();
  frame.snapshot = ready("B", 30);
  frame.events = [userEvent("B", 30)];
  const view = await openPredictionFixture();
  await act(async () => view.result.current.createSession());
  frame.snapshot = ready("A", 10, "Old suggestion");
  frame.events = [userEvent("A", 10)];
  await act(async () =>
    view.result.current.openSession({ ...session(), hostId: "local" }),
  );
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
});
it.each(["navigate", "reconnect", "send"])(
  "discards a delayed main frame after %s",
  async (action) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let finish!: (value: unknown) => void;
    let delayed = true;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued")
        return { kind: "accepted", duplicate: true };
      if (
        r.method === "poll" &&
        r.after !== Number.MAX_SAFE_INTEGER &&
        delayed
      ) {
        delayed = false;
        return new Promise((resolve) => {
          finish = resolve;
        });
      }
      return base(host, r);
    });
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(finish).toBeTypeOf("function");
    if (action === "navigate")
      await act(async () => view.result.current.createSession());
    if (action === "reconnect") {
      frame.snapshot = { ...ready(), status: "none", suggestion: null };
      await act(async () =>
        view.result.current.refreshHost(view.result.current.host),
      );
    }
    if (action === "send")
      await act(async () => {
        await view.result.current.send("New turn", null, null, null);
      });
    await act(async () =>
      finish({
        kind: "events",
        session: session(),
        events: [userEvent("B", 30)],
        has_more: false,
        composer_prediction: ready("B", 30, "Late suggestion"),
      }),
    );
    expect(
      view.result.current.composerPrediction?.suggestion ?? null,
    ).toBeNull();
  },
);
const handoffEvent = (source: string, seq: number): Event => ({
  seq,
  at: 1,
  session_id: "s",
  event: { kind: "queued_message_sent", request_id: source, text: source },
});
it.each(["live", "staggered", "early", "reconnect"])(
  "recovers three unknown C/D/E sends after exact matching facts via %s",
  async (arrival) => {
    const frame = predictionFixture(arrival === "early");
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    const ids: string[] = [];
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        ids.push(r.request_id);
        throw new ServerRequestError("admission_unknown", "unknown");
      }
      return base(host, r);
    });
    for (const text of ["C", "D", "E"])
      await act(async () => {
        expect(await view.result.current.send(text, null, null, null)).toBe(
          false,
        );
      });
    frame.events = [];
    frame.snapshot = ready("F", 70, "Later known source");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    if (arrival === "reconnect")
      await act(async () =>
        view.result.current.refreshHost(view.result.current.host),
      );
    if (arrival === "staggered") {
      frame.events = [handoffEvent(ids[0], 40), userEvent(ids[2], 60)];
      await act(async () => vi.advanceTimersByTimeAsync(650));
      expect(view.result.current.composerPrediction).toBeNull();
      frame.events = [userEvent(ids[1], 50)];
    } else
      frame.events = [
        userEvent(ids[2], 60),
        handoffEvent(ids[0], 40),
        userEvent(ids[1], 50),
      ];
    if (arrival === "early") {
      await act(async () => {
        await view.result.current.loadEarlierHistory();
      });
      expect(view.result.current.composerPrediction).toBeNull();
      frame.events = [];
    }
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Later known source",
    );
    expect(standaloneReads()).toHaveLength(0);
    expect(ids).toHaveLength(3);
  },
);
it("uses an earlier untracked handoff only as a blocking fence, not a User frontier or page snapshot", async () => {
  const frame = predictionFixture(true);
  frame.snapshot = ready("D", 50, "Displayed");
  const view = await openPredictionFixture();
  expect(view.result.current.composerPrediction?.suggestion).toBe("Displayed");
  frame.events = [
    handoffEvent("Older resolved C", 55),
    userEvent("Unrelated page User", 200),
  ];
  frame.snapshot = ready("Unrelated page User", 200, "Do not publish");
  await act(async () => {
    await view.result.current.loadEarlierHistory();
  });
  expect(view.result.current.composerPrediction).toBeNull();
  frame.events = [];
  frame.snapshot = ready("D", 50, "Before H55");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
  frame.snapshot = ready("E", 60, "After H55 without page User frontier");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "After H55 without page User frontier",
  );
});
it("updates the blocking fence when a resolved older C is legitimately handed off again", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  const ids: string[] = [];
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "send_queued") {
      ids.push(r.request_id);
      if (ids.length === 3)
        throw new ServerRequestError("send_not_admitted", "rejected");
      return { kind: "message_queued", duplicate: false };
    }
    return base(host, r);
  });
  await act(async () => {
    await view.result.current.send("C", null, null, null);
  });
  frame.events = [handoffEvent(ids[0], 40)];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  await act(async () => {
    await view.result.current.send("D", null, null, null);
  });
  frame.events = [handoffEvent(ids[1], 45)];
  frame.snapshot = ready("F", 50, "Before redispatch");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  await act(async () => {
    await view.result.current.send("E", null, null, null);
  });
  frame.events = [];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Before redispatch",
  );
  frame.events = [handoffEvent(ids[0], 55)];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
  frame.events = [];
  frame.snapshot = ready("G", 60, "After redispatch");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "After redispatch",
  );
});
it.each([
  ["cancel", "during"],
  ["take", "during"],
  ["cancel", "after"],
  ["take", "after"],
])(
  "retires authoritative %s for pending C %s E rejection",
  async (_action, timing) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let id = "";
    let rejectE!: (error: Error) => void;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        if (!id) {
          id = r.request_id;
          throw new ServerRequestError("admission_unknown", "unknown");
        }
        return new Promise((_, reject) => {
          rejectE = reject;
        });
      }
      return base(host, r);
    });
    await act(async () => {
      await view.result.current.send("C", null, null, null);
    });
    let submitted!: Promise<boolean>;
    await act(async () => {
      submitted = view.result.current.send("E", null, null, null);
    });
    if (timing === "during")
      act(() => view.result.current.captureQueuedPredictionRetirement(id)());
    await act(async () => {
      rejectE(new ServerRequestError("send_not_admitted", "rejected"));
      await submitted;
    });
    if (timing === "after")
      act(() => view.result.current.captureQueuedPredictionRetirement(id)());
    frame.events = [];
    frame.snapshot = ready("D", 50, "After authoritative retirement");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "After authoritative retirement",
    );
  },
);
it.each(["different", "same"])(
  "retains an earlier unknown Send after a %s-ID attempt is not admitted",
  async (identity) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let count = 0;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued")
        throw new ServerRequestError(
          ++count === 1 ? "admission_unknown" : "send_not_admitted",
          "error",
        );
      return base(host, r);
    });
    await act(async () => {
      expect(await view.result.current.send("C", null, null, null)).toBe(false);
    });
    await act(async () => {
      expect(
        await view.result.current.send(
          identity === "same" ? "C" : "E",
          null,
          null,
          null,
        ),
      ).toBe(false);
    });
    frame.events = [];
    frame.snapshot = ready("A", 10, "Must not revive");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    const firstId = mocks.request.mock.calls.find(
      ([, r]) => r.method === "send_queued",
    )![1].request_id;
    frame.events = [handoffEvent(firstId, 40)];
    frame.snapshot = ready("D", 50, "After original handoff");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "After original handoff",
    );
  },
);
it.each(["user", "handoff"])(
  "harvests fallback C %s facts while E is pending before E rejection",
  async (fact) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let original = "";
    let rejectE!: (error: Error) => void;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        if (!original) {
          original = r.request_id;
          throw new ServerRequestError("admission_unknown", "unknown");
        }
        return new Promise((_, reject) => {
          rejectE = reject;
        });
      }
      return base(host, r);
    });
    await act(async () => {
      await view.result.current.send("C", null, null, null);
    });
    let pending!: Promise<boolean>;
    await act(async () => {
      pending = view.result.current.send("E", null, null, null);
    });
    frame.events = [
      fact === "user" ? userEvent(original, 40) : handoffEvent(original, 40),
    ];
    frame.snapshot = ready("A", 10);
    await act(async () => vi.advanceTimersByTimeAsync(650));
    await act(async () => {
      rejectE(new ServerRequestError("send_not_admitted", "rejected"));
      expect(await pending).toBe(false);
    });
    frame.events = [];
    frame.snapshot = ready("A", 10, "Before updated fallback");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    frame.snapshot = ready("D", 50, "After updated fallback");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "After updated fallback",
    );
  },
);
it("withdraws D50 when a stale cached source contradicts known User C40", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let id = "";
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? ((id = r.request_id), { kind: "message_queued", duplicate: false })
      : base(host, r),
  );
  await act(async () => {
    await view.result.current.send("C", null, null, null);
  });
  frame.events = [userEvent(id, 40)];
  frame.snapshot = ready("D", 50, "Displayed");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe("Displayed");
  frame.events = [];
  frame.snapshot = ready(id, 45, "Contradictory stale User cache");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
});
it("preserves C handoff40 when a newer E send is explicitly rejected", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let source = "";
  let reject = false;
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "send_queued") {
      if (reject) throw new ServerRequestError("send_not_admitted", "rejected");
      source = r.request_id;
      return { kind: "message_queued", duplicate: false };
    }
    return base(host, r);
  });
  await act(async () => {
    await view.result.current.send("C", null, null, null);
  });
  frame.events = [handoffEvent(source, 40)];
  frame.snapshot = ready("A", 10);
  await act(async () => vi.advanceTimersByTimeAsync(650));
  reject = true;
  await act(async () => {
    expect(await view.result.current.send("E", null, null, null)).toBe(false);
  });
  frame.events = [];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
  frame.snapshot = ready("D", 50, "After retained C");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "After retained C",
  );
});
it.each(["user", "handoff", "conflict"])(
  "preserves %s facts on same-ID duplicate retry without receipt replay",
  async (fact) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const id = "00000000-0000-4000-8000-000000000000";
    vi.spyOn(crypto, "randomUUID").mockReturnValue(id);
    const base = mocks.request.getMockImplementation()!;
    mocks.request.mockImplementation(async (host, r) =>
      r.method === "send_queued"
        ? { kind: "message_queued", duplicate: true }
        : base(host, r),
    );
    await act(async () => {
      await view.result.current.send("C", null, null, null);
    });
    frame.events =
      fact === "conflict"
        ? [userEvent(id, 40), userEvent(id, 45)]
        : fact === "user"
          ? [userEvent(id, 40)]
          : [handoffEvent(id, 40)];
    frame.snapshot = ready("A", 10);
    await act(async () => vi.advanceTimersByTimeAsync(650));
    frame.events = [];
    await act(async () => {
      await view.result.current.send("C", null, null, null);
    });
    frame.snapshot = ready("D", 50, "After retry");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion ?? null).toBe(
      fact === "conflict" ? null : "After retry",
    );
    if (fact === "conflict") {
      // A newly observed User would unlock a reset record, but must not erase conflict.
      frame.events = [userEvent(id, 60)];
      frame.snapshot = ready("E", 70, "Must remain conflicted");
      await act(async () => vi.advanceTimersByTimeAsync(650));
      expect(view.result.current.composerPrediction).toBeNull();
    }
  },
);
it.each([
  ["live", "stale"],
  ["live", "missing"],
  ["early", "stale"],
  ["early", "missing"],
])(
  "withdraws displayed D50 when %s matching handoff advances to H55 with %s snapshot",
  async (arrival, snapshot) => {
    const frame = predictionFixture(arrival === "early");
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let id = "";
    mocks.request.mockImplementation(async (host, r) =>
      r.method === "send_queued"
        ? ((id = r.request_id), { kind: "message_queued", duplicate: false })
        : base(host, r),
    );
    await act(async () => {
      await view.result.current.send("C", null, null, null);
    });
    frame.events = [handoffEvent(id, 40)];
    frame.snapshot = ready("D", 50, "Displayed");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Displayed",
    );
    frame.events = [handoffEvent(id, 55)];
    frame.snapshot =
      snapshot === "stale" ? ready("A", 10, "Stale frame") : undefined;
    if (arrival === "early")
      await act(async () => {
        await view.result.current.loadEarlierHistory();
      });
    else await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    frame.events = [];
    frame.snapshot = ready("D", 50, "Cannot revive before H55");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    frame.snapshot = ready("E", 60, "After H55");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "After H55",
    );
  },
);
it.each(["live", "early"])(
  "preserves displayed D50 across legitimate H45 from %s without advancing frontier from an earlier page",
  async (arrival) => {
    const frame = predictionFixture(arrival === "early");
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let id = "";
    mocks.request.mockImplementation(async (host, r) =>
      r.method === "send_queued"
        ? ((id = r.request_id), { kind: "message_queued", duplicate: false })
        : base(host, r),
    );
    await act(async () => {
      await view.result.current.send("C", null, null, null);
    });
    frame.events = [handoffEvent(id, 40)];
    frame.snapshot = ready("D", 50, "Displayed");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    frame.events = [
      handoffEvent(id, 45),
      ...(arrival === "early" ? [userEvent("Unrelated", 200)] : []),
    ];
    frame.snapshot = ready("A", 10, "Stale");
    if (arrival === "early")
      await act(async () => {
        await view.result.current.loadEarlierHistory();
      });
    else await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Displayed",
    );
    frame.events = [];
    frame.snapshot = ready("D", 50, "D frontier still live");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "D frontier still live",
    );
  },
);
it.each([
  [new ServerRequestError("send_not_admitted", "rejected"), true],
  [new ServerRequestError("request_failed", "rejected"), false],
  [new ServerRequestError("admission_unknown", "unknown"), false],
  [new HostConnectionError("local", "disconnected"), false],
  [new Error("send_not_admitted"), false],
])(
  "retires only explicitly unadmitted provisional sends (%#)",
  async (error, restores) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") throw error;
      return base(host, r);
    });
    await act(async () => {
      expect(
        await view.result.current.send("Rejected turn", null, null, null),
      ).toBe(false);
    });
    frame.events = [];
    frame.snapshot = ready("B", 30, "Later source");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion ?? null).toBe(
      restores ? "Later source" : null,
    );
    expect(
      mocks.request.mock.calls.filter(([, r]) => r.method === "send_queued"),
    ).toHaveLength(1);
    expect(standaloneReads()).toHaveLength(0);
  },
);
it.each([
  ["send_not_admitted", true],
  ["request_failed", false],
  ["admission_unknown", false],
] as const)(
  "uses a new ID after changing a rejected model, restoring future predictions only for %s",
  async (code, restores) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    const sends: Extract<Request, { method: "send_queued" }>[] = [];
    mocks.request.mockImplementation(async (host, r: Request) => {
      if (r.method === "send_queued") {
        sends.push(r);
        if (r.model === "removed-model")
          throw new ServerRequestError(code, "Selected model is unavailable");
        return { kind: "accepted", duplicate: false };
      }
      return base(host, r);
    });
    const draft = "Continue with the same draft";
    await act(async () => {
      expect(
        await view.result.current.send(draft, "removed-model", null, null),
      ).toBe(false);
    });
    expect(view.result.current.error).toContain(
      "Selected model is unavailable",
    );
    frame.events = [];
    frame.snapshot = ready("B", 30, "Before explicit retry");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(sends).toHaveLength(1);
    expect(view.result.current.composerPrediction?.suggestion ?? null).toBe(
      restores ? "Before explicit retry" : null,
    );
    await act(async () => {
      expect(
        await view.result.current.send(draft, "valid-model", null, null),
      ).toBe(true);
    });
    expect(sends).toHaveLength(2);
    expect(sends[1]).toMatchObject({ text: draft, model: "valid-model" });
    expect(sends[1].request_id).not.toBe(sends[0].request_id);
    expect(view.result.current.composerPrediction).toBeNull();
    status = "running";
    frame.events = [
      {
        ...userEvent(sends[1].request_id, 40),
        event: { kind: "user", request_id: sends[1].request_id, text: draft },
      },
    ];
    frame.snapshot = undefined;
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    status = "completed";
    frame.events = [
      {
        seq: 41,
        at: 1,
        session_id: "s",
        event: { kind: "state", status: "completed", message: null },
      },
    ];
    frame.snapshot = ready(sends[1].request_id, 40, "After valid model turn");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion ?? null).toBe(
      restores ? "After valid model turn" : null,
    );
    expect(sends).toHaveLength(2);
    expect(standaloneReads()).toHaveLength(0);
  },
);
it("retains the rejected request ID for an explicit same-parameter retry", async () => {
  predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  const sends: Extract<Request, { method: "send_queued" }>[] = [];
  mocks.request.mockImplementation(async (host, r: Request) => {
    if (r.method === "send_queued") {
      sends.push(r);
      if (sends.length === 1)
        throw new ServerRequestError("send_not_admitted", "Model unavailable");
      return { kind: "accepted", duplicate: false };
    }
    return base(host, r);
  });
  await act(async () => {
    expect(
      await view.result.current.send(
        "Retained draft",
        "same-model",
        null,
        null,
      ),
    ).toBe(false);
  });
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(sends).toHaveLength(1);
  await act(async () => {
    expect(
      await view.result.current.send(
        "Retained draft",
        "same-model",
        null,
        null,
      ),
    ).toBe(true);
  });
  expect(sends).toHaveLength(2);
  expect(sends[1]).toEqual(sends[0]);
});
it("does not retire a User-observed send on a late unadmitted error", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let rejectSend!: (error: Error) => void;
  let source = "";
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "send_queued") {
      source = r.request_id;
      return new Promise((_, reject) => {
        rejectSend = reject;
      });
    }
    return base(host, r);
  });
  let submitted!: Promise<boolean>;
  await act(async () => {
    submitted = view.result.current.send("Turn", null, null, null);
  });
  frame.events = [userEvent(source, 40)];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  await act(async () => {
    rejectSend(new ServerRequestError("send_not_admitted", "rejected"));
    await submitted;
  });
  frame.events = [];
  frame.snapshot = ready("B", 30, "Old source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
  frame.snapshot = ready("D", 50, "Later source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Later source",
  );
});
it.each(["none", "cancel", "take", "rejection"])(
  "retains a handoff fence without a User across %s",
  async (retirement) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let source = "";
    let rejectSend!: (error: Error) => void;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        source = r.request_id;
        if (retirement === "rejection")
          return new Promise((_, reject) => {
            rejectSend = reject;
          });
        return { kind: "message_queued", duplicate: false };
      }
      return base(host, r);
    });
    let submitted!: Promise<boolean>;
    await act(async () => {
      submitted = view.result.current.send("Steer", null, null, null);
    });
    const retire =
      view.result.current.captureQueuedPredictionRetirement(source);
    frame.events = [handoffEvent(source, 40)];
    frame.snapshot = ready("A", 10, "Old source");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    if (retirement === "rejection")
      await act(async () => {
        rejectSend(new ServerRequestError("send_not_admitted", "rejected"));
        await submitted;
      });
    else {
      await submitted;
      if (retirement !== "none") act(() => retire());
    }
    frame.events = [];
    // A handoff must not become a User anchor or allow equal/older cache sources.
    frame.snapshot = ready(source, 40, "Not a User");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    frame.snapshot = ready("D", 50, "After steering");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "After steering",
    );
    expect(standaloneReads()).toHaveLength(0);
  },
);
it.each(["request", "event-session", "frame-session", "frame-project"])(
  "rejects a foreign %s handoff as Send evidence",
  async (foreign) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let source = "";
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        source = r.request_id;
        return { kind: "message_queued", duplicate: false };
      }
      if (r.method === "poll" && r.after !== Number.MAX_SAFE_INTEGER) {
        const event = handoffEvent(
          foreign === "request" ? "foreign" : source,
          40,
        );
        return {
          kind: "events",
          session: {
            ...session(),
            ...(foreign === "frame-session" ? { id: "foreign" } : {}),
            ...(foreign === "frame-project" ? { project_id: "foreign" } : {}),
          },
          events: [
            {
              ...event,
              session_id: foreign === "event-session" ? "foreign" : "s",
            },
          ],
          has_more: false,
          composer_prediction: ready("D", 50, "Foreign receipt"),
        };
      }
      return base(host, r);
    });
    await act(async () => {
      await view.result.current.send("Steer", null, null, null);
    });
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    mocks.request.mockImplementation(base);
    frame.events = [];
    frame.snapshot = ready("D", 50, "Still unconfirmed");
    // A mismatched frame is discarded by terminating its poll owner; reconnect
    // explicitly starts a valid owner without retaining the foreign receipt.
    if (foreign === "frame-session" || foreign === "frame-project")
      await act(async () =>
        view.result.current.refreshHost(view.result.current.host),
      );
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction).toBeNull();
    frame.events = [handoffEvent(source, 40)];
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Still unconfirmed",
    );
  },
);
it("retains handoff facts across same-server reconnect but rejects the old connection frame", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let source = "";
  let delayed = false;
  let finish!: (value: unknown) => void;
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "send_queued") {
      source = r.request_id;
      return { kind: "message_queued", duplicate: false };
    }
    if (r.method === "poll" && r.after !== Number.MAX_SAFE_INTEGER && delayed) {
      delayed = false;
      return new Promise((resolve) => {
        finish = resolve;
      });
    }
    return base(host, r);
  });
  await act(async () => {
    await view.result.current.send("Steer", null, null, null);
  });
  delayed = true;
  await act(async () => vi.advanceTimersByTimeAsync(650));
  frame.events = [];
  frame.snapshot = ready("D", 50, "No receipt yet");
  await act(async () =>
    view.result.current.refreshHost(view.result.current.host),
  );
  await act(async () =>
    finish({
      kind: "events",
      session: session(),
      events: [handoffEvent(source, 40)],
      has_more: false,
    }),
  );
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
  frame.events = [handoffEvent(source, 40)];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "No receipt yet",
  );
  frame.events = [];
  frame.snapshot = ready("A", 10, "Before handoff");
  await act(async () =>
    view.result.current.refreshHost(view.result.current.host),
  );
  expect(view.result.current.composerPrediction).toBeNull();
  frame.snapshot = ready("E", 60, "After retained handoff");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "After retained handoff",
  );
});
it("fails closed on contradictory User facts even after queue retirement", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let source = "";
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "send_queued") {
      source = r.request_id;
      return { kind: "message_queued", duplicate: false };
    }
    return base(host, r);
  });
  await act(async () => {
    await view.result.current.send("Steer", null, null, null);
  });
  frame.events = [userEvent(source, 40), userEvent(source, 45)];
  frame.snapshot = ready("D", 50, "Conflicting");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  act(() => view.result.current.captureQueuedPredictionRetirement(source)());
  frame.events = [];
  frame.snapshot = ready("E", 60, "Still conflicting");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction).toBeNull();
});
it("does not restore pre-send snapshots on later polls and accepts the new send source", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? { kind: "accepted", duplicate: true }
      : base(host, r),
  );
  await act(async () => {
    await view.result.current.send("New turn", null, null, null);
  });
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
  const source = mocks.request.mock.calls.find(
    ([, r]) => r.method === "send_queued",
  )![1].request_id;
  frame.events = [userEvent(source, 30)];
  frame.snapshot = ready(source, 30, "Next turn suggestion");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Next turn suggestion",
  );
});
it("requires evidence of the new local send before accepting a different newer cached source", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? { kind: "accepted", duplicate: true }
      : base(host, r),
  );
  await act(async () => {
    await view.result.current.send("New turn", null, null, null);
  });
  frame.events = [];
  frame.snapshot = ready("B", 30, "Unobserved pre-send source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
  const source = mocks.request.mock.calls.find(
    ([, r]) => r.method === "send_queued",
  )![1].request_id;
  frame.events = [userEvent(source, 40)];
  frame.snapshot = {
    ...ready(source, 40),
    status: "pending",
    suggestion: null,
  };
  await act(async () => vi.advanceTimersByTimeAsync(650));
  frame.events = [];
  frame.snapshot = ready("D", 50, "Later external source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Later external source",
  );
});
it.each([
  ["sending", "user"],
  ["old-epoch", "user"],
  ["sending", "handoff"],
  ["old-epoch", "handoff"],
])(
  "harvests the current Send fact during %s (%s), without publishing that frame's snapshot",
  async (phase, fact) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let finishSend!: (value: unknown) => void;
    let finishFrame!: (value: unknown) => void;
    let source = "";
    let delayed = phase === "old-epoch";
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        source = r.request_id;
        return new Promise((resolve) => {
          finishSend = resolve;
        });
      }
      if (r.method === "poll" && r.after !== Number.MAX_SAFE_INTEGER) {
        if (delayed) {
          delayed = false;
          return new Promise((resolve) => {
            finishFrame = resolve;
          });
        }
        if (phase === "sending" && r.after === 10)
          return {
            kind: "events",
            session: session(),
            events: [
              fact === "user"
                ? userEvent(source, 30)
                : handoffEvent(source, 30),
            ],
            has_more: false,
            composer_prediction: ready(source, 30, "Unsafe frame suggestion"),
          };
      }
      return base(host, r);
    });
    if (phase === "old-epoch")
      await act(async () => vi.advanceTimersByTimeAsync(650));
    let submitted!: Promise<boolean>;
    await act(async () => {
      submitted = view.result.current.send("New turn", null, null, null);
    });
    if (phase === "sending")
      await act(async () => vi.advanceTimersByTimeAsync(650));
    await act(async () => {
      finishSend({ kind: "accepted", duplicate: true });
      await submitted;
    });
    if (phase === "old-epoch")
      await act(async () =>
        finishFrame({
          kind: "events",
          session: session(),
          events: [
            fact === "user" ? userEvent(source, 30) : handoffEvent(source, 30),
          ],
          has_more: false,
          composer_prediction: ready(source, 30, "Unsafe frame suggestion"),
        }),
      );
    expect(view.result.current.composerPrediction).toBeNull();
    expect(view.result.current.events.at(-1)?.seq).toBe(30);
    frame.events = [];
    frame.snapshot = ready("D", 50, "Later external suggestion");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Later external suggestion",
    );
    expect(
      mocks.request.mock.calls.some(
        ([, r]) => r.method === "poll" && r.after === 30,
      ),
    ).toBe(true);
    expect(standaloneReads()).toHaveLength(0);
  },
);
it("retains the current Send barrier across a same-server reconnect before its User anchor is observed", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? { kind: "accepted", duplicate: true }
      : base(host, r),
  );
  await act(async () => {
    await view.result.current.send("New turn", null, null, null);
  });
  frame.events = [];
  frame.snapshot = ready("A", 10, "Pre-send cache");
  await act(async () =>
    view.result.current.refreshHost(view.result.current.host),
  );
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
  const source = mocks.request.mock.calls.find(
    ([, r]) => r.method === "send_queued",
  )![1].request_id;
  frame.snapshot = ready(source, 30, "Current Send suggestion");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Current Send suggestion",
  );
});
it.each(["cancel", "take"])(
  "restores later predictions after authoritative queued Send %s without a User event",
  async (action) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let source = "";
    let pending = true;
    const entry = () => ({
      request_id: source,
      text: "Queued instruction",
      model: null,
      effort: null,
      permission_mode: null,
      revision: 0,
      created_at: 1,
    });
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        source = r.request_id;
        return { kind: "message_queued", duplicate: false };
      }
      if (r.method === "message_queue")
        return {
          kind: "message_queue",
          entries: pending ? [entry()] : [],
          paused: false,
          reason: null,
        };
      if (r.method === "cancel_queued_message") {
        pending = false;
        return {
          kind: "message_queue",
          entries: [],
          paused: false,
          reason: null,
        };
      }
      if (r.method === "take_queued_message") {
        pending = false;
        return { kind: "queued_message_taken", entry: entry() };
      }
      return base(host, r);
    });
    await act(async () => {
      await view.result.current.send("Queued instruction", null, null, null);
    });
    renderWithStatus(
      <MessageQueue
        hostId="local"
        sessionId="s"
        connected
        active
        running
        revision="0"
        onEdit={vi.fn()}
        captureQueuedPredictionRetirement={
          view.result.current.captureQueuedPredictionRetirement
        }
      />,
    );
    await act(async () => {});
    if (action === "cancel")
      fireEvent.click(
        screen.getByRole("button", {
          name: "删除排队消息：Queued instruction",
        }),
      );
    else {
      fireEvent.click(
        screen.getByRole("button", {
          name: "排队消息更多操作：Queued instruction",
        }),
      );
      fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
    }
    await act(async () => {});
    frame.events = [];
    frame.snapshot = ready("D", 50, "Later external suggestion");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Later external suggestion",
    );
    expect(standaloneReads()).toHaveLength(0);
  },
);
it("does not let a captured queue retirement clear a newer Send with the same request ID", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  vi.spyOn(crypto, "randomUUID").mockReturnValue(
    "00000000-0000-4000-8000-000000000000",
  );
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? { kind: "message_queued", duplicate: true }
      : base(host, r),
  );
  await act(async () => {
    await view.result.current.send("Queued instruction", null, null, null);
  });
  const retireOld = view.result.current.captureQueuedPredictionRetirement(
    "00000000-0000-4000-8000-000000000000",
  );
  await act(async () => {
    await view.result.current.send("Queued instruction", null, null, null);
  });
  act(() => retireOld());
  frame.events = [];
  frame.snapshot = ready("D", 50, "Unconfirmed newer Send");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
});
it("keeps an observed Send source frontier after a late queue retirement", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let source = "";
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "send_queued") {
      source = r.request_id;
      return { kind: "message_queued", duplicate: false };
    }
    return base(host, r);
  });
  await act(async () => {
    await view.result.current.send("Queued instruction", null, null, null);
  });
  const retire = view.result.current.captureQueuedPredictionRetirement(source);
  frame.events = [userEvent(source, 40)];
  frame.snapshot = ready(source, 40, "Observed source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  act(() => retire());
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Observed source",
  );
  frame.events = [];
  frame.snapshot = ready("A", 10, "Older source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Observed source",
  );
});
it("does not let an old-server queue retirement clear a new-server Send barrier", async () => {
  const frame = predictionFixture();
  const view = await openPredictionFixture();
  vi.spyOn(crypto, "randomUUID").mockReturnValue(
    "00000000-0000-4000-8000-000000000000",
  );
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? { kind: "message_queued", duplicate: true }
      : base(host, r),
  );
  await act(async () => {
    await view.result.current.send("Queued instruction", null, null, null);
  });
  const retireOld = view.result.current.captureQueuedPredictionRetirement(
    "00000000-0000-4000-8000-000000000000",
  );
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "new-server",
    agents: [{ id: "claude", available: true }],
  });
  await act(async () =>
    view.result.current.refreshHost(view.result.current.host),
  );
  await act(async () => {
    await view.result.current.send("Queued instruction", null, null, null);
  });
  act(() => retireOld());
  frame.events = [];
  frame.snapshot = ready("D", 50, "Unconfirmed new-server source");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.composerPrediction?.suggestion ?? null).toBeNull();
});
it.each(["sending", "old-epoch"])(
  "rejects an older C40 cache after a same-connection %s frame contains current Send C40 and later User D50",
  async (phase) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    const base = mocks.request.getMockImplementation()!;
    let source = "";
    let finishSend!: (value: unknown) => void;
    let finishFrame!: (value: unknown) => void;
    let hold = phase === "old-epoch";
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        source = r.request_id;
        return new Promise((resolve) => {
          finishSend = resolve;
        });
      }
      if (r.method === "poll" && r.after !== Number.MAX_SAFE_INTEGER) {
        if (hold) {
          hold = false;
          return new Promise((resolve) => {
            finishFrame = resolve;
          });
        }
        if (phase === "sending" && r.after === 10)
          return {
            kind: "events",
            session: session(),
            events: [userEvent(source, 40), userEvent("D", 50)],
            has_more: false,
            composer_prediction: ready(source, 40, "Older C40 cache"),
          };
      }
      return base(host, r);
    });
    if (phase === "old-epoch")
      await act(async () => vi.advanceTimersByTimeAsync(650));
    let submitted!: Promise<boolean>;
    await act(async () => {
      submitted = view.result.current.send("New turn", null, null, null);
    });
    if (phase === "sending")
      await act(async () => vi.advanceTimersByTimeAsync(650));
    await act(async () => {
      finishSend({ kind: "accepted", duplicate: true });
      await submitted;
    });
    if (phase === "old-epoch")
      await act(async () =>
        finishFrame({
          kind: "events",
          session: session(),
          events: [userEvent(source, 40), userEvent("D", 50)],
          has_more: false,
          composer_prediction: ready(source, 40, "Older C40 cache"),
        }),
      );
    frame.events = [];
    frame.snapshot = ready(source, 40, "Older C40 cache");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(
      view.result.current.composerPrediction?.suggestion ?? null,
    ).toBeNull();
    frame.snapshot = ready("D", 50, "Current D50 cache");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Current D50 cache",
    );
  },
);
it.each(["user", "handoff"])(
  "harvests only the matching Send %s fact from an automatic earlier history page",
  async (fact) => {
    predictionFixture(true);
    const base = mocks.request.getMockImplementation()!;
    let source = "";
    let finishWindow!: (value: unknown) => void;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "send_queued") {
        source = r.request_id;
        return { kind: "accepted", duplicate: true };
      }
      if (r.method === "history" && r.before === null)
        return new Promise((resolve) => {
          finishWindow = resolve;
        });
      if (r.method === "history")
        return {
          kind: "history",
          session: session(),
          events: [
            fact === "user" ? userEvent(source, 40) : handoffEvent(source, 40),
            userEvent("Unrelated earlier-page source", 200),
            handoffEvent("Unrelated earlier-page handoff", 20),
          ],
          has_more: true,
          needs_earlier: false,
          before: 20,
          composer_prediction: ready(
            "Unrelated earlier-page source",
            200,
            "Never publish the page snapshot",
          ),
        };
      if (r.method === "poll")
        return {
          kind: "events",
          session: session(),
          events: [],
          has_more: false,
          composer_prediction: ready("D", 50, "Later live source"),
        };
      return base(host, r);
    });
    const view = await openPredictionFixture();
    await act(async () => {
      await view.result.current.send("New turn", null, null, null);
    });
    await act(async () =>
      finishWindow({
        kind: "history",
        session: session(),
        events: [
          {
            seq: 300,
            at: 1,
            session_id: "s",
            event: { kind: "text", text: "Most recent reply without User C" },
          },
        ],
        has_more: true,
        needs_earlier: true,
        before: 250,
        composer_prediction: ready(source, 40, "Old window snapshot"),
      }),
    );
    expect(view.result.current.composerPrediction).toBeNull();
    await act(async () => vi.advanceTimersByTimeAsync(0));
    expect(view.result.current.historyLoading).toBe(false);
    expect(view.result.current.composerPrediction).toBeNull();
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Later live source",
    );
    expect(standaloneReads()).toHaveLength(0);
  },
);
it.each(["invisible", "settings", "skills", "hidden", "sending"])(
  "retains a live external User frontier across %s publication gating and a tail without that User",
  async (gate) => {
    const frame = predictionFixture();
    const view = await openPredictionFixture();
    let finishSend!: (value: unknown) => void;
    let submitted!: Promise<boolean>;
    if (gate === "sending") {
      const base = mocks.request.getMockImplementation()!;
      mocks.request.mockImplementation(async (host, r) =>
        r.method === "send_queued"
          ? new Promise((resolve) => {
              finishSend = resolve;
            })
          : base(host, r),
      );
      await act(async () => {
        submitted = view.result.current.send(
          "Queued instruction",
          null,
          null,
          null,
        );
      });
    }
    if (gate === "invisible")
      act(() => view.result.current.setPredictionVisible(false));
    if (gate === "settings" || gate === "skills")
      act(() => view.result.current.setModal(gate));
    const visibility = vi.spyOn(document, "visibilityState", "get");
    if (gate === "hidden") visibility.mockReturnValue("hidden");
    // Native handoff/another client supplies a newer durable User while cache is still A10.
    frame.events = [userEvent("B", 30)];
    frame.snapshot = ready("A", 10, "Old main source");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(
      view.result.current.composerPrediction?.suggestion ?? null,
    ).toBeNull();
    frame.events = [];
    if (gate === "sending") {
      await act(async () => {
        finishSend({ kind: "message_queued", duplicate: false });
        await submitted;
      });
      const requestId = mocks.request.mock.calls.find(
        ([, r]) => r.method === "send_queued",
      )![1].request_id;
      // Model the already separately tested authoritative Cancel/Take callback.
      act(() =>
        view.result.current.captureQueuedPredictionRetirement(requestId)(),
      );
    }
    act(() => {
      view.result.current.setPredictionVisible(true);
      view.result.current.setModal(null);
    });
    visibility.mockReturnValue("visible");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(
      view.result.current.composerPrediction?.suggestion ?? null,
    ).toBeNull();
    frame.snapshot = ready("B", 30, "Current external source");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(view.result.current.composerPrediction?.suggestion).toBe(
      "Current external source",
    );
    expect(
      mocks.request.mock.calls.some(
        ([, r]) => r.method === "poll" && r.after === 30,
      ),
    ).toBe(true);
  },
);
it("does not query predictions on a legacy host", async () => {
  const view = await openPredictionFixture();
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(standaloneReads()).toHaveLength(0);
  expect(view.result.current.composerPrediction).toBeNull();
});
it("consumes only the initial live history snapshot while assembling earlier final-reply pages", async () => {
  predictionFixture(true);
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method !== "history") return base(host, r);
    return {
      kind: "history",
      session: session(),
      events: r.before === null ? [userEvent("B", 30)] : [userEvent("A", 10)],
      has_more: true,
      needs_earlier: r.before === null,
      before: r.before === null ? 20 : 5,
      composer_prediction:
        r.before === null
          ? ready("B", 30, "Live suggestion")
          : ready("A", 10, "Page suggestion"),
    };
  });
  const view = await openPredictionFixture();
  await act(async () => vi.advanceTimersByTimeAsync(0));
  expect(view.result.current.historyLoading).toBe(false);
  expect(view.result.current.events.map((event) => event.seq)).toEqual([
    10, 30,
  ]);
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "Live suggestion",
  );
});
it("captures the Send epoch before an initial History request starts", async () => {
  predictionFixture(true);
  const base = mocks.request.getMockImplementation()!;
  let finish!: (value: unknown) => void;
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "history")
      return new Promise((resolve) => {
        finish = resolve;
      });
    if (r.method === "send_queued")
      return { kind: "accepted", duplicate: true };
    return base(host, r);
  });
  const view = await openPredictionFixture();
  await act(async () => {
    await view.result.current.send("new input", null, null, null);
  });
  await act(async () =>
    finish({
      kind: "history",
      session: session(),
      events: [],
      has_more: false,
      needs_earlier: false,
      before: null,
      composer_prediction: ready("A", 10, "Pre-send snapshot"),
    }),
  );
  expect(view.result.current.historyLoading).toBe(false);
  expect(view.result.current.composerPrediction).toBeNull();
});
it("allows a new connection's source frontier to restart without restoring an old frame", async () => {
  const frame = predictionFixture();
  frame.snapshot = ready("B", 30);
  frame.events = [userEvent("B", 30)];
  const view = await openPredictionFixture();
  frame.snapshot = ready("A", 10, "New connection snapshot");
  frame.events = [];
  await act(async () =>
    view.result.current.refreshHost(view.result.current.host),
  );
  expect(view.result.current.composerPrediction?.suggestion).toBe(
    "New connection snapshot",
  );
});
it("retains real main transport disconnect handling without replaying a prompt", async () => {
  predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let fail = true;
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "poll" && fail) {
      fail = false;
      const failure = new HostConnectionError(host, "Main transport failed");
      window.dispatchEvent(
        new CustomEvent(HOST_DISCONNECTED_EVENT, { detail: failure }),
      );
      throw failure;
    }
    return base(host, r);
  });
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.connected).toBe(false);
  expect(view.result.current.composerPrediction).toBeNull();
  expect(view.result.current.error).toContain("Main transport failed");
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(view.result.current.connected).toBe(true);
  expect(standaloneReads()).toHaveLength(0);
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "send_queued"),
  ).toBe(false);
});
it("keeps ordinary main poll errors retryable instead of treating them as optional cache failures", async () => {
  predictionFixture();
  const view = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let fail = true;
  mocks.request.mockImplementation(async (host, r) => {
    if (r.method === "poll" && fail) {
      fail = false;
      throw new Error("Main read unavailable");
    }
    return base(host, r);
  });
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(view.result.current.connected).toBe(true);
  expect(view.result.current.error).toContain("Main read unavailable");
  const reads = mocks.request.mock.calls.filter(
    ([, r]) => r.method === "poll",
  ).length;
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "poll").length,
  ).toBeGreaterThan(reads);
  expect(standaloneReads()).toHaveLength(0);
});
const acknowledgements = () =>
  mocks.request.mock.calls.filter(
    ([, r]) => r.method === "mark_session_unread",
  );
it("keeps path syntax scoped to the target host's actual Hello", async () => {
  mocks.loadHosts.mockResolvedValue([
    { id: "local", name: "Local" },
    { id: "remote", name: "Remote", ssh: "fixture-host" },
  ]);
  mocks.connect.mockImplementation(async (host: { id: string }) => ({
    kind: "hello",
    server_id: `server-${host.id}`,
    agents: [],
    path_syntax: host.id === "local" ? "windows" : "posix",
  }));
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  expect(result.current.hostPathSyntax("local")).toBe("windows");
  const remote = result.current.hosts.find((host) => host.id === "remote")!;
  await act(async () => result.current.refreshHost(remote));
  expect(result.current.hostPathSyntax("remote")).toBe("posix");
  expect(result.current.hostPathSyntax("unknown")).toBeUndefined();
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "legacy",
    agents: [],
  });
  await act(async () => result.current.refreshHost(remote));
  expect(result.current.hostPathSyntax("remote")).toBeUndefined();
  expect(result.current.hostPathSyntax("local")).toBe("windows");
});
it.each(["local", "remote"])(
  "starts in a new task after relaunch even when a %s conversation was previously selected",
  async (targetHost) => {
    mocks.loadHosts.mockResolvedValue([
      { id: "local", name: "Local" },
      { id: "remote", name: "Remote", ssh: "fixture-host" },
    ]);
    const first = renderHook(useWorkbench);
    await act(async () => {});
    expect(first.result.current.sessionId).toBe("");
    expect(first.result.current.sessions).toHaveLength(1);
    expect(first.result.current.session).toBeUndefined();
    expect(mocks.request.mock.calls.some(([, r]) => r.method === "poll")).toBe(
      false,
    );
    await act(async () =>
      first.result.current.openSession({ ...session(), hostId: targetHost }),
    );
    expect(first.result.current.sessionId).toBe("s");
    await act(async () =>
      first.result.current.refreshHost(first.result.current.host),
    );
    expect(first.result.current.sessionId).toBe("s");
    first.unmount();
    mocks.request.mockClear();
    const reopened = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    expect(reopened.result.current.connected).toBe(true);
    expect(reopened.result.current.sessionId).toBe("");
    expect(reopened.result.current.session).toBeUndefined();
    expect(reopened.result.current.events).toEqual([]);
    expect(reopened.result.current.historyLoading).toBe(false);
    expect(reopened.result.current.sessions).toHaveLength(1);
    expect(
      mocks.request.mock.calls.some(([, r]) =>
        [
          "poll",
          "history",
          "open_agent_session",
          "create_session",
          "send",
          "mark_session_unread",
        ].includes(r.method),
      ),
    ).toBe(false);
  },
);
it("creates a new conversation on the first startup submission instead of sending to an existing one", async () => {
  const base = mocks.request.getMockImplementation()!;
  const created = { ...session(), id: "new", unread: false };
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "create_session")
      return { kind: "session", session: created };
    if (r.method === "send_queued")
      return { kind: "accepted", duplicate: false };
    if (r.method === "poll" && r.session_id === created.id)
      return {
        kind: "events",
        session: created,
        events: [],
        has_more: false,
      };
    return base(host, r);
  });
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  expect(result.current.sessionId).toBe("");
  await act(async () => {
    expect(await result.current.send("new task", null, null, null)).toBe(true);
  });
  expect(result.current.sessionId).toBe(created.id);
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "create_session"),
  ).toHaveLength(1);
  const sends = mocks.request.mock.calls.filter(
    ([, r]) => r.method === "send_queued",
  );
  expect(sends).toHaveLength(1);
  expect(sends[0][1]).toMatchObject({
    session_id: created.id,
    text: "new task",
  });
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(result.current.sessionId).toBe(created.id);
});
it("initializes each host once and refreshes the selected host without a second connection", async () => {
  const remote = { id: "remote", name: "Remote", ssh: "fixture-host" };
  mocks.loadHosts.mockResolvedValue([{ id: "local", name: "Local" }, remote]);
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  for (const host of ["local", "remote"]) {
    expect(hook.result.current.hostConnectionStatus(host)).toBe("connected");
    expect(hook.result.current.hostConnectionVersions[host]).toBe(1);
    expect(
      mocks.connect.mock.calls.filter(([h]) => h.id === host),
    ).toHaveLength(1);
    expect(
      mocks.request.mock.calls.filter(
        ([h, r]) => h === host && r.method === "projects",
      ),
    ).toHaveLength(1);
  }
  await act(async () =>
    hook.result.current.refreshHost(hook.result.current.host),
  );
  expect(
    mocks.connect.mock.calls.filter(([h]) => h.id === "local"),
  ).toHaveLength(2);
  expect(
    mocks.request.mock.calls.filter(
      ([h, r]) => h === "local" && r.method === "projects",
    ),
  ).toHaveLength(2);
  expect(hook.result.current.connected).toBe(true);
  expect(hook.result.current.hostConnectionVersions.local).toBe(2);
  expect(hook.result.current.hostConnectionVersions.remote).toBe(1);
});
it("waits for the handshake before reading cached pinned history and reporting connection state", async () => {
  let finish: (value: unknown) => void = () => {};
  mocks.connect.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(hook.result.current.hostConnectionStatus("local")).toBe("connecting");
  expect(mocks.request).not.toHaveBeenCalled();
  await act(async () =>
    finish({ kind: "hello", server_id: "server-local", agents: [] }),
  );
  expect(hook.result.current.hostConnectionStatus("local")).toBe("connected");
  expect(hook.result.current.hostErrors.local).toBe("");
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "pinned_sessions"),
  ).toBe(true);
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "send_queued"),
  ).toBe(false);
});
it("adding a host initializes it once and preserves other hosts' live connections", async () => {
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  const remote = {
    id: "remote",
    name: "Remote",
    ssh: "fixture-host",
    server_path: null,
  };
  await act(async () => hook.result.current.saveSshHost(remote));
  for (const host of ["local", "remote"]) {
    expect(
      mocks.connect.mock.calls.filter(([h]) => h.id === host),
    ).toHaveLength(1);
    expect(
      mocks.request.mock.calls.filter(
        ([h, r]) => h === host && r.method === "projects",
      ),
    ).toHaveLength(1);
  }
  await act(async () => hook.result.current.removeSshHost(remote.id));
  await act(async () => hook.result.current.saveSshHost(remote));
  expect(
    mocks.connect.mock.calls.filter(([h]) => h.id === "remote"),
  ).toHaveLength(2);
  expect(
    mocks.connect.mock.calls.filter(([h]) => h.id === "local"),
  ).toHaveLength(1);
});
it.each(["completed", "failed"] as const)(
  "preserves %s unread in the background and acknowledges it when viewed",
  async (terminalStatus) => {
    status = terminalStatus;
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () =>
      hook.result.current.openSession({ ...session(), hostId: "local" }),
    );
    expect(hook.result.current.session?.unread).toBe(true);
    expect(acknowledgements()).toHaveLength(0);
    focused = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(650);
    });
    expect(acknowledgements()).toHaveLength(1);
    expect(hook.result.current.session?.unread).toBe(false);
    expect(hook.result.current.session?.status).toBe(terminalStatus);
  },
);
it("does not acknowledge running output, and marks the completed turn read only at the end of replay", async () => {
  focused = true;
  status = "running";
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  expect(acknowledgements()).toHaveLength(0);
  status = "completed";
  hasMore = true;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(650);
  });
  expect(acknowledgements()).toHaveLength(0);
  hasMore = false;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(acknowledgements()).toHaveLength(1);
});

it("publishes initial history only after the last replay page arrives", async () => {
  const base = mocks.request.getMockImplementation()!;
  let finishLast!: (value: unknown) => void;
  let polls = 0;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method !== "poll") return base(host, r);
    polls++;
    if (polls === 1)
      return {
        kind: "events",
        session: session(),
        events: [
          {
            seq: 1,
            at: 0,
            session_id: "s",
            event: { kind: "text", text: "First page" },
          },
        ],
        has_more: true,
      };
    return new Promise((resolve) => {
      finishLast = resolve;
    });
  });
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  expect(hook.result.current.historyLoading).toBe(true);
  expect(hook.result.current.events).toEqual([]);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await act(async () => {
    finishLast({
      kind: "events",
      session: session(),
      events: [
        {
          seq: 2,
          at: 0,
          session_id: "s",
          event: { kind: "text", text: "Last page" },
        },
      ],
      has_more: false,
    });
  });
  expect(hook.result.current.historyLoading).toBe(false);
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([1, 2]);
});

it("marks a new unsaved task disconnected after metadata transport failure and reconnects without sending", async () => {
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () => {
    await hook.result.current.createSession();
  });
  expect(hook.result.current.sessionId).toBe("");
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("local", "连接已失效"),
      }),
    ),
  );
  expect(hook.result.current.connected).toBe(false);
  expect(hook.result.current.connectionLost).toBe(true);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5000);
  });
  expect(hook.result.current.connected).toBe(true);
  expect(hook.result.current.sessionId).toBe("");
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "send_queued"),
  ).toHaveLength(0);
});
it("starts an unsaved creator task on a host without projects and opens its directory picker on that host", async () => {
  const remote = { id: "remote", name: "Remote", ssh: "fixture-host" };
  mocks.loadHosts.mockResolvedValue([{ id: "local", name: "Local" }, remote]);
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, request: Request) =>
    host === "remote" && request.method === "projects"
      ? { kind: "projects", projects: [] }
      : base(host, request),
  );
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () => hook.result.current.createSession(undefined, "remote"));
  expect(hook.result.current.hostId).toBe("remote");
  expect(hook.result.current.projectId).toBe("");
  expect(hook.result.current.sessionId).toBe("");
  act(() => hook.result.current.openProject());
  expect(hook.result.current.modal).toBe("project");
  expect(hook.result.current.projectHostId).toBe("remote");
  expect(
    mocks.request.mock.calls.some(([, request]) =>
      ["create_session", "send_queued", "open_agent_session"].includes(
        request.method,
      ),
    ),
  ).toBe(false);
});
it("a background host's failure does not disconnect the selected host", async () => {
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("other-host", "连接已关闭"),
      }),
    ),
  );
  expect(hook.result.current.connected).toBe(true);
  expect(hook.result.current.hostErrors["other-host"]).toBe("连接已关闭");
});
it("automatically recovers a background host without reconnecting the selected host or sending a prompt", async () => {
  mocks.loadHosts.mockResolvedValue([
    { id: "local", name: "Local" },
    { id: "remote", name: "Remote", ssh: "fixture-host", server_path: null },
  ]);
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("remote", "连接已关闭"),
      }),
    ),
  );
  expect(hook.result.current.connected).toBe(true);
  expect(hook.result.current.isHostConnected("remote")).toBe(false);
  expect(hook.result.current.hostConnectionStatus("remote")).toBe("failed");
  expect(hook.result.current.hostConnectionStatus("local")).toBe("connected");
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(hook.result.current.isHostConnected("remote")).toBe(true);
  expect(hook.result.current.hostConnectionStatus("remote")).toBe("connected");
  expect(hook.result.current.hostConnectionVersions.remote).toBe(2);
  expect(
    mocks.connect.mock.calls.filter(([h]) => h.id === "remote"),
  ).toHaveLength(2);
  expect(
    mocks.connect.mock.calls.filter(([h]) => h.id === "local"),
  ).toHaveLength(1);
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "send_queued"),
  ).toBe(false);
});
it("does not reuse a failed replacement and restores the connection indicator without replaying a prompt", async () => {
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  mocks.connect.mockRejectedValueOnce(new Error("SSH 握手失败"));
  await act(async () =>
    hook.result.current.refreshHost(hook.result.current.host),
  );
  expect(hook.result.current.hostConnectionStatus("local")).toBe("failed");
  expect(hook.result.current.connected).toBe(false);
  expect(hook.result.current.hostConnectionVersions.local).toBe(1);
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(hook.result.current.hostConnectionStatus("local")).toBe("connected");
  expect(hook.result.current.connected).toBe(true);
  expect(hook.result.current.hostConnectionVersions.local).toBe(2);
  expect(mocks.connect).toHaveBeenCalledTimes(3);
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "send_queued"),
  ).toBe(false);
});
it("retains history and an ambiguous send request ID without automatically replaying the message", async () => {
  const base = mocks.request.getMockImplementation()!;
  let failSend = true;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "poll")
      return {
        ...(await base(host, r)),
        events: [
          {
            seq: 1,
            at: 1,
            session_id: "s",
            event: { kind: "text", text: "保留的历史回复" },
          },
        ],
      };
    if (r.method !== "send_queued") return base(host, r);
    if (failSend) {
      const failure = new HostConnectionError(host, "发送响应丢失");
      window.dispatchEvent(
        new CustomEvent(HOST_DISCONNECTED_EVENT, { detail: failure }),
      );
      throw failure;
    }
    return { kind: "message_queued", duplicate: true };
  });
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  const history = hook.result.current.events;
  expect(history).toHaveLength(1);
  await act(async () => {
    expect(await hook.result.current.send("hello", null, null, null)).toBe(
      false,
    );
  });
  expect(hook.result.current.connected).toBe(false);
  expect(hook.result.current.events).toEqual(history);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5000);
  });
  const sends = () =>
    mocks.request.mock.calls.filter(([, r]) => r.method === "send_queued");
  expect(sends()).toHaveLength(1);
  failSend = false;
  await act(async () => {
    expect(await hook.result.current.send("hello", null, null, null)).toBe(
      true,
    );
  });
  expect(sends()).toHaveLength(2);
  expect(sends()[1][1].request_id).toBe(sends()[0][1].request_id);
  expect(hook.result.current.admissionNotice).toContain("此前已被接收");
  act(() => hook.result.current.dismissAdmissionNotice());
  expect(hook.result.current.admissionNotice).toBeUndefined();
});

it("closes a side chat session without clearing the selected main conversation", async () => {
  const { result } = renderHook(() => useWorkbench());
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...session(), hostId: "local" }),
  );
  mocks.request.mockResolvedValueOnce({ kind: "ok" });
  await act(async () => {
    expect(
      await result.current.sessionAction("local", {
        method: "close_agent_session",
        session_id: "side",
        only_if_idle: false,
      }),
    ).toEqual({ kind: "ok" });
  });
  expect(result.current.sessionId).toBe("s");
});

it("opens selected Agent sessions and closes explicitly without reopening on refresh", async () => {
  const { result } = renderHook(() => useWorkbench());
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...session(), hostId: "local" }),
  );
  expect(
    mocks.request.mock.calls.some(
      ([, r]) => r.method === "open_agent_session" && r.session_id === "s",
    ),
  ).toBe(true);
  const previousScope = result.current.readingScope;
  await act(async () => {
    await result.current.sessionAction("local", {
      method: "close_agent_session",
      session_id: "s",
    });
  });
  expect(result.current.sessionId).toBe("");
  const opens = mocks.request.mock.calls.filter(
    ([, r]) => r.method === "open_agent_session",
  ).length;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5000);
  });
  expect(result.current.sessionId).toBe("");
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "open_agent_session",
    ),
  ).toHaveLength(opens);
  await act(async () => {
    result.current.openSession({ ...session(), hostId: "local" });
  });
  expect(result.current.readingScope).not.toBe(previousScope);
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "open_agent_session",
    ),
  ).toHaveLength(opens + 1);
});

const cursorSession = (id = "s"): Session => ({
  ...session(),
  id,
  agent: "cursor",
  unread: false,
  agent_session_open: false,
});
function cursorHost() {
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions")
      return {
        kind: "sessions",
        sessions: [cursorSession(), cursorSession("t")],
      };
    if (r.method === "poll")
      return {
        kind: "events",
        session: cursorSession(r.session_id),
        events: [],
        has_more: false,
      };
    return base(host, r);
  });
}
const agentOpens = () =>
  mocks.request.mock.calls.filter(([, r]) => r.method === "open_agent_session");
it("prepares Cursor on the Host without native-open evidence and reuses preparation across conversation switches", async () => {
  cursorHost();
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  expect(result.current.session).toMatchObject({
    agent_session_open: false,
    native_id: null,
  });
  expect(
    result.current.agentSessionState({ ...cursorSession(), hostId: "local" }),
  ).toBe("closed");
  await act(async () =>
    result.current.openSession({ ...cursorSession("t"), hostId: "local" }),
  );
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  expect(agentOpens()).toHaveLength(2);
  expect(
    mocks.request.mock.calls.some(([, r]) =>
      ["create_session", "send_queued"].includes(r.method),
    ),
  ).toBe(false);
});
it.each(["claude", "codex", "traex", "opencode"])(
  "still requires native-open evidence for %s",
  async (agent) => {
    const base = mocks.request.getMockImplementation()!;
    const row = { ...cursorSession(), agent };
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "sessions") return { kind: "sessions", sessions: [row] };
      if (r.method === "poll")
        return { kind: "events", session: row, events: [], has_more: false };
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () =>
      result.current.openSession({ ...row, hostId: "local" }),
    );
    expect(
      result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
    ).toMatchObject({ phase: "error" });
  },
);
it("automatically selects an available Cursor directory entry and isolates Host preparation and draft Agent choices", async () => {
  cursorHost();
  mocks.loadHosts.mockResolvedValue([
    { id: "local", name: "Local" },
    { id: "remote", name: "Remote", ssh: "fixture" },
  ]);
  mocks.connect.mockImplementation(async (host: { id: string }) => ({
    kind: "hello",
    server_id: `server-${host.id}`,
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: host.id === "remote",
        detail: "fixture",
        provider_protocols: [],
      },
      {
        id: "cursor",
        name: "Cursor Agent",
        available: true,
        detail: "fixture",
        provider_protocols: [],
      },
    ],
  }));
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  expect(result.current.agent?.id).toBe("cursor");
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "remote" }),
  );
  expect(agentOpens().map(([host]) => host)).toEqual(["local", "remote"]);
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  expect(agentOpens()).toHaveLength(2);
});
it.each(["error", "missing-state", "wrong-session", "wrong-agent"])(
  "does not accept Cursor preparation with %s evidence",
  async (invalid) => {
    cursorHost();
    const base = mocks.request.getMockImplementation()!;
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "open_agent_session" && invalid === "error")
        return { kind: "error", message: "Host preparation failed" };
      if (r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER)
        return {
          kind: "events",
          events: [],
          has_more: false,
          session: {
            ...cursorSession(invalid === "wrong-session" ? "other" : "s"),
            agent: invalid === "wrong-agent" ? "claude" : "cursor",
            agent_session_open: invalid === "missing-state" ? undefined : false,
          },
        };
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () =>
      result.current.openSession({ ...cursorSession(), hostId: "local" }),
    );
    expect(
      result.current.agentSessionTransitions[JSON.stringify(["local", "s"])]
        ?.phase,
    ).toBe("error");
    expect(result.current.session).toMatchObject({
      id: "s",
      native_id: null,
      agent_session_open: false,
    });
  },
);
it("does not publish a late Cursor preparation poll across close or a replacement connection", async () => {
  cursorHost();
  const base = mocks.request.getMockImplementation()!;
  const finishes: ((value: unknown) => void)[] = [];
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER)
      return new Promise((resolve) => finishes.push(resolve));
    return base(host, r);
  });
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("local", "offline"),
      }),
    ),
  );
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(finishes).toHaveLength(2);
  await act(async () =>
    finishes[0]({
      kind: "events",
      session: {
        ...cursorSession(),
        native_id: "stale-native",
        agent_session_open: true,
      },
      events: [],
      has_more: false,
    }),
  );
  expect(result.current.session?.native_id).toBeNull();
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])]
      ?.phase,
  ).toBe("opening");
  await act(async () =>
    result.current.sessionAction("local", {
      method: "close_agent_session",
      session_id: "s",
    }),
  );
  await act(async () =>
    finishes[1]({
      kind: "events",
      session: cursorSession(),
      events: [],
      has_more: false,
    }),
  );
  expect(result.current.sessionId).toBe("");
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
});

it.each(["success", "failure"])(
  "reprepares Cursor after a same-server connection replacement and fences the old Poll %s",
  async (outcome) => {
    cursorHost();
    const base = mocks.request.getMockImplementation()!;
    let finish!: (value: unknown) => void;
    let reject!: (reason: Error) => void;
    let delayed = false;
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (
        r.method === "poll" &&
        r.after === Number.MAX_SAFE_INTEGER &&
        !delayed
      ) {
        delayed = true;
        return new Promise((resolve, fail) => {
          finish = resolve;
          reject = fail;
        });
      }
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () =>
      result.current.openSession({ ...cursorSession(), hostId: "local" }),
    );
    const previousVersion = result.current.hostConnectionVersions.local;
    await act(async () =>
      result.current.refreshHost(result.current.host, true),
    );
    expect(result.current.serverId).toBe("server-local");
    expect(result.current.connected).toBe(true);
    expect(result.current.hostConnectionVersions.local).toBeGreaterThan(
      previousVersion,
    );
    await act(async () => {
      if (outcome === "failure")
        reject(new HostConnectionError("local", "old connection replaced"));
      else
        finish({
          kind: "events",
          session: {
            ...cursorSession(),
            native_id: "old-native",
            agent_session_open: true,
          },
          events: [],
          has_more: false,
        });
    });
    expect(agentOpens()).toHaveLength(2);
    expect(
      result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
    ).toBeUndefined();
    expect(result.current.session).toMatchObject({
      native_id: null,
      agent_session_open: false,
    });
    expect(result.current.connected).toBe(true);
  },
);
it("fences an old Cursor Poll rejection while the replacement handshake is still pending", async () => {
  cursorHost();
  const base = mocks.request.getMockImplementation()!;
  let reject!: (error: Error) => void;
  let delayed = false;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (
      r.method === "poll" &&
      r.after === Number.MAX_SAFE_INTEGER &&
      !delayed
    ) {
      delayed = true;
      return new Promise((_resolve, fail) => {
        reject = fail;
      });
    }
    return base(host, r);
  });
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  const connectBase = mocks.connect.getMockImplementation()!;
  const hello = await connectBase(result.current.host);
  let replace!: (value: unknown) => void;
  mocks.connect.mockImplementation(
    () =>
      new Promise((resolve) => {
        replace = resolve;
      }),
  );
  let refreshed!: Promise<void>;
  act(() => {
    refreshed = result.current.refreshHost(result.current.host, true);
  });
  await act(async () =>
    reject(new HostConnectionError("local", "old transport closed")),
  );
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])]
      ?.phase,
  ).toBe("opening");
  await act(async () => {
    replace(hello);
    await refreshed;
  });
  expect(agentOpens()).toHaveLength(2);
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  expect(result.current.connected).toBe(true);
});

it("fences Cursor preparation and normal polls during pending same-daemon replacement without retiring an unknown Send", async () => {
  cursorHost();
  const base = mocks.request.getMockImplementation()!;
  let source = "";
  let delayReads = false;
  let finishPoll!: (value: unknown) => void;
  let finishPreparation!: (value: unknown) => void;
  let snapshot = ready("B", 50, "Must remain blocked");
  const frame = (events: Event[] = [], nativeId: string | null = null) => ({
    kind: "events",
    session: { ...cursorSession(), native_id: nativeId },
    events,
    has_more: false,
    // Inject a sentinel snapshot to exercise shared read fencing, not Cursor inference.
    composer_prediction: snapshot,
  });
  let currentEvents: Event[] = [];
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "send_queued") {
      source = r.request_id;
      throw new ServerRequestError("admission_unknown", "unknown Cursor Send");
    }
    if (r.method === "poll") {
      if (delayReads)
        return new Promise((resolve) => {
          if (r.after === Number.MAX_SAFE_INTEGER) finishPreparation = resolve;
          else finishPoll = resolve;
        });
      return frame(
        r.after === Number.MAX_SAFE_INTEGER
          ? source
            ? [userEvent(source, 40)]
            : []
          : currentEvents,
      );
    }
    return base(host, r);
  });
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  expect(agentOpens()).toHaveLength(1);
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  await act(async () => {
    expect(
      await result.current.send("Cursor unknown input", null, null, null),
    ).toBe(false);
  });
  delayReads = true;
  await act(async () => result.current.refreshHost(result.current.host, true));
  expect(agentOpens()).toHaveLength(2);
  const previousVersion = result.current.hostConnectionVersions.local;
  const hello = await mocks.connect.getMockImplementation()!(
    result.current.host,
  );
  let replace!: (value: unknown) => void;
  mocks.connect.mockImplementation(
    () =>
      new Promise((resolve) => {
        replace = resolve;
      }),
  );
  let refreshed!: Promise<void>;
  act(() => {
    refreshed = result.current.refreshHost(result.current.host, true);
  });
  await act(async () => {
    finishPreparation(frame([userEvent(source, 40)], "late-preparation"));
    finishPoll(frame([userEvent(source, 40)], "late-normal"));
  });
  expect(result.current.session?.native_id).toBeNull();
  expect(result.current.events).toEqual([]);
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toMatchObject({ phase: "restoring" });
  expect(result.current.composerPrediction).toBeNull();
  delayReads = false;
  await act(async () => {
    replace(hello);
    await refreshed;
  });
  expect(result.current.serverId).toBe("server-local");
  expect(result.current.hostConnectionVersions.local).toBeGreaterThan(
    previousVersion,
  );
  expect(agentOpens()).toHaveLength(3);
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  await act(async () => vi.advanceTimersByTimeAsync(650));
  // Neither old-frame User facts nor a preparation snapshot can resolve this Send.
  expect(result.current.composerPrediction).toBeNull();
  currentEvents = [handoffEvent(source, 40)];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(result.current.composerPrediction?.suggestion).toBe(
    "Must remain blocked",
  );
  currentEvents = [];
  snapshot = ready("A", 10, "Before retained handoff");
  mocks.connect.mockResolvedValue(hello);
  await act(async () => result.current.refreshHost(result.current.host, true));
  expect(result.current.composerPrediction).toBeNull();
  snapshot = ready("C", 60, "After retained handoff");
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(result.current.composerPrediction?.suggestion).toBe(
    "After retained handoff",
  );
  expect(result.current.session?.agent_session_open).toBe(false);
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "send_queued"),
  ).toHaveLength(1);
  expect(standaloneReads()).toHaveLength(0);
});

it.each(["session", "host"])(
  "harvests valid earlier History Send facts for its original scope after navigating to another %s",
  async (navigation) => {
    mocks.loadHosts.mockResolvedValue([
      { id: "local", name: "Local" },
      { id: "remote", name: "Remote", ssh: "fixture" },
    ]);
    const frame = predictionFixture(true);
    const base = mocks.request.getMockImplementation()!;
    let source = "";
    let finishHistory!: (value: unknown) => void;
    const destinationHost = navigation === "host" ? "remote" : "local";
    const destinationId = navigation === "host" ? "s" : "t";
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "sessions")
        return {
          kind: "sessions",
          sessions: [session(), { ...session(), id: "t" }],
        };
      if (r.method === "send_queued") {
        source = r.request_id;
        throw new ServerRequestError("admission_unknown", "unknown Send");
      }
      if (
        host === "local" &&
        r.method === "history" &&
        r.session_id === "s" &&
        r.before !== null
      )
        return new Promise((resolve) => {
          finishHistory = resolve;
        });
      if (
        (r.method === "poll" || r.method === "history") &&
        (host !== "local" || r.session_id !== "s")
      )
        return {
          kind: r.method === "history" ? "history" : "events",
          session: { ...session(), id: r.session_id },
          events: [],
          has_more: false,
          needs_earlier: false,
          before: 20,
          composer_prediction: ready(
            "Destination",
            60,
            "Destination suggestion",
          ),
        };
      return base(host, r);
    });
    const { result } = await openPredictionFixture();
    await act(async () => {
      expect(await result.current.send("unknown input", null, null, null)).toBe(
        false,
      );
    });
    let loading!: Promise<void>;
    act(() => {
      loading = result.current.loadEarlierHistory();
    });
    frame.events = [];
    frame.snapshot = ready("B", 50, "Original scope suggestion");
    await act(async () =>
      result.current.openSession({
        ...session(),
        id: destinationId,
        hostId: destinationHost,
      }),
    );
    expect(result.current.composerPrediction?.suggestion).toBe(
      "Destination suggestion",
    );
    await act(async () => {
      finishHistory({
        kind: "history",
        session: session(),
        events: [userEvent(source, 5), handoffEvent(source, 15)],
        has_more: false,
        before: 5,
        composer_prediction: ready("Earlier", 999, "Never publish this page"),
      });
      await loading;
    });
    expect(result.current.composerPrediction?.suggestion).toBe(
      "Destination suggestion",
    );
    expect(result.current.events).toEqual([]);
    await act(async () =>
      result.current.openSession({ ...session(), hostId: "local" }),
    );
    expect(result.current.events.map((event) => event.seq)).toEqual([
      5, 10, 15,
    ]);
    expect(result.current.composerPrediction?.suggestion).toBe(
      "Original scope suggestion",
    );
    frame.snapshot = ready("A", 10, "Before retained handoff");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    // An older source cannot regress the live B50 snapshot or the handoff fence.
    expect(result.current.composerPrediction?.source_request_id).toBe("B");
    frame.snapshot = ready("C", 70, "After retained handoff");
    await act(async () => vi.advanceTimersByTimeAsync(650));
    expect(result.current.composerPrediction?.suggestion).toBe(
      "After retained handoff",
    );
    expect(
      mocks.request.mock.calls.filter(([, r]) => r.method === "send_queued"),
    ).toHaveLength(1);
    expect(standaloneReads()).toHaveLength(0);
  },
);

it("fences earlier History User facts during pending same-daemon replacement", async () => {
  const frame = predictionFixture(true);
  const { result } = await openPredictionFixture();
  const base = mocks.request.getMockImplementation()!;
  let source = "";
  let finishHistory!: (value: unknown) => void;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "send_queued") {
      source = r.request_id;
      throw new ServerRequestError("admission_unknown", "unknown Send");
    }
    if (r.method === "history" && r.before !== null)
      return new Promise((resolve) => {
        finishHistory = resolve;
      });
    return base(host, r);
  });
  await act(async () => {
    await result.current.send("unknown input", null, null, null);
  });
  let loading!: Promise<void>;
  act(() => {
    loading = result.current.loadEarlierHistory();
  });
  const hello = await mocks.connect.getMockImplementation()!(
    result.current.host,
  );
  let replace!: (value: unknown) => void;
  mocks.connect.mockImplementation(
    () =>
      new Promise((resolve) => {
        replace = resolve;
      }),
  );
  let refreshed!: Promise<void>;
  act(() => {
    refreshed = result.current.refreshHost(result.current.host, true);
  });
  await act(async () => {
    finishHistory({
      kind: "history",
      session: session(),
      events: [userEvent(source, 5)],
      has_more: false,
      before: 5,
    });
    await loading;
  });
  expect(result.current.events.map((event) => event.seq)).toEqual([10]);
  frame.events = [];
  frame.snapshot = ready("B", 50);
  await act(async () => {
    replace(hello);
    await refreshed;
  });
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(result.current.composerPrediction).toBeNull();
  frame.events = [userEvent(source, 40)];
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(result.current.composerPrediction?.source_request_id).toBe("B");
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "send_queued"),
  ).toHaveLength(1);
});

it("invalidates completed Cursor preparation on same-server replacement instead of reusing the old connection evidence", async () => {
  cursorHost();
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  expect(agentOpens()).toHaveLength(1);
  await act(async () => result.current.refreshHost(result.current.host, true));
  expect(agentOpens()).toHaveLength(2);
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  expect(result.current.session?.agent_session_open).toBe(false);
});

it("restores Cursor preparation after reconnect without marking a native session open", async () => {
  cursorHost();
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("local", "offline"),
      }),
    ),
  );
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(agentOpens()).toHaveLength(2);
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  expect(result.current.session?.agent_session_open).toBe(false);
});
it.each(["close_agent_session", "archive_session"] as const)(
  "discards late Cursor preparation after %s",
  async (method) => {
    cursorHost();
    const base = mocks.request.getMockImplementation()!;
    let finish!: (value: unknown) => void;
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "open_agent_session")
        return new Promise((resolve) => {
          finish = resolve;
        });
      if (r.method === "archive_session")
        return {
          kind: "session",
          session: { ...cursorSession(), archived: true },
        };
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    const { subagentTranscriptCache } =
      await import("./subagentTranscriptCache");
    subagentTranscriptCache.applyPage({
      hostId: "local",
      sessionId: "s",
      taskId: "sub-1",
      connectionVersion: 0,
      response: {
        events: [],
        prompt: "cached child",
        incomplete: false,
        has_more: false,
        source_has_more: false,
        source: "stream",
        after: 1,
      },
      settledCompleted: true,
    });
    subagentTranscriptCache.applyPage({
      hostId: "local",
      sessionId: "other-session",
      taskId: "sub-2",
      connectionVersion: 0,
      response: {
        events: [],
        prompt: "keep other session",
        incomplete: false,
        has_more: false,
        source_has_more: false,
        source: "stream",
        after: 1,
      },
      settledCompleted: true,
    });
    await act(async () =>
      result.current.openSession({ ...cursorSession(), hostId: "local" }),
    );
    await act(async () =>
      result.current.sessionAction(
        "local",
        method === "archive_session"
          ? { method, session_id: "s", archived: true }
          : { method, session_id: "s" },
      ),
    );
    expect(subagentTranscriptCache.get("local", "s", "sub-1")).toBeUndefined();
    expect(
      subagentTranscriptCache.get("local", "other-session", "sub-2"),
    ).toBeDefined();
    subagentTranscriptCache.clearAll();
    await act(async () => finish({ kind: "ok" }));
    expect(result.current.sessionId).toBe("");
    expect(
      result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
    ).toBeUndefined();
    expect(
      mocks.request.mock.calls.some(
        ([, r]) => r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER,
      ),
    ).toBe(false);
    if (method === "close_agent_session") {
      await act(async () =>
        result.current.openSession({ ...cursorSession(), hostId: "local" }),
      );
      expect(agentOpens()).toHaveLength(2);
    }
  },
);
it("ignores an old Cursor Open acknowledgement after a replacement connection and on unmount", async () => {
  cursorHost();
  const base = mocks.request.getMockImplementation()!;
  const finishes: ((value: unknown) => void)[] = [];
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "open_agent_session")
      return new Promise((resolve) => finishes.push(resolve));
    return base(host, r);
  });
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...cursorSession(), hostId: "local" }),
  );
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("local", "offline"),
      }),
    ),
  );
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(finishes).toHaveLength(2);
  await act(async () => finishes[0]({ kind: "ok" }));
  expect(
    mocks.request.mock.calls.some(
      ([, r]) => r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER,
    ),
  ).toBe(false);
  hook.unmount();
  await act(async () => finishes[1]({ kind: "ok" }));
  expect(
    mocks.request.mock.calls.some(
      ([, r]) => r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER,
    ),
  ).toBe(false);
});

it("distinguishes first open, recovery, and switching to a live session", async () => {
  unread = false;
  const opened = new Set<string>();
  const rows = () =>
    ["s", "t"].map((id) => ({
      ...session(),
      id,
      agent_session_open: opened.has(id),
    }));
  const finish = new Map<string, () => void>();
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions") return { kind: "sessions", sessions: rows() };
    if (r.method === "poll")
      return {
        kind: "events",
        session: rows().find((s) => s.id === r.session_id),
        events: [],
        has_more: false,
      };
    if (r.method === "open_agent_session")
      return new Promise((resolve) => {
        finish.set(r.session_id, () => {
          opened.add(r.session_id);
          resolve({ kind: "ok" });
        });
      });
    return base(host, r);
  });
  const { result } = renderHook(useWorkbench);
  const state = (id: string) =>
    result.current.agentSessionState({
      ...rows().find((s) => s.id === id)!,
      hostId: "local",
    });
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...rows()[0], hostId: "local" }),
  );
  expect(state("s")).toBe("opening");
  await act(async () => finish.get("s")!());
  expect(state("s")).toBe("open");
  opened.clear();
  act(() =>
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("local", "连接已失效"),
      }),
    ),
  );
  expect(state("s")).toBe("unknown");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5000);
  });
  expect(state("s")).toBe("restoring");
  await act(async () => finish.get("s")!());
  expect(state("s")).toBe("open");
  await act(async () =>
    result.current.openSession({ ...rows()[1], hostId: "local" }),
  );
  expect(state("t")).toBe("opening");
  await act(async () => finish.get("t")!());
  expect(state("t")).toBe("open");
  await act(async () =>
    result.current.openSession({ ...rows()[0], hostId: "local" }),
  );
  expect(state("s")).toBe("open");
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "open_agent_session" && r.session_id === "s",
    ),
  ).toHaveLength(2);
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "send_queued"),
  ).toBe(false);
});

it.each(["local", "remote"])(
  "returns to a live %s conversation without reconnecting, reopening or replaying history",
  async (targetHost) => {
    unread = false;
    mocks.loadHosts.mockResolvedValue([
      { id: "local", name: "Local" },
      { id: "remote", name: "Devbox", ssh: "devbox" },
    ]);
    const rows = (host: string) => [
      { ...session(), id: host === "remote" ? "remote-chat" : "s" },
    ];
    const base = mocks.request.getMockImplementation()!;
    let delayPoll = false;
    let finish!: (value: unknown) => void;
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "sessions")
        return { kind: "sessions", sessions: rows(host) };
      if (r.method === "poll") {
        if (host === targetHost && delayPoll && r.after === 1)
          return new Promise((resolve) => {
            finish = resolve;
          });
        return {
          kind: "events",
          session: rows(host)[0],
          has_more: false,
          events:
            r.after === 0
              ? [
                  {
                    seq: 1,
                    at: 1,
                    session_id: r.session_id,
                    event: { kind: "text", text: `${host} history` },
                  },
                ]
              : [],
        };
      }
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    const select = async (host: string) =>
      act(async () =>
        result.current.openSession({ ...rows(host)[0], hostId: host }),
      );
    await select("remote");
    expect(result.current.events[0].event).toEqual({
      kind: "text",
      text: "remote history",
    });
    await select("local");
    if (targetHost === "local") await select("remote");
    const connections = mocks.connect.mock.calls.length;
    const projects = mocks.request.mock.calls.filter(
      ([, r]) => r.method === "projects",
    ).length;
    const opens = mocks.request.mock.calls.filter(
      ([, r]) => r.method === "open_agent_session",
    ).length;
    const polls = mocks.request.mock.calls.filter(
      ([h, r]) => h === targetHost && r.method === "poll",
    ).length;
    delayPoll = true;
    await select(targetHost);
    expect(result.current.connected).toBe(true);
    expect(result.current.connecting).toBe(false);
    expect(result.current.historyLoading).toBe(false);
    expect(result.current.events[0].event).toEqual({
      kind: "text",
      text: `${targetHost} history`,
    });
    expect(mocks.connect).toHaveBeenCalledTimes(connections);
    expect(
      mocks.request.mock.calls.filter(([, r]) => r.method === "projects"),
    ).toHaveLength(projects);
    expect(
      mocks.request.mock.calls.filter(
        ([, r]) => r.method === "open_agent_session",
      ),
    ).toHaveLength(opens);
    expect(
      mocks.request.mock.calls
        .filter(([h, r]) => h === targetHost && r.method === "poll")
        .slice(polls),
    ).toEqual([
      [
        targetHost,
        { method: "poll", session_id: rows(targetHost)[0].id, after: 1 },
      ],
    ]);
    await act(async () =>
      finish({
        kind: "events",
        session: rows(targetHost)[0],
        events: [],
        has_more: false,
      }),
    );
    await act(async () => result.current.setRetry((value) => value + 1));
    expect(mocks.connect.mock.calls.length).toBeGreaterThan(connections);
    expect(
      mocks.request.mock.calls.some(([, r]) => r.method === "send_queued"),
    ).toBe(false);
  },
);

it("lets the workspace grow to the available window and preserves its preferred width through layout changes", async () => {
  vi.stubGlobal("innerWidth", 1920);
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() => hook.result.current.setPanel(true));
  const dragRight = () => {
    act(() => {
      hook.result.current.resize(
        {
          preventDefault: vi.fn(),
          clientX: window.innerWidth - hook.result.current.rightWidth - 1,
          pointerId: 1,
          currentTarget: { setPointerCapture: vi.fn(), dataset: {} },
        } as unknown as React.PointerEvent<HTMLElement>,
        "right",
      );
      const sidebar = hook.result.current.sidebarOpen
        ? hook.result.current.leftWidth
        : 0;
      window.dispatchEvent(
        new MouseEvent("pointermove", {
          clientX: sidebar + 240 + (sidebar ? 1 : 0),
        }),
      );
      window.dispatchEvent(new MouseEvent("pointerup"));
    });
  };
  const resizeWindow = (width: number) => {
    act(() => {
      vi.stubGlobal("innerWidth", width);
      window.dispatchEvent(new globalThis.Event("resize"));
    });
  };
  dragRight();
  const wide = hook.result.current.rightWidth;
  const openChrome =
    SIDEBAR_HANDLE_WIDTH + STAGE_ISLAND_INSET + WORKSPACE_HANDLE_WIDTH;
  const collapsedChrome = WORKSPACE_HANDLE_WIDTH;
  expect(wide).toBeGreaterThan(600);
  expect(wide + hook.result.current.leftWidth + openChrome).toBe(1920 - 340);
  resizeWindow(960);
  expect(hook.result.current.rightWidth).toBe(
    960 - hook.result.current.leftWidth - 340 - openChrome,
  );
  resizeWindow(1920);
  expect(hook.result.current.rightWidth).toBe(wide);
  act(() => hook.result.current.toggleSidebar());
  dragRight();
  const withoutSidebar = hook.result.current.rightWidth;
  expect(withoutSidebar).toBe(1920 - 340 - collapsedChrome);
  act(() => hook.result.current.toggleSidebar());
  expect(hook.result.current.rightWidth).toBe(wide);
  act(() => hook.result.current.toggleSidebar());
  expect(hook.result.current.rightWidth).toBe(withoutSidebar);
  expect(document.body.style.userSelect).toBe("");
});

it("merges once per drag, leaves navigation resizing independent, and restores a narrow conversation from the button", async () => {
  vi.stubGlobal("innerWidth", 1440);
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  act(() => hook.result.current.setPanel(true));
  const handle = document.createElement("div");
  handle.setPointerCapture = vi.fn();
  const startDrag = (side: "left" | "right", start: number) =>
    hook.result.current.resize(
      {
        preventDefault: vi.fn(),
        clientX: start,
        pointerId: 1,
        currentTarget: handle,
      } as unknown as React.PointerEvent<HTMLElement>,
      side,
    );
  const move = (x: number) =>
    window.dispatchEvent(new MouseEvent("pointermove", { clientX: x }));
  const stop = () => window.dispatchEvent(new MouseEvent("pointerup"));
  const sidebar = hook.result.current.leftWidth;
  const preferred = hook.result.current.workspace.width;
  act(() => {
    startDrag("right", 1440 - hook.result.current.rightWidth - 1);
    expect(handle.dataset.resizing).toBe("true");
    move(sidebar + 8);
    move(sidebar + 400);
    stop();
  });
  expect(handle.dataset.resizing).toBeUndefined();
  expect(hook.result.current.workspace).toMatchObject({
    expanded: true,
    conversationActive: true,
    width: preferred,
  });
  act(() => hook.result.current.setSessionId("other"));
  expect(hook.result.current.workspace.expanded).toBe(false);
  act(() => hook.result.current.setSessionId("s"));
  expect(hook.result.current.workspace).toMatchObject({
    expanded: true,
    conversationActive: true,
  });
  act(() => {
    startDrag("left", sidebar);
    move(sidebar + 100);
    stop();
  });
  expect(hook.result.current.leftWidth).toBe(320);
  expect(hook.result.current.workspace).toMatchObject({
    expanded: true,
    width: preferred,
  });
  act(() => {
    startDrag("left", 320);
    move(100);
    stop();
  });
  expect(hook.result.current.leftWidth).toBe(200);
  expect(hook.result.current.workspace.expanded).toBe(true);
  act(() => {
    startDrag("right", 200);
    move(600);
    stop();
  });
  expect(hook.result.current.workspace.expanded).toBe(true);
  act(() => hook.result.current.restoreWorkspace());
  expect(hook.result.current.workspace).toMatchObject({
    visible: true,
    expanded: false,
    width:
      1440 -
      200 -
      340 -
      (SIDEBAR_HANDLE_WIDTH + STAGE_ISLAND_INSET + WORKSPACE_HANDLE_WIDTH),
  });
  expect(document.body.style.userSelect).toBe("");
});
it("restores a split without left navigation and cleans the drag highlight on cancellation", async () => {
  vi.stubGlobal("innerWidth", 960);
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() => {
    hook.result.current.setPanel(true);
    hook.result.current.toggleSidebar();
  });
  act(() => hook.result.current.restoreWorkspace());
  expect(hook.result.current.rightWidth).toBe(
    960 - 340 - WORKSPACE_HANDLE_WIDTH,
  );
  const handle = document.createElement("div");
  handle.setPointerCapture = vi.fn();
  act(() =>
    hook.result.current.resize(
      {
        preventDefault: vi.fn(),
        clientX: 320,
        pointerId: 1,
        currentTarget: handle,
      } as unknown as React.PointerEvent<HTMLElement>,
      "right",
    ),
  );
  expect(handle.dataset.resizing).toBe("true");
  act(() => window.dispatchEvent(new MouseEvent("pointercancel")));
  expect(handle.dataset.resizing).toBeUndefined();
  expect(document.body.style.userSelect).toBe("");
});

it.each(["local", "remote"])(
  "reveals a recent %s window without replaying old pages and retains its raw cursor across live polling and navigation",
  async (targetHost) => {
    unread = false;
    mocks.loadHosts.mockResolvedValue([
      { id: "local", name: "Local" },
      { id: "remote", name: "Remote", ssh: "fixture" },
    ]);
    mocks.connect.mockImplementation(async (host: { id: string }) => ({
      kind: "hello",
      server_id: `server-${host.id}`,
      agents: [],
      history_window: true,
    }));
    const base = mocks.request.getMockImplementation()!;
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "history")
        return {
          kind: "history",
          session: session(),
          has_more: r.before === null,
          needs_earlier: false,
          before: r.before === null ? 3000 : null,
          events: [
            {
              seq: r.before === null ? 4000 : 2000,
              at: 1,
              session_id: "s",
              event: {
                kind: "text",
                text:
                  r.before === null ? "Complete latest reply" : "Earlier reply",
              },
            },
          ],
        };
      if (r.method === "poll")
        return {
          kind: "events",
          session: session(),
          has_more: false,
          events:
            r.after === 4000
              ? [
                  {
                    seq: 4001,
                    at: 2,
                    session_id: "s",
                    event: { kind: "notice", text: "Live update" },
                  },
                ]
              : [],
        };
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () =>
      result.current.openSession({ ...session(), hostId: targetHost }),
    );
    expect(result.current.historyLoading).toBe(false);
    expect(result.current.hasEarlierHistory).toBe(true);
    expect(result.current.events[0].seq).toBe(4000);
    expect(
      mocks.request.mock.calls.filter(
        ([h, r]) =>
          h === targetHost && r.method === "history" && r.before === null,
      ),
    ).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(650);
    });
    expect(result.current.events.at(-1)?.seq).toBe(4001);
    await act(async () => result.current.loadEarlierHistory());
    expect(mocks.request).toHaveBeenCalledWith(targetHost, {
      method: "history",
      session_id: "s",
      before: 3000,
    });
    expect(result.current.events.map((e) => e.seq)).toEqual([2000, 4000, 4001]);
    expect(result.current.hasEarlierHistory).toBe(false);
    await act(async () => result.current.createSession());
    const reads = mocks.request.mock.calls.filter(
      ([h, r]) => h === targetHost && r.method === "history",
    ).length;
    await act(async () =>
      result.current.openSession({ ...session(), hostId: targetHost }),
    );
    expect(result.current.historyLoading).toBe(false);
    expect(result.current.events.map((e) => e.seq)).toEqual([2000, 4000, 4001]);
    expect(
      mocks.request.mock.calls.filter(
        ([h, r]) => h === targetHost && r.method === "history",
      ),
    ).toHaveLength(reads);
  },
);

it("assembles a split final reply before revealing history without reading unrelated old pages", async () => {
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "server-local",
    agents: [],
    history_window: true,
  });
  const base = mocks.request.getMockImplementation()!;
  let finish!: (value: unknown) => void;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method !== "history") return base(host, r);
    if (r.before !== null)
      return new Promise((resolve) => {
        finish = resolve;
      });
    return {
      kind: "history",
      session: session(),
      has_more: true,
      needs_earlier: true,
      before: 100,
      events: [
        {
          seq: 200,
          at: 1,
          session_id: "s",
          event: { kind: "text", text: "end" },
        },
      ],
    };
  });
  const { result } = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    result.current.openSession({ ...session(), hostId: "local" }),
  );
  expect(result.current.historyLoading).toBe(true);
  expect(result.current.events).toEqual([]);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await act(async () =>
    finish({
      kind: "history",
      session: session(),
      has_more: true,
      needs_earlier: false,
      before: 50,
      events: [
        {
          seq: 99,
          at: 0,
          session_id: "s",
          event: { kind: "text", text: "begin" },
        },
      ],
    }),
  );
  expect(result.current.historyLoading).toBe(false);
  expect(result.current.events.map((e) => e.seq)).toEqual([99, 200]);
  expect(result.current.hasEarlierHistory).toBe(true);
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "history"),
  ).toHaveLength(2);
});

it.each([
  "/agents inspect",
  "/list-agents all",
  "/tasks 参数",
  "/agents\n请继续检查",
])(
  "opens local navigation for %s without admitting a turn or discarding arguments",
  async (text) => {
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    const before = hook.result.current.workspaceId;
    mocks.request.mockClear();
    let accepted = true;
    await act(async () => {
      accepted = await hook.result.current.send(text, null, null, null);
    });
    expect(accepted).toBe(false);
    expect(hook.result.current.sessionId).toBe("");
    expect(hook.result.current.workspaceId).toBe(before);
    expect(hook.result.current.workspace).toMatchObject({
      visible: true,
      current: "subagents",
    });
    expect(hook.result.current.error).toContain("此命令不接受参数");
    expect(mocks.request).not.toHaveBeenCalled();
  },
);

it.each(["/list-agents", "/agents", "/tasks", "/subagents"])(
  "opens %s without creating a conversation or sending an agent request",
  async (command) => {
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    const workspaceId = hook.result.current.workspaceId;
    mocks.request.mockClear();
    let accepted = false;
    await act(async () => {
      accepted = await hook.result.current.send(command, null, null, null);
    });
    expect(accepted).toBe(true);
    expect(hook.result.current.sessionId).toBe("");
    expect(hook.result.current.workspaceId).toBe(workspaceId);
    expect(hook.result.current.workspace).toMatchObject({
      visible: true,
      current: "subagents",
      conversationActive: false,
    });
    expect(mocks.request).not.toHaveBeenCalled();
  },
);

it("keeps the selected conversation and its status unchanged when opening the local agent list", async () => {
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  const before = hook.result.current.session;
  mocks.request.mockClear();
  await act(async () =>
    hook.result.current.send("  /list-agents ", null, null, null),
  );
  expect(hook.result.current.session).toEqual(before);
  expect(hook.result.current.workspace.current).toBe("subagents");
  expect(mocks.request).not.toHaveBeenCalled();
});

it.each(["/model", "/effort high"])(
  "guards %s before session persistence even if a caller bypasses the composer",
  async (text) => {
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    mocks.request.mockClear();
    await act(async () => {
      expect(await hook.result.current.send(text, null, null, null)).toBe(
        false,
      );
    });
    expect(hook.result.current.sessionId).toBe("");
    expect(hook.result.current.error).toContain("模型菜单");
    expect(mocks.request).not.toHaveBeenCalled();
  },
);

it("retains project ordering after host refresh and a new workbench mount", async () => {
  const projects = [
    { id: "p", name: "P", path: "/p" },
    { id: "second", name: "Second", path: "/second" },
  ];
  const original = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation((host, r) =>
    r.method === "projects"
      ? Promise.resolve({ kind: "projects", projects })
      : original(host, r),
  );
  const first = renderHook(useWorkbench);
  await act(async () => {});
  const ids = () => first.result.current.projects.map((p) => p.id);
  expect(ids()).toEqual(["p", "second"]);
  const selectedProject = first.result.current.projectId;
  act(() =>
    first.result.current.moveProject(
      JSON.stringify(["local", "second"]),
      JSON.stringify(["local", "p"]),
      false,
    ),
  );
  expect(ids()).toEqual(["second", "p"]);
  expect(first.result.current.projectId).toBe(selectedProject);
  await act(async () =>
    first.result.current.refreshHost(first.result.current.host),
  );
  expect(ids()).toEqual(["second", "p"]);
  first.unmount();
  const next = renderHook(useWorkbench);
  await act(async () => {});
  expect(next.result.current.projects.map((p) => p.id)).toEqual([
    "second",
    "p",
  ]);
});

it("keeps the known lifecycle when reconciling a previously accepted request", async () => {
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host, r) =>
    r.method === "send_queued"
      ? { kind: "accepted", duplicate: true }
      : base(host, r),
  );
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  const before = hook.result.current.session?.status;
  await act(async () => {
    expect(await hook.result.current.send("reconcile", null, null, null)).toBe(
      true,
    );
  });
  expect(hook.result.current.session?.status).toBe(before);
  expect(hook.result.current.admissionNotice).toContain("没有重复发送");
});

it.each([false, true])(
  "cleans archived session state only after confirmed close (failure=%s)",
  async (fails) => {
    const base = mocks.request.getMockImplementation()!;
    let finish!: (value: unknown) => void;
    mocks.request.mockImplementation(async (host, r) => {
      if (r.method === "open_agent_session")
        return new Promise((resolve) => {
          finish = resolve;
        });
      if (r.method === "archive_session") {
        if (fails) throw new Error("native close failed");
        return {
          kind: "session",
          session: { ...session(), archived: true, agent_session_open: false },
        };
      }
      return base(host, r);
    });
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    await act(async () =>
      hook.result.current.openSession({ ...session(), hostId: "local" }),
    );
    expect(finish).toBeTypeOf("function");
    await act(async () => {
      const archive = hook.result.current.sessionAction("local", {
        method: "archive_session",
        session_id: "s",
        archived: true,
      });
      if (fails) await expect(archive).rejects.toThrow("native close failed");
      else await archive;
    });
    expect(hook.result.current.sessionId).toBe(fails ? "s" : "");
    await act(async () => finish({ kind: "ok" }));
    expect(
      hook.result.current.sessions.find((s) => s.id === "s")?.archived,
    ).toBe(!fails);
    if (!fails) {
      expect(
        hook.result.current.agentSessionTransitions[
          JSON.stringify(["local", "s"])
        ],
      ).toBeUndefined();
      expect(
        mocks.request.mock.calls.some(
          ([, r]) => r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER,
        ),
      ).toBe(false);
      expect(
        mocks.request.mock.calls.some(
          ([, r]) => r.method === "close_agent_session",
        ),
      ).toBe(false);
    }
  },
);

it.each([
  { id: "traex", name: "Traex" },
  { id: "cursor", name: "Cursor Agent" },
])(
  "creates the selected $name and keeps the saved session Agent fixed",
  async ({ id, name }) => {
    const agents = [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "",
        provider_protocols: [],
      },
      {
        id,
        name,
        available: true,
        detail: "",
        provider_protocols: [],
      },
    ];
    mocks.connect.mockResolvedValue({
      kind: "hello",
      server_id: "server-local",
      agents,
    });
    const base = mocks.request.getMockImplementation()!;
    const created = {
      ...session(),
      id: "native",
      agent: id,
      agent_session_open: id !== "cursor",
    };
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "create_session")
        return { kind: "session", session: created };
      if (r.method === "send_queued")
        return { kind: "accepted", duplicate: false };
      if (r.method === "poll" && r.session_id === created.id)
        return {
          kind: "events",
          session: created,
          events: [],
          has_more: false,
        };
      return base(host, r);
    });
    const { result } = renderHook(useWorkbench);
    await act(async () => {});
    act(() => result.current.selectAgent(id));
    expect(result.current.agent?.id).toBe(id);
    await act(async () => {
      expect(await result.current.send("native turn", null, null, null)).toBe(
        true,
      );
    });
    expect(
      mocks.request.mock.calls.find(
        ([, r]) => r.method === "create_session",
      )?.[1],
    ).toMatchObject({ agent: id });
    act(() => result.current.selectAgent("claude"));
    expect(result.current.agent?.id).toBe(id);
  },
);

it("persists pinned ordering through native refresh, disconnect/reconnect and remount without sending a request to reorder", async () => {
  const rows = [
    { ...session(), id: "pin-a", title: "A", pinned_at: 2 },
    { ...session(), id: "pin-b", title: "B", pinned_at: 1 },
  ];
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation((host, r) =>
    r.method === "pinned_sessions"
      ? Promise.resolve({ kind: "sessions", sessions: rows })
      : base(host, r),
  );
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(hook.result.current.pinned.map((s) => s.id)).toEqual([
    "pin-a",
    "pin-b",
  ]);
  mocks.request.mockClear();
  act(() =>
    hook.result.current.movePinnedSession(
      JSON.stringify(["local", "pin-b"]),
      JSON.stringify(["local", "pin-a"]),
      false,
    ),
  );
  expect(hook.result.current.pinned.map((s) => s.id)).toEqual([
    "pin-b",
    "pin-a",
  ]);
  expect(mocks.request).not.toHaveBeenCalled();
  rows.reverse();
  await act(async () => vi.advanceTimersByTimeAsync(5000));
  expect(hook.result.current.pinned.map((s) => s.id)).toEqual([
    "pin-b",
    "pin-a",
  ]);
  await act(async () =>
    hook.result.current.refreshHost(hook.result.current.host),
  );
  expect(hook.result.current.pinned.map((s) => s.id)).toEqual([
    "pin-b",
    "pin-a",
  ]);
  hook.unmount();
  const restored = renderHook(useWorkbench);
  await act(async () => {});
  expect(restored.result.current.pinned.map((s) => s.id)).toEqual([
    "pin-b",
    "pin-a",
  ]);
});

it("keeps the selected conversation unread while Skills is visible and returns on task navigation", async () => {
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "local" }),
  );
  const original = hook.result.current.sessionId;
  focused = true;
  mocks.request.mockClear();
  act(() => hook.result.current.setModal("skills"));
  await act(async () => vi.advanceTimersByTimeAsync(1500));
  expect(hook.result.current.sessionId).toBe(original);
  expect(
    mocks.request.mock.calls.filter(
      ([, request]) => request.method === "mark_session_unread",
    ),
  ).toHaveLength(0);
  act(() => hook.result.current.openSession({ ...session(), hostId: "local" }));
  expect(hook.result.current.modal).toBeNull();
  expect(hook.result.current.sessionId).toBe(original);
  act(() => hook.result.current.setModal("skills"));
  await act(async () => hook.result.current.createSession());
  expect(hook.result.current.modal).toBeNull();
  expect(hook.result.current.sessionId).toBe("");
});

it("reads skill support independently from each connected host hello", async () => {
  mocks.loadHosts.mockResolvedValue([
    { id: "local", name: "Local" },
    { id: "remote", name: "Remote", ssh: "fixture-host", server_path: null },
  ]);
  mocks.connect.mockImplementation(async (host: { id: string }) => ({
    kind: "hello",
    server_id: `server-${host.id}`,
    agents: [],
    skill_management: host.id === "local",
    skill_file_import: host.id === "local",
  }));
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(hook.result.current.hostSupportsSkills("local")).toBe(true);
  expect(hook.result.current.hostSupportsSkills("remote")).toBe(false);
  expect(hook.result.current.hostSupportsSkills("missing")).toBe(false);
  expect(hook.result.current.hostSupportsSkillFiles("local")).toBe(true);
  expect(hook.result.current.hostSupportsSkillFiles("remote")).toBe(false);
  expect(hook.result.current.hostSupportsSkillFiles("missing")).toBe(false);
});

it("updates project directory via update_project, clears closed idle agent sessions while keeping history open, and reuses rename_project when path is unchanged", async () => {
  const pinnedRow: Session = {
    ...session(),
    id: "s",
    pinned_at: 10,
    agent_session_open: true,
    agent_session_busy: false,
  };
  let projectRow = { id: "p", name: "P", path: "/p" };
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "projects")
      return { kind: "projects", projects: [projectRow] };
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [pinnedRow] };
    if (r.method === "pinned_sessions")
      return { kind: "sessions", sessions: [pinnedRow] };
    if (r.method === "poll")
      return {
        kind: "events",
        session: pinnedRow,
        events: [userEvent("r1", 1)],
        has_more: false,
      };
    if (r.method === "rename_project") {
      projectRow = { ...projectRow, name: r.name };
      return { kind: "project", project: projectRow };
    }
    if (r.method === "update_project") {
      projectRow = { ...projectRow, name: r.name, path: r.path };
      return {
        kind: "project_updated",
        project: projectRow,
        closed_session_ids: ["s"],
      };
    }
    return base(host, r);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...pinnedRow, hostId: "local" }),
  );
  expect(hook.result.current.sessionId).toBe("s");
  expect(hook.result.current.pinned[0]?.agent_session_open).toBe(true);

  mocks.request.mockClear();
  let closed = await act(async () =>
    hook.result.current.updateProject("local", "p", "Renamed", "/p"),
  );
  expect(closed).toEqual([]);
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "rename_project",
    project_id: "p",
    name: "Renamed",
  });
  expect(hook.result.current.project).toMatchObject({
    id: "p",
    name: "Renamed",
    path: "/p",
  });

  mocks.request.mockClear();
  closed = await act(async () =>
    hook.result.current.updateProject("local", "p", "Moved", "/moved"),
  );
  expect(closed).toEqual(["s"]);
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "update_project",
    project_id: "p",
    name: "Moved",
    path: "/moved",
  });
  expect(hook.result.current.project).toMatchObject({
    id: "p",
    name: "Moved",
    path: "/moved",
  });
  expect(hook.result.current.sessionId).toBe("s");
  expect(hook.result.current.events).toHaveLength(1);
  expect(hook.result.current.sessions[0]?.agent_session_open).toBe(false);
  expect(hook.result.current.pinned[0]?.agent_session_open).toBe(false);
});

it.each([
  new ServerRequestError(
    "invalid_request",
    "unknown variant `update_project`, expected one of `hello`, `projects`",
  ),
  new ServerRequestError(
    "unsupported",
    "Server does not support update_project",
  ),
])(
  "maps unsupported update_project error ($code) from older servers to a clear upgrade message",
  async (serverError) => {
    const base = mocks.request.getMockImplementation()!;
    mocks.request.mockImplementation(async (host: string, r: Request) => {
      if (r.method === "update_project") throw serverError;
      return base(host, r);
    });
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    let caught: unknown;
    await act(async () => {
      try {
        await hook.result.current.updateProject("local", "p", "P", "/next");
      } catch (cause) {
        caught = cause;
      }
    });
    expect(caught).toBeInstanceOf(Error);
    expect((caught as Error).message).toContain("不支持修改项目目录");
  },
);

it("keeps draft workspaceId stable across selectTaskProject round-trips and rotates it after exiting a draft or closing a session", async () => {
  const createdSession: Session = {
    ...session(),
    id: "created-session",
    project_id: "p1",
  };
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "projects")
      return {
        kind: "projects",
        projects: [
          { id: "p1", name: "P1", path: "/p1" },
          { id: "p2", name: "P2", path: "/p2" },
        ],
      };
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [session()] };
    if (r.method === "create_session")
      return { kind: "session", session: createdSession };
    if (r.method === "send") return { kind: "accepted", duplicate: false };
    if (r.method === "archive_session")
      return {
        kind: "session",
        session: {
          ...createdSession,
          id: r.session_id,
          archived: true,
          agent_session_open: false,
        },
      };
    return base(host, r);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.createSession({
      id: "p1",
      name: "P1",
      path: "/p1",
      hostId: "local",
    }),
  );
  const firstDraftWorkspaceId = hook.result.current.workspaceId;
  expect(firstDraftWorkspaceId).toMatch(/^draft:/);

  // Project round-trip within the same open draft preserves workspaceId.
  act(() =>
    hook.result.current.selectTaskProject({
      id: "p2",
      name: "P2",
      path: "/p2",
      hostId: "local",
    }),
  );
  expect(hook.result.current.workspaceId).toBe(firstDraftWorkspaceId);
  act(() =>
    hook.result.current.selectTaskProject({
      id: "p1",
      name: "P1",
      path: "/p1",
      hostId: "local",
    }),
  );
  expect(hook.result.current.workspaceId).toBe(firstDraftWorkspaceId);

  // Persisting the draft into a session switches to the session workspaceId, and closing that session enters a brand-new draft workspaceId.
  await act(async () => {
    await hook.result.current.send("Start task", null, null, null);
  });
  expect(hook.result.current.workspaceId).toBe("created-session");
  await act(async () => {
    await hook.result.current.sessionAction("local", {
      method: "close_agent_session",
      session_id: "created-session",
    });
  });
  expect(hook.result.current.sessionId).toBe("");
  const secondDraftWorkspaceId = hook.result.current.workspaceId;
  expect(secondDraftWorkspaceId).toMatch(/^draft:/);
  expect(secondDraftWorkspaceId).not.toBe(firstDraftWorkspaceId);

  // Opening an existing session from the second draft and archiving it also yields a fresh draft workspaceId.
  act(() =>
    hook.result.current.openSession({
      ...session(),
      id: "existing-session",
      project_id: "p1",
      hostId: "local",
    }),
  );
  expect(hook.result.current.workspaceId).toBe("existing-session");
  await act(async () => {
    await hook.result.current.sessionAction("local", {
      method: "archive_session",
      session_id: "existing-session",
      archived: true,
    });
  });
  expect(hook.result.current.sessionId).toBe("");
  const thirdDraftWorkspaceId = hook.result.current.workspaceId;
  expect(thirdDraftWorkspaceId).toMatch(/^draft:/);
  expect(thirdDraftWorkspaceId).not.toBe(secondDraftWorkspaceId);
});

it("wakes backed-off event polling immediately on follow-up send without waiting 5s", async () => {
  const existing = {
    ...session(),
    id: "settled-session",
    status: "completed" as const,
    agent_session_open: true,
    agent_session_busy: false,
  };
  let storedEvents: Event[] = [
    {
      seq: 1,
      session_id: existing.id,
      at: 1,
      event: { kind: "user", text: "Initial turn", request_id: "req-1" },
    },
    {
      seq: 2,
      session_id: existing.id,
      at: 2,
      event: { kind: "state", status: "completed", message: null },
    },
  ];
  let currentStatus: Session["status"] = "completed";
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "sessions")
      return {
        kind: "sessions",
        sessions: [{ ...existing, status: currentStatus }],
      };
    if (req.method === "history")
      return {
        kind: "history",
        session: { ...existing, status: currentStatus },
        events: storedEvents,
        has_more: false,
        needs_earlier: false,
        before: null,
      };
    if (req.method === "poll")
      return {
        kind: "events",
        session: { ...existing, status: currentStatus },
        events: storedEvents.filter((entry) => entry.seq > req.after),
        has_more: false,
      };
    if (req.method === "send_queued") {
      currentStatus = "running";
      storedEvents = [
        ...storedEvents,
        {
          seq: 3,
          session_id: existing.id,
          at: 3,
          event: { kind: "user", text: req.text, request_id: req.request_id },
        },
      ];
      return { kind: "accepted", duplicate: false };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...existing, hostId: "local" }),
  );
  // Advance well past the 6x650ms initial window so the poll timer sits at 5000ms back-off.
  for (let step = 0; step < 10; step++) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
  }
  const pollsBeforeSend = mocks.request.mock.calls.filter(
    ([, req]) => req.method === "poll" && req.after < Number.MAX_SAFE_INTEGER,
  ).length;

  await act(async () => {
    await hook.result.current.send("Follow-up prompt", null, null, null);
  });

  const pollsAfterSend = mocks.request.mock.calls.filter(
    ([, req]) => req.method === "poll" && req.after < Number.MAX_SAFE_INTEGER,
  ).length;
  expect(pollsAfterSend).toBeGreaterThan(pollsBeforeSend);
  expect(
    hook.result.current.events.some(
      (entry) =>
        entry.event.kind === "user" && entry.event.text === "Follow-up prompt",
    ),
  ).toBe(true);
});

it("keeps poll_sync active while composer prediction stays pending with prediction_unchanged", async () => {
  vi.useFakeTimers();
  const base = mocks.request.getMockImplementation()!;
  const targetSession: Session = {
    ...session(),
    id: "s-pred-sync",
    project_id: "p1",
    title: "Prediction sync test",
    agent: "codex",
    native_id: "t-pred",
    status: "completed",
    created_at: 1,
    unread: false,
  };
  let pollSyncCount = 0;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-pred",
    agents: [{ id: "codex", name: "Codex", available: true, detail: "ok" }],
    permission_settings: true,
    history_window: true,
    composer_predictions: true,
    incremental_sync: true,
    long_poll: true,
  });
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "sync_session_states") {
      return {
        kind: "session_states",
        server_id: "srv-pred",
        state_seq: 1,
        runtime_seq: 1,
        reset: req.after_state_seq === 0,
        patches: [],
        upserts:
          req.after_state_seq === 0
            ? [{ session: targetSession, updated_at: 1, last_event_seq: 10 }]
            : [],
      };
    }
    if (req.method === "sessions")
      return { kind: "sessions", sessions: [targetSession] };
    if (req.method === "history") {
      return {
        kind: "history",
        session: targetSession,
        events: [
          {
            seq: 10,
            at: 1,
            session_id: targetSession.id,
            event: { kind: "user", text: "Hello", request_id: "req-1" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: {
          status: "pending",
          source_request_id: "req-1",
          source_user_seq: 10,
          generation_id: "gen-1",
          suggestion: null,
        },
      };
    }
    if (req.method === "poll_sync") {
      pollSyncCount += 1;
      if (pollSyncCount <= 4) {
        // Simulates server suppressing unchanged pending prediction bytes on the wire.
        return {
          kind: "events",
          session: targetSession,
          events: [],
          has_more: false,
          session_rev: "rev-1",
          prediction_unchanged: true,
        };
      }
      return {
        kind: "events",
        session: targetSession,
        events: [],
        has_more: false,
        session_rev: "rev-1",
        composer_prediction: {
          status: "ready",
          source_request_id: "req-1",
          source_user_seq: 10,
          generation_id: "gen-1",
          suggestion: "继续补充验证",
        },
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...targetSession, hostId: "local" }),
  );
  for (let i = 0; i < 8; i++) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(700);
    });
  }
  expect(pollSyncCount).toBeGreaterThanOrEqual(5);
  expect(hook.result.current.composerPrediction?.suggestion).toBe(
    "继续补充验证",
  );
});

it("pushes unopened background completion states without fetching content until clicked, then lazily loads and skips redundant RPCs on revisit", async () => {
  focused = true;
  const base = mocks.request.getMockImplementation()!;
  const s1: Session = {
    ...session(),
    id: "s1",
    project_id: "p",
    title: "Open chat",
    status: "completed",
    unread: false,
  };
  let s2: Session = {
    ...session(),
    id: "s2",
    project_id: "p",
    title: "Background chat",
    status: "running",
    unread: false,
  };
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-stream",
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "ok" },
    ],
    history_window: true,
    incremental_sync: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "sessions")
      return { kind: "sessions", sessions: [s1, s2] };
    if (req.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-stream",
        state_seq: 1,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: s1, updated_at: 1, last_event_seq: 5 },
          { session: s2, updated_at: 1, last_event_seq: 10 },
        ],
      };
    }
    if (req.method === "set_focus_session") return { kind: "ok" };
    if (req.method === "history") {
      const target = req.session_id === "s2" ? s2 : s1;
      const seq = req.session_id === "s2" ? 12 : 5;
      return {
        kind: "history",
        session: target,
        events: [
          {
            seq,
            at: 2,
            session_id: target.id,
            event: { kind: "text", text: `reply-${target.id}` },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
      };
    }
    if (req.method === "mark_session_unread") {
      if (req.session_id === "s2") s2 = { ...s2, unread: req.unread };
      return { kind: "session", session: req.session_id === "s2" ? s2 : s1 };
    }
    if (req.method === "poll_sync") {
      const target = req.session_id === "s2" ? s2 : s1;
      return { kind: "events", session: target, events: [], has_more: false };
    }
    return base(host, req);
  });

  const receivedHostEvents: unknown[] = [];
  const onHostStates = (ev: globalThis.Event) =>
    receivedHostEvents.push((ev as CustomEvent).detail);
  window.addEventListener(HOST_SESSION_STATES_EVENT, onHostStates);
  try {
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    expect(
      mocks.request.mock.calls.filter(([, r]) => r.method === "subscribe_host"),
    ).toHaveLength(1);

    // Background completion push arrives while s2 is NOT open.
    s2 = { ...s2, status: "completed", unread: true };
    act(() => {
      window.dispatchEvent(
        new CustomEvent(HOST_STREAM_EVENT, {
          detail: {
            host_id: "local",
            server_id: "srv-stream",
            event: {
              kind: "session_states",
              server_id: "srv-stream",
              state_seq: 2,
              runtime_seq: 1,
              reset: false,
              patches: [],
              upserts: [{ session: s2, updated_at: 2, last_event_seq: 12 }],
            },
          },
        }),
      );
    });

    const updatedS2 = hook.result.current.sessions.find((s) => s.id === "s2");
    expect(updatedS2?.status).toBe("completed");
    expect(updatedS2?.unread).toBe(true);
    expect(receivedHostEvents.length).toBeGreaterThanOrEqual(2);
    // ZERO content RPCs were made for the unopened background conversation.
    expect(
      mocks.request.mock.calls.filter(
        ([, r]) =>
          (r.method === "history" ||
            r.method === "poll_sync" ||
            r.method === "poll") &&
          r.session_id === "s2",
      ),
    ).toHaveLength(0);

    // Clicking into s2 lazily loads history once, clears unread, and focuses s2.
    await act(async () => {
      hook.result.current.openSession({ ...s2, hostId: "local" });
    });
    expect(hook.result.current.events.at(-1)?.seq).toBe(12);
    expect(
      mocks.request.mock.calls.filter(
        ([, r]) => r.method === "history" && r.session_id === "s2",
      ),
    ).toHaveLength(1);
    expect(
      mocks.request.mock.calls.some(
        ([, r]) =>
          r.method === "mark_session_unread" &&
          r.session_id === "s2" &&
          r.unread === false,
      ),
    ).toBe(true);
    expect(
      mocks.request.mock.calls.some(
        ([, r]) =>
          r.method === "set_focus_session" &&
          r.session_id === "s2" &&
          r.after_seq === 12,
      ),
    ).toBe(true);

    // Idle settled conversation does not poll on 650ms cadence.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(
      mocks.request.mock.calls.filter(
        ([, r]) => r.method === "poll_sync" && r.session_id === "s2",
      ),
    ).toHaveLength(0);

    // Switch to s1 and back to up-to-date idle s2 -> 0 extra history or poll_sync RPCs for s2.
    await act(async () => {
      hook.result.current.openSession({ ...s1, hostId: "local" });
    });
    await act(async () => {
      hook.result.current.openSession({ ...s2, hostId: "local" });
    });
    expect(
      mocks.request.mock.calls.filter(
        ([, r]) => r.method === "history" && r.session_id === "s2",
      ),
    ).toHaveLength(1);
    expect(
      mocks.request.mock.calls.filter(
        ([, r]) => r.method === "poll_sync" && r.session_id === "s2",
      ),
    ).toHaveLength(0);
  } finally {
    window.removeEventListener(HOST_SESSION_STATES_EVENT, onHostStates);
  }
});

it("recovers missed background completions via 30s client-initiated compensation sync_session_states", async () => {
  const base = mocks.request.getMockImplementation()!;
  let bg: Session = {
    ...session(),
    id: "s-bg",
    project_id: "p",
    title: "Background",
    status: "running",
    unread: false,
  };
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-comp",
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "ok" },
    ],
    history_window: true,
    incremental_sync: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "sessions") return { kind: "sessions", sessions: [bg] };
    if (req.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-comp",
        state_seq: 4,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [{ session: bg, updated_at: 1, last_event_seq: 3 }],
      };
    }
    if (req.method === "sync_session_states") {
      // Compensation poll must be an immediate non-blocking check (no wait_ms).
      expect(req.wait_ms).toBeUndefined();
      expect(req.after_state_seq).toBe(4);
      bg = { ...bg, status: "completed", unread: true };
      return {
        kind: "session_states",
        server_id: "srv-comp",
        state_seq: 5,
        runtime_seq: 1,
        reset: false,
        patches: [],
        upserts: [{ session: bg, updated_at: 2, last_event_seq: 8 }],
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(hook.result.current.sessions[0]?.status).toBe("running");

  // Simulate dropped server push: advance to 30s compensation window.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(hook.result.current.sessions[0]?.status).toBe("completed");
  expect(hook.result.current.sessions[0]?.unread).toBe(true);
});

it("applies pushed SessionEvents and recovers missed active events via 10s compensation poll_sync and SessionResyncRequired", async () => {
  const base = mocks.request.getMockImplementation()!;
  let activeSession: Session = {
    ...session(),
    id: "s-live",
    project_id: "p",
    title: "Live",
    status: "running",
    unread: false,
  };
  let nextPollSeq = 12;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-live",
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "ok" },
    ],
    history_window: true,
    incremental_sync: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "sessions")
      return { kind: "sessions", sessions: [activeSession] };
    if (req.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-live",
        state_seq: 1,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: activeSession, updated_at: 1, last_event_seq: 10 },
        ],
      };
    }
    if (req.method === "set_focus_session") return { kind: "ok" };
    if (req.method === "history") {
      return {
        kind: "history",
        session: activeSession,
        events: [
          {
            seq: 10,
            at: 1,
            session_id: "s-live",
            event: { kind: "user", text: "Go", request_id: "r1" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
      };
    }
    if (req.method === "poll_sync") {
      expect(req.wait_ms).toBeUndefined();
      const seq = nextPollSeq;
      nextPollSeq += 1;
      return {
        kind: "events",
        session: activeSession,
        events: [
          {
            seq,
            at: 3,
            session_id: "s-live",
            event: { kind: "text", text: `comp-${seq}` },
          },
        ],
        has_more: false,
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () => {
    hook.result.current.openSession({ ...activeSession, hostId: "local" });
  });

  // Live pushed SessionEvents updates transcript immediately without poll_sync.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-live",
          event: {
            kind: "session_events",
            session_id: "s-live",
            session: activeSession,
            events: [
              {
                seq: 11,
                at: 2,
                session_id: "s-live",
                event: { kind: "text", text: "pushed-11" },
              },
            ],
            has_more: false,
          },
        },
      }),
    );
  });
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10, 11]);
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "poll_sync"),
  ).toHaveLength(0);

  // Dropped push during active turn -> 10s client compensation poll_sync recovers seq 12.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10_000);
  });
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10, 11, 12]);

  // Oversized-frame SessionResyncRequired triggers immediate poll_sync catch-up (seq 13).
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-live",
          event: {
            kind: "session_resync_required",
            session_id: "s-live",
          },
        },
      }),
    );
  });
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([
    10, 11, 12, 13,
  ]);
});

it("auto-reconnects SSH host on online event, preserves sync watermark, catches up offline completions, and never replays sends", async () => {
  const base = mocks.request.getMockImplementation()!;
  mocks.loadHosts.mockResolvedValue([
    { id: "local", name: "Local" },
    { id: "remote", name: "Devbox", ssh: "devbox", server_path: "/srv" },
  ]);
  let offlineDone = false;
  let remoteSession: Session = {
    ...session(),
    id: "s-remote",
    project_id: "rp",
    title: "Remote job",
    status: "running",
    unread: false,
  };
  const subscribeSeqs: number[] = [];
  mocks.connect.mockImplementation(async (host: { id: string }) => ({
    kind: "hello",
    version: 1,
    server_id: `srv-${host.id}`,
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "ok" },
    ],
    history_window: true,
    incremental_sync: true,
    long_poll: true,
    event_stream: true,
  }));
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "projects") {
      return {
        kind: "projects",
        projects: [
          {
            id: host === "remote" ? "rp" : "p",
            name: host === "remote" ? "RemoteP" : "LocalP",
            path: "/p",
          },
        ],
      };
    }
    if (req.method === "sessions") {
      return {
        kind: "sessions",
        sessions: host === "remote" ? [remoteSession] : [],
      };
    }
    if (req.method === "subscribe_host") {
      if (host === "remote") {
        subscribeSeqs.push(req.after_state_seq);
        if (req.after_state_seq === 0) {
          return {
            kind: "session_states",
            server_id: "srv-remote",
            state_seq: 5,
            runtime_seq: 2,
            reset: true,
            patches: [],
            upserts: [
              { session: remoteSession, updated_at: 1, last_event_seq: 4 },
            ],
          };
        }
        return {
          kind: "session_states",
          server_id: "srv-remote",
          state_seq: 6,
          runtime_seq: 2,
          reset: false,
          patches: [],
          upserts: offlineDone
            ? [{ session: remoteSession, updated_at: 2, last_event_seq: 9 }]
            : [],
        };
      }
      return {
        kind: "session_states",
        server_id: "srv-local",
        state_seq: 1,
        runtime_seq: 0,
        reset: true,
        patches: [],
        upserts: [],
      };
    }
    if (req.method === "sync_session_states") {
      return {
        kind: "session_states",
        server_id: `srv-${host}`,
        state_seq: host === "remote" ? 6 : 1,
        runtime_seq: host === "remote" ? 2 : 0,
        reset: false,
        patches: [],
        upserts: [],
      };
    }
    return base(host, req);
  });

  const remoteFrames: { hostId: string; frame: unknown }[] = [];
  const onStates = (ev: globalThis.Event) => {
    const detail = (ev as CustomEvent<{ hostId: string; frame: unknown }>)
      .detail;
    if (detail?.hostId === "remote") remoteFrames.push(detail);
  };
  window.addEventListener(HOST_SESSION_STATES_EVENT, onStates);
  try {
    const hook = renderHook(useWorkbench);
    await act(async () => {});
    expect(subscribeSeqs).toEqual([0]);

    // Simulate laptop going offline / SSH bridge EOF.
    act(() => {
      window.dispatchEvent(
        new CustomEvent(HOST_DISCONNECTED_EVENT, {
          detail: new HostConnectionError("remote", "SSH disconnected"),
        }),
      );
    });
    expect(hook.result.current.hostConnectionStatus("remote")).toBe("failed");

    // Server completes remoteSession while laptop is offline.
    offlineDone = true;
    remoteSession = { ...remoteSession, status: "completed", unread: true };

    // Laptop regains network connectivity -> immediate reconnect and delta catch-up.
    await act(async () => {
      window.dispatchEvent(new Event("online"));
      await vi.advanceTimersByTimeAsync(10);
    });

    expect(hook.result.current.hostConnectionStatus("remote")).toBe(
      "connected",
    );
    // Watermark state_seq=5 was preserved across disconnect for incremental catch-up.
    expect(subscribeSeqs).toEqual([0, 5]);
    const latest = remoteFrames.at(-1)?.frame as {
      reset: boolean;
      upserts: { session: Session }[];
    };
    expect(latest.reset).toBe(false);
    expect(latest.upserts[0]?.session.status).toBe("completed");
    expect(latest.upserts[0]?.session.unread).toBe(true);
    // Unopened remote conversation was never fetched for transcript content and no send replayed.
    expect(
      mocks.request.mock.calls.filter(
        ([h, r]) =>
          h === "remote" &&
          (r.method === "history" ||
            r.method === "poll_sync" ||
            r.method === "send" ||
            r.method === "send_queued"),
      ),
    ).toHaveLength(0);
  } finally {
    window.removeEventListener(HOST_SESSION_STATES_EVENT, onStates);
  }
});

it("preserves concurrently polled latest turn when loadEarlierHistory completes in the same batch", async () => {
  vi.useFakeTimers();
  const s1: Session = {
    ...session(),
    id: "s1",
    status: "completed",
    unread: false,
  };
  const s2: Session = {
    ...session(),
    id: "s2",
    status: "completed",
    unread: false,
  };
  const turn1: Event[] = [
    {
      seq: 10,
      at: 10,
      session_id: "s1",
      event: { kind: "user", text: "Turn 1", request_id: "r1" },
    },
    { seq: 11, at: 11, session_id: "s1", event: { kind: "text", text: "A1" } },
    {
      seq: 12,
      at: 12,
      session_id: "s1",
      event: { kind: "state", status: "completed", message: null },
    },
  ];
  const turn2: Event[] = [
    {
      seq: 20,
      at: 20,
      session_id: "s1",
      event: { kind: "user", text: "Turn 2", request_id: "r2" },
    },
    { seq: 21, at: 21, session_id: "s1", event: { kind: "text", text: "A2" } },
    {
      seq: 22,
      at: 22,
      session_id: "s1",
      event: { kind: "state", status: "completed", message: null },
    },
  ];
  const turn3: Event[] = [
    {
      seq: 30,
      at: 30,
      session_id: "s1",
      event: { kind: "user", text: "Turn 3", request_id: "r3" },
    },
    { seq: 31, at: 31, session_id: "s1", event: { kind: "text", text: "A3" } },
    {
      seq: 32,
      at: 32,
      session_id: "s1",
      event: { kind: "state", status: "completed", message: null },
    },
  ];
  let resolvePoll!: (value: unknown) => void;
  let resolveEarlier!: (value: unknown) => void;
  let holdNextPoll = false;
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockImplementation(async () => ({
    kind: "hello",
    server_id: "srv-race",
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "" },
    ],
    history_window: true,
    incremental_sync: true,
  }));
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "projects") {
      return {
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      };
    }
    if (req.method === "sessions") {
      return { kind: "sessions", sessions: [s1, s2] };
    }
    if (req.method === "sync_session_states") {
      return {
        kind: "session_states",
        server_id: "srv-race",
        state_seq: 1,
        runtime_seq: 0,
        reset: req.after_state_seq === 0,
        patches: [],
        upserts:
          req.after_state_seq === 0
            ? [
                { session: s1, updated_at: 1, last_event_seq: 22 },
                { session: s2, updated_at: 1, last_event_seq: 1 },
              ]
            : [],
      };
    }
    if (req.method === "history" && req.session_id === "s1") {
      if (req.before === null) {
        return {
          kind: "history",
          session: s1,
          events: turn2,
          has_more: true,
          needs_earlier: false,
          before: 20,
          composer_prediction: null,
        };
      }
      return new Promise((resolve) => {
        resolveEarlier = resolve;
      });
    }
    if (req.method === "history" && req.session_id === "s2") {
      return {
        kind: "history",
        session: s2,
        events: [],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (req.method === "poll_sync" && req.session_id === "s1") {
      if (holdNextPoll) {
        holdNextPoll = false;
        return new Promise((resolve) => {
          resolvePoll = resolve;
        });
      }
      return {
        kind: "events",
        session: s1,
        events: [],
        has_more: false,
        composer_prediction: null,
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() => hook.result.current.openSession({ ...s1, hostId: "local" }));
  await act(async () => {});
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([20, 21, 22]);
  expect(hook.result.current.hasEarlierHistory).toBe(true);

  // Switch away to s2 while Turn 3 finishes on s1.
  act(() => hook.result.current.openSession({ ...s2, hostId: "local" }));
  await act(async () => {});

  // Return to cached s1: poll_sync fetches Turn 3 while auto-fill loads Turn 1 concurrently.
  holdNextPoll = true;
  act(() => hook.result.current.openSession({ ...s1, hostId: "local" }));
  await act(async () => {});
  let loading!: Promise<void>;
  act(() => {
    loading = hook.result.current.loadEarlierHistory(10);
  });

  // Resolve poll_sync (Turn 3) and loadEarlierHistory (Turn 1) in the same React batch.
  await act(async () => {
    resolvePoll({
      kind: "events",
      session: s1,
      events: turn3,
      has_more: false,
      composer_prediction: null,
    });
    resolveEarlier({
      kind: "history",
      session: s1,
      events: turn1,
      has_more: false,
      needs_earlier: false,
      before: null,
      composer_prediction: null,
    });
    await loading;
  });

  expect(hook.result.current.events.map((e) => e.seq)).toEqual([
    10, 11, 12, 20, 21, 22, 30, 31, 32,
  ]);
  expect(hook.result.current.hasEarlierHistory).toBe(false);
});

it("keeps loadEarlierHistory working and preserves latest turn when HistoryCache evicts an oversized conversation", async () => {
  vi.useFakeTimers();
  const s1: Session = {
    ...session(),
    id: "big",
    status: "completed",
    unread: false,
  };
  // Each event is ~10 MiB in UTF-16 estimation; combined exceeds the 16 MiB HistoryCache cap.
  const largePayload = "x".repeat(5 * 1024 * 1024);
  const initialEvents: Event[] = [
    {
      seq: 20,
      at: 20,
      session_id: "big",
      event: { kind: "user", text: "Turn 2", request_id: "r2" },
    },
    {
      seq: 21,
      at: 21,
      session_id: "big",
      event: { kind: "text", text: largePayload },
    },
  ];
  const latestTurn: Event[] = [
    {
      seq: 30,
      at: 30,
      session_id: "big",
      event: { kind: "user", text: "Turn 3", request_id: "r3" },
    },
    {
      seq: 31,
      at: 31,
      session_id: "big",
      event: { kind: "text", text: largePayload },
    },
    {
      seq: 32,
      at: 32,
      session_id: "big",
      event: { kind: "state", status: "completed", message: null },
    },
  ];
  const earlierTurn: Event[] = [
    {
      seq: 10,
      at: 10,
      session_id: "big",
      event: { kind: "user", text: "Turn 1", request_id: "r1" },
    },
    {
      seq: 11,
      at: 11,
      session_id: "big",
      event: { kind: "text", text: "Earlier reply" },
    },
  ];
  let deliveredLatest = false;
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockImplementation(async () => ({
    kind: "hello",
    server_id: "srv-big",
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "" },
    ],
    history_window: true,
    incremental_sync: true,
  }));
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "projects") {
      return {
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      };
    }
    if (req.method === "sessions") {
      return { kind: "sessions", sessions: [s1] };
    }
    if (req.method === "sync_session_states") {
      return {
        kind: "session_states",
        server_id: "srv-big",
        state_seq: 1,
        runtime_seq: 0,
        reset: req.after_state_seq === 0,
        patches: [],
        upserts:
          req.after_state_seq === 0
            ? [{ session: s1, updated_at: 1, last_event_seq: 21 }]
            : [],
      };
    }
    if (req.method === "history" && req.session_id === "big") {
      if (req.before === null) {
        return {
          kind: "history",
          session: s1,
          events: initialEvents,
          has_more: true,
          needs_earlier: false,
          before: 20,
          composer_prediction: null,
        };
      }
      return {
        kind: "history",
        session: s1,
        events: earlierTurn,
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (req.method === "poll_sync" && req.session_id === "big") {
      const events = deliveredLatest ? [] : latestTurn;
      deliveredLatest = true;
      return {
        kind: "events",
        session: s1,
        events,
        has_more: false,
        composer_prediction: null,
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() => hook.result.current.openSession({ ...s1, hostId: "local" }));
  await act(async () => {});
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([20, 21]);

  // Next poll delivers Turn 3, pushing total size > 16 MiB and evicting `big` from HistoryCache.
  await act(async () => vi.advanceTimersByTimeAsync(650));
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([
    20, 21, 30, 31, 32,
  ]);
  expect(hook.result.current.hasEarlierHistory).toBe(true);

  // Loading earlier history still succeeds and retains Turn 3 despite HistoryCache eviction.
  await act(async () => {
    await hook.result.current.loadEarlierHistory();
  });
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([
    10, 11, 20, 21, 30, 31, 32,
  ]);
  expect(hook.result.current.hasEarlierHistory).toBe(false);
});

it("falls back to compensation poll_sync when SetFocusSession fails transiently on an event_stream host", async () => {
  vi.useFakeTimers();
  const s1: Session = {
    ...session(),
    id: "focus-fallback",
    status: "completed",
    unread: false,
  };
  const s2: Session = {
    ...session(),
    id: "other",
    status: "completed",
    unread: false,
  };
  let failNextFocus = false;
  let pollSyncAfter: number[] = [];
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockImplementation(async () => ({
    kind: "hello",
    server_id: "srv-focus",
    agents: [
      { id: "claude", name: "Claude Code", available: true, detail: "" },
    ],
    history_window: true,
    incremental_sync: true,
    long_poll: true,
    event_stream: true,
  }));
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "projects") {
      return {
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      };
    }
    if (req.method === "sessions") {
      return { kind: "sessions", sessions: [s1, s2] };
    }
    if (req.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-focus",
        state_seq: 1,
        runtime_seq: 0,
        reset: true,
        patches: [],
        upserts: [
          { session: s1, updated_at: 1, last_event_seq: 10 },
          { session: s2, updated_at: 1, last_event_seq: 1 },
        ],
      };
    }
    if (req.method === "history" && req.session_id === "focus-fallback") {
      return {
        kind: "history",
        session: s1,
        events: [
          {
            seq: 10,
            at: 10,
            session_id: "focus-fallback",
            event: { kind: "user", text: "T1", request_id: "r1" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (req.method === "history" && req.session_id === "other") {
      return {
        kind: "history",
        session: s2,
        events: [],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (req.method === "set_focus_session") {
      if (failNextFocus && req.session_id === "focus-fallback") {
        failNextFocus = false;
        throw new Error("transient focus failure");
      }
      return { kind: "ok" };
    }
    if (req.method === "poll_sync" && req.session_id === "focus-fallback") {
      pollSyncAfter.push(req.after);
      return {
        kind: "events",
        session: s1,
        events: [
          {
            seq: 20,
            at: 20,
            session_id: "focus-fallback",
            event: { kind: "user", text: "T2", request_id: "r2" },
          },
        ],
        has_more: false,
        composer_prediction: null,
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  act(() => hook.result.current.openSession({ ...s1, hostId: "local" }));
  await act(async () => {});
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10]);

  act(() => hook.result.current.openSession({ ...s2, hostId: "local" }));
  await act(async () => {});

  // Returning to cached s1 skips initial poll_sync via canSkipInitialContentRpc,
  // but a transient set_focus_session failure immediately falls back to poll_sync.
  failNextFocus = true;
  act(() => hook.result.current.openSession({ ...s1, hostId: "local" }));
  await act(async () => {});

  expect(pollSyncAfter).toEqual([10]);
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10, 20]);
});

it("does not skip unfetched catch-up pages when a newer session_events push arrives mid-catchup", async () => {
  const s1: Session = {
    ...session(),
    id: "catchup-gap",
    project_id: "p",
    status: "running",
    unread: false,
  };
  const s2: Session = {
    ...session(),
    id: "other-gap",
    project_id: "p",
    status: "completed",
    unread: false,
  };
  let remoteLastSeq = 10;
  const pollSyncAfter: number[] = [];
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-catchup",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "ok",
      },
    ],
    history_window: true,
    incremental_sync: true,
    multiplexed_rpc: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation(async (host, req) => {
    if (req.method === "projects") {
      return {
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      };
    }
    if (req.method === "sessions") {
      return { kind: "sessions", sessions: [s1, s2] };
    }
    if (req.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-catchup",
        state_seq: 1,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: s1, updated_at: 1, last_event_seq: remoteLastSeq },
          { session: s2, updated_at: 1, last_event_seq: 1 },
        ],
      };
    }
    if (req.method === "history" && req.session_id === "catchup-gap") {
      return {
        kind: "history",
        session: s1,
        events: [
          {
            seq: 10,
            at: 10,
            session_id: "catchup-gap",
            event: { kind: "user", text: "T1", request_id: "r1" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (req.method === "history" && req.session_id === "other-gap") {
      return {
        kind: "history",
        session: s2,
        events: [],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (req.method === "set_focus_session") {
      return { kind: "ok" };
    }
    if (req.method === "poll_sync" && req.session_id === "catchup-gap") {
      pollSyncAfter.push(req.after);
      if (req.after === 10) {
        return {
          kind: "events",
          session: s1,
          events: [
            {
              seq: 11,
              at: 11,
              session_id: "catchup-gap",
              event: { kind: "text", text: "page1-11" },
            },
            {
              seq: 12,
              at: 12,
              session_id: "catchup-gap",
              event: { kind: "text", text: "page1-12" },
            },
          ],
          has_more: true,
          composer_prediction: null,
        };
      }
      if (req.after === 12) {
        return {
          kind: "events",
          session: s1,
          events: [
            {
              seq: 13,
              at: 13,
              session_id: "catchup-gap",
              event: { kind: "text", text: "page2-13" },
            },
            {
              seq: 14,
              at: 14,
              session_id: "catchup-gap",
              event: { kind: "text", text: "page2-14" },
            },
          ],
          has_more: true,
          composer_prediction: null,
        };
      }
      if (req.after === 14) {
        return {
          kind: "events",
          session: { ...s1, status: "completed" },
          events: [
            {
              seq: 20,
              at: 20,
              session_id: "catchup-gap",
              event: { kind: "text", text: "page3-20" },
            },
          ],
          has_more: false,
          composer_prediction: null,
        };
      }
      return {
        kind: "events",
        session: { ...s1, status: "completed" },
        events: [],
        has_more: false,
        composer_prediction: null,
      };
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () => {
    hook.result.current.openSession({ ...s1, hostId: "local" });
  });
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10]);

  // Switch away, advance server state behind the cached cursor, then switch back.
  await act(async () => {
    hook.result.current.openSession({ ...s2, hostId: "local" });
  });
  remoteLastSeq = 20;
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-catchup",
          event: {
            kind: "session_states",
            server_id: "srv-catchup",
            state_seq: 2,
            runtime_seq: 1,
            reset: false,
            patches: [
              {
                id: "catchup-gap",
                project_id: "p",
                status: "running",
                unread: false,
                archived: false,
                updated_at: 20,
                last_event_seq: 20,
                agent_session_open: true,
                agent_session_busy: true,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
  });

  // Reopen cached s1: page 1 (11, 12, has_more: true) completes and schedules page 2 via setTimeout(..., 0).
  await act(async () => {
    hook.result.current.openSession({ ...s1, hostId: "local" });
  });
  expect(pollSyncAfter).toEqual([10]);
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10, 11, 12]);

  // Before page 2 runs, a newer live push with seq=20 arrives. It MUST NOT advance cursor to 20.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-catchup",
          event: {
            kind: "session_events",
            session_id: "catchup-gap",
            session: { ...s1, status: "completed" },
            events: [
              {
                seq: 20,
                at: 20,
                session_id: "catchup-gap",
                event: { kind: "text", text: "page3-20" },
              },
            ],
            has_more: false,
          },
        },
      }),
    );
  });
  // Cursor must still sit at 12 until sequential catch-up drains 13, 14, then 20.
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([10, 11, 12]);

  // Drain scheduled catch-up pages (page 2 -> 13, 14; page 3 -> 20).
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });
  expect(pollSyncAfter).toEqual([10, 12, 14]);
  expect(hook.result.current.events.map((e) => e.seq)).toEqual([
    10, 11, 12, 13, 14, 20,
  ]);
});

it("drops late or partially stale compensation session_states without reverting completed unread state", async () => {
  const runningBg: Session = {
    ...session(),
    id: "bg-race",
    project_id: "p",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  let resolveLateComp1: ((v: ProtocolResponse) => void) | undefined;
  let resolveLateComp2: ((v: ProtocolResponse) => void) | undefined;
  const compRequests: Array<{ state: number; runtime: number }> = [];
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-wm",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "ok",
      },
    ],
    history_window: true,
    incremental_sync: true,
    multiplexed_rpc: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation((host, req) => {
    if (req.method === "projects") {
      return Promise.resolve({
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      });
    }
    if (req.method === "sessions") {
      return Promise.resolve({ kind: "sessions", sessions: [runningBg] });
    }
    if (req.method === "subscribe_host") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-wm",
        state_seq: 1,
        runtime_seq: 5,
        reset: true,
        patches: [],
        upserts: [{ session: runningBg, updated_at: 1, last_event_seq: 5 }],
      });
    }
    if (req.method === "sync_session_states") {
      compRequests.push({
        state: req.after_state_seq,
        runtime: req.after_runtime_seq ?? 0,
      });
      if (compRequests.length === 1) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveLateComp1 = resolve;
        });
      }
      if (compRequests.length === 2) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveLateComp2 = resolve;
        });
      }
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-wm",
        state_seq: 3,
        runtime_seq: 6,
        reset: false,
        patches: [
          {
            id: "bg-race",
            project_id: "p",
            status: "completed",
            unread: true,
            archived: false,
            updated_at: 3,
            last_event_seq: 12,
            agent_session_open: false,
            agent_session_busy: false,
          },
        ],
        upserts: [],
      });
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});

  // Kick off compensation #1 (at 30s) while server still has older snapshot.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(compRequests).toEqual([{ state: 1, runtime: 5 }]);

  // Before compensation #1 returns, push delivers completed + unread at (state_seq: 3, runtime_seq: 5).
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-wm",
          event: {
            kind: "session_states",
            server_id: "srv-wm",
            state_seq: 3,
            runtime_seq: 5,
            reset: false,
            patches: [
              {
                id: "bg-race",
                project_id: "p",
                status: "completed",
                unread: true,
                archived: false,
                updated_at: 3,
                last_event_seq: 12,
                agent_session_open: true,
                agent_session_busy: false,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
  });
  expect(hook.result.current.sessions[0]?.status).toBe("completed");
  expect(hook.result.current.sessions[0]?.unread).toBe(true);

  // Late compensation #1 resolves with stale state_seq=2 and EQUAL runtime_seq=5.
  await act(async () => {
    resolveLateComp1?.({
      kind: "session_states",
      server_id: "srv-wm",
      state_seq: 2,
      runtime_seq: 5,
      reset: false,
      patches: [
        {
          id: "bg-race",
          project_id: "p",
          status: "running",
          unread: false,
          archived: false,
          updated_at: 2,
          last_event_seq: 8,
          agent_session_open: true,
          agent_session_busy: true,
        },
      ],
      upserts: [],
    });
  });
  expect(hook.result.current.sessions[0]?.status).toBe("completed");
  expect(hook.result.current.sessions[0]?.unread).toBe(true);

  // Trigger compensation #2 and resolve with CROSSED watermarks (stale state_seq=2, newer runtime_seq=6):
  // must NOT revert completed/unread AND must queue a unified compensation sync from min((3,5),(2,6)) = (2, 5).
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  await act(async () => {
    resolveLateComp2?.({
      kind: "session_states",
      server_id: "srv-wm",
      state_seq: 2,
      runtime_seq: 6,
      reset: false,
      patches: [
        {
          id: "bg-race",
          project_id: "p",
          status: "running",
          unread: false,
          archived: false,
          updated_at: 2,
          last_event_seq: 8,
          agent_session_open: false,
          agent_session_busy: false,
        },
      ],
      upserts: [],
    });
  });
  expect(hook.result.current.sessions[0]?.status).toBe("completed");
  expect(hook.result.current.sessions[0]?.unread).toBe(true);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });
  expect(compRequests).toEqual([
    { state: 1, runtime: 5 },
    { state: 3, runtime: 5 },
    { state: 2, runtime: 5 },
  ]);
  expect(hook.result.current.sessions[0]?.status).toBe("completed");
  expect(hook.result.current.sessions[0]?.unread).toBe(true);
  expect(hook.result.current.sessions[0]?.agent_session_open).toBe(false);
});

it("applies another session's completion from an in-flight compensation frame even after a newer push advances host watermark", async () => {
  const sA: Session = {
    ...session(),
    id: "comp-session-a",
    project_id: "p",
    title: "Session A",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  const sB: Session = {
    ...session(),
    id: "comp-session-b",
    project_id: "p",
    title: "Session B",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  let resolveComp: ((v: ProtocolResponse) => void) | undefined;
  const compRequests: Array<{ state: number; runtime: number }> = [];
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-multi-comp",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "ok",
      },
    ],
    history_window: true,
    incremental_sync: true,
    multiplexed_rpc: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation((host, req) => {
    if (req.method === "projects") {
      return Promise.resolve({
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      });
    }
    if (req.method === "sessions") {
      return Promise.resolve({ kind: "sessions", sessions: [sA, sB] });
    }
    if (req.method === "subscribe_host") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-multi-comp",
        state_seq: 5,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: sA, updated_at: 5, last_event_seq: 10 },
          { session: sB, updated_at: 5, last_event_seq: 10 },
        ],
      });
    }
    if (req.method === "sync_session_states") {
      compRequests.push({
        state: req.after_state_seq,
        runtime: req.after_runtime_seq ?? 0,
      });
      if (compRequests.length === 1) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveComp = resolve;
        });
      }
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-multi-comp",
        state_seq: 7,
        runtime_seq: 1,
        reset: false,
        patches: [],
        upserts: [],
      });
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});

  // 1. Trigger 30s compensation sync from (5, 1); push (6, 1) for sA was missed.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(compRequests).toEqual([{ state: 5, runtime: 1 }]);

  // 2. While compensation is in flight, a newer push (7, 1) arrives for sB only.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-multi-comp",
          event: {
            kind: "session_states",
            server_id: "srv-multi-comp",
            state_seq: 7,
            runtime_seq: 1,
            reset: false,
            patches: [
              {
                id: "comp-session-b",
                project_id: "p",
                status: "completed",
                unread: true,
                archived: false,
                updated_at: 7,
                last_event_seq: 20,
                agent_session_open: true,
                agent_session_busy: false,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
  });
  expect(
    hook.result.current.sessions.find((s) => s.id === "comp-session-b")?.status,
  ).toBe("completed");
  expect(
    hook.result.current.sessions.find((s) => s.id === "comp-session-a")?.status,
  ).toBe("running");

  // 3. In-flight compensation resolves at (6, 1) carrying BOTH sA (completed+unread)
  //    and stale sB (running). sA MUST apply while stale sB MUST be filtered out.
  await act(async () => {
    resolveComp?.({
      kind: "session_states",
      server_id: "srv-multi-comp",
      state_seq: 6,
      runtime_seq: 1,
      reset: false,
      patches: [
        {
          id: "comp-session-a",
          project_id: "p",
          status: "completed",
          unread: true,
          archived: false,
          updated_at: 6,
          last_event_seq: 15,
          agent_session_open: true,
          agent_session_busy: false,
        },
        {
          id: "comp-session-b",
          project_id: "p",
          status: "running",
          unread: false,
          archived: false,
          updated_at: 5,
          last_event_seq: 10,
          agent_session_open: true,
          agent_session_busy: true,
        },
      ],
      upserts: [],
    });
  });

  const finalA = hook.result.current.sessions.find(
    (s) => s.id === "comp-session-a",
  );
  const finalB = hook.result.current.sessions.find(
    (s) => s.id === "comp-session-b",
  );
  expect(finalA?.status).toBe("completed");
  expect(finalA?.unread).toBe(true);
  expect(finalB?.status).toBe("completed");
  expect(finalB?.unread).toBe(true);

  // 4. Subsequent compensation keeps host watermark at (7, 1) without regressing to (6, 1).
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(compRequests).toEqual([
    { state: 5, runtime: 1 },
    { state: 7, runtime: 1 },
  ]);
});

it("preserves earlier cursor on queued compensation when another session pushes while sync is in flight", async () => {
  const sA: Session = {
    ...session(),
    id: "queued-session-a",
    project_id: "p",
    title: "Queued A",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  const sB: Session = {
    ...session(),
    id: "queued-session-b",
    project_id: "p",
    title: "Queued B",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  let resolveComp1: ((v: ProtocolResponse) => void) | undefined;
  const compRequests: Array<{ state: number; runtime: number }> = [];
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-queued-comp",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "ok",
      },
    ],
    history_window: true,
    incremental_sync: true,
    multiplexed_rpc: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation((host, req) => {
    if (req.method === "projects") {
      return Promise.resolve({
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      });
    }
    if (req.method === "sessions") {
      return Promise.resolve({ kind: "sessions", sessions: [sA, sB] });
    }
    if (req.method === "subscribe_host") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-queued-comp",
        state_seq: 5,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: sA, updated_at: 5, last_event_seq: 10 },
          { session: sB, updated_at: 5, last_event_seq: 10 },
        ],
      });
    }
    if (req.method === "sync_session_states") {
      compRequests.push({
        state: req.after_state_seq,
        runtime: req.after_runtime_seq ?? 0,
      });
      if (compRequests.length === 1) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveComp1 = resolve;
        });
      }
      // Server returns session A's state_seq=6 completion ONLY when after_state_seq < 6.
      const patches =
        req.after_state_seq < 6
          ? [
              {
                id: "queued-session-a",
                project_id: "p",
                status: "completed" as const,
                unread: true,
                archived: false,
                updated_at: 6,
                last_event_seq: 15,
                agent_session_open: true,
                agent_session_busy: false,
              },
              {
                id: "queued-session-b",
                project_id: "p",
                status: "completed" as const,
                unread: true,
                archived: false,
                updated_at: 7,
                last_event_seq: 20,
                agent_session_open: true,
                agent_session_busy: false,
              },
            ]
          : [];
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-queued-comp",
        state_seq: 7,
        runtime_seq: 1,
        reset: false,
        patches,
        upserts: [],
      });
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});

  // 1. Periodic compensation #1 starts at (5, 1) and stays in flight.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(compRequests).toEqual([{ state: 5, runtime: 1 }]);

  // 2. While comp #1 is in flight, session B pushes (7, 1) (advancing host watermark to 7),
  //    and an online event queues a follow-up compensation sync.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-queued-comp",
          event: {
            kind: "session_states",
            server_id: "srv-queued-comp",
            state_seq: 7,
            runtime_seq: 1,
            reset: false,
            patches: [
              {
                id: "queued-session-b",
                project_id: "p",
                status: "completed",
                unread: true,
                archived: false,
                updated_at: 7,
                last_event_seq: 20,
                agent_session_open: true,
                agent_session_busy: false,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
    window.dispatchEvent(new Event("online"));
  });

  // 3. Comp #1 resolves empty at (5, 1) (sampled before A completed). The queued follow-up
  //    MUST still request after_state_seq=5 (not 7), recovering session A's completion.
  await act(async () => {
    resolveComp1?.({
      kind: "session_states",
      server_id: "srv-queued-comp",
      state_seq: 5,
      runtime_seq: 1,
      reset: false,
      patches: [],
      upserts: [],
    });
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });

  expect(compRequests).toEqual([
    { state: 5, runtime: 1 },
    { state: 5, runtime: 1 },
  ]);
  const finalA = hook.result.current.sessions.find(
    (s) => s.id === "queued-session-a",
  );
  const finalB = hook.result.current.sessions.find(
    (s) => s.id === "queued-session-b",
  );
  expect(finalA?.status).toBe("completed");
  expect(finalA?.unread).toBe(true);
  expect(finalB?.status).toBe("completed");
  expect(finalB?.unread).toBe(true);
});

it("preserves pre-drop cursor on queued host session_resync_required to recover archived sessions without reverting newer sessions", async () => {
  const sA: Session = {
    ...session(),
    id: "resync-session-a",
    project_id: "p",
    title: "Resync A",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  const sB: Session = {
    ...session(),
    id: "resync-session-b",
    project_id: "p",
    title: "Resync B",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  const sC: Session = {
    ...session(),
    id: "resync-session-c",
    project_id: "p",
    title: "Resync C",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  let resolveComp1: ((v: ProtocolResponse) => void) | undefined;
  let resolveComp2: ((v: ProtocolResponse) => void) | undefined;
  const compRequests: Array<{ state: number; runtime: number }> = [];
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-resync-queued",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "ok",
      },
    ],
    history_window: true,
    incremental_sync: true,
    multiplexed_rpc: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation((host, req) => {
    if (req.method === "projects") {
      return Promise.resolve({
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      });
    }
    if (req.method === "sessions") {
      return Promise.resolve({ kind: "sessions", sessions: [sB, sA, sC] });
    }
    if (req.method === "subscribe_host") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-resync-queued",
        state_seq: 5,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: sB, updated_at: 5, last_event_seq: 10 },
          { session: sA, updated_at: 5, last_event_seq: 10 },
          { session: sC, updated_at: 5, last_event_seq: 10 },
        ],
      });
    }
    if (req.method === "sync_session_states") {
      compRequests.push({
        state: req.after_state_seq,
        runtime: req.after_runtime_seq ?? 0,
      });
      if (compRequests.length === 1) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveComp1 = resolve;
        });
      }
      if (compRequests.length === 2) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveComp2 = resolve;
        });
      }
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-resync-queued",
        state_seq: 8,
        runtime_seq: 1,
        reset: false,
        patches: [],
        upserts: [],
      });
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "resync-session-b",
    "resync-session-a",
    "resync-session-c",
  ]);

  // 1. Start in-flight compensation #1 from (5, 1).
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(compRequests).toEqual([{ state: 5, runtime: 1 }]);

  // 2. Dropped push for A (archived) and C (completed) emits host-level
  //    session_resync_required while comp #1 is in flight, immediately followed
  //    by a normal push (7, 1) for session B advancing host watermark.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-resync-queued",
          event: {
            kind: "session_resync_required",
            session_id: "",
          },
        },
      }),
    );
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-resync-queued",
          event: {
            kind: "session_states",
            server_id: "srv-resync-queued",
            state_seq: 7,
            runtime_seq: 1,
            reset: false,
            patches: [
              {
                id: "resync-session-b",
                project_id: "p",
                status: "completed",
                unread: true,
                archived: false,
                updated_at: 7,
                last_event_seq: 20,
                agent_session_open: true,
                agent_session_busy: false,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
  });

  // 3. Comp #1 finishes at (5, 1) -> queued follow-up MUST request incremental (5, 1)
  //    so the server returns archived rows too (not a reset baseline that omits them).
  await act(async () => {
    resolveComp1?.({
      kind: "session_states",
      server_id: "srv-resync-queued",
      state_seq: 5,
      runtime_seq: 1,
      reset: false,
      patches: [],
      upserts: [],
    });
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });
  expect(compRequests).toEqual([
    { state: 5, runtime: 1 },
    { state: 5, runtime: 1 },
  ]);

  // 4. Even if session B advances further to (8, 1) before comp #2 lands at (7, 1),
  //    per-session filtering MUST archive A and complete C while keeping B at (8, 1).
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-resync-queued",
          event: {
            kind: "session_states",
            server_id: "srv-resync-queued",
            state_seq: 8,
            runtime_seq: 1,
            reset: false,
            patches: [
              {
                id: "resync-session-b",
                project_id: "p",
                status: "failed",
                unread: true,
                archived: false,
                updated_at: 8,
                last_event_seq: 25,
                agent_session_open: false,
                agent_session_busy: false,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
  });
  await act(async () => {
    resolveComp2?.({
      kind: "session_states",
      server_id: "srv-resync-queued",
      state_seq: 7,
      runtime_seq: 1,
      reset: false,
      patches: [
        {
          id: "resync-session-a",
          project_id: "p",
          status: "completed",
          unread: false,
          archived: true,
          updated_at: 6,
          last_event_seq: 12,
          agent_session_open: false,
          agent_session_busy: false,
        },
        {
          id: "resync-session-c",
          project_id: "p",
          status: "completed",
          unread: true,
          archived: false,
          updated_at: 6,
          last_event_seq: 15,
          agent_session_open: true,
          agent_session_busy: false,
        },
        {
          id: "resync-session-b",
          project_id: "p",
          status: "completed",
          unread: true,
          archived: false,
          updated_at: 7,
          last_event_seq: 20,
          agent_session_open: true,
          agent_session_busy: false,
        },
      ],
      upserts: [],
    });
  });

  expect(
    hook.result.current.sessions.find((s) => s.id === "resync-session-a"),
  ).toBeUndefined();
  const finalC = hook.result.current.sessions.find(
    (s) => s.id === "resync-session-c",
  );
  const finalB = hook.result.current.sessions.find(
    (s) => s.id === "resync-session-b",
  );
  expect(finalC?.status).toBe("completed");
  expect(finalC?.unread).toBe(true);
  expect(finalB?.status).toBe("failed");
  expect(finalB?.unread).toBe(true);
});

it("prunes archived sessions when host compensation receives a reset snapshot or stale reset race", async () => {
  const sB: Session = {
    ...session(),
    id: "reset-live-b",
    project_id: "p",
    title: "Live B",
    status: "running",
    unread: false,
    agent_session_open: true,
    agent_session_busy: true,
  };
  const sA: Session = {
    ...session(),
    id: "reset-archived-a",
    project_id: "p",
    title: "Archived A",
    status: "completed",
    unread: false,
  };
  let serverSessions: Session[] = [sB, sA];
  let resolveStaleReset: ((v: ProtocolResponse) => void) | undefined;
  let compCount = 0;
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: 1,
    server_id: "srv-reset-prune",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "ok",
      },
    ],
    history_window: true,
    incremental_sync: true,
    multiplexed_rpc: true,
    long_poll: true,
    event_stream: true,
  });
  mocks.request.mockImplementation((host, req) => {
    if (req.method === "projects") {
      return Promise.resolve({
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      });
    }
    if (req.method === "sessions") {
      return Promise.resolve({ kind: "sessions", sessions: serverSessions });
    }
    if (req.method === "subscribe_host") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-reset-prune",
        state_seq: 3,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: sB, updated_at: 3, last_event_seq: 5 },
          { session: sA, updated_at: 3, last_event_seq: 5 },
        ],
      });
    }
    if (req.method === "sync_session_states") {
      compCount += 1;
      if (compCount === 1) {
        // Complete baseline reset (< 200 rows) omits archived sA -> pruned immediately.
        return Promise.resolve({
          kind: "session_states",
          server_id: "srv-reset-prune",
          state_seq: 5,
          runtime_seq: 1,
          reset: true,
          patches: [],
          upserts: [
            {
              session: {
                ...sB,
                status: "completed",
                unread: true,
                agent_session_busy: false,
              },
              updated_at: 5,
              last_event_seq: 10,
            },
          ],
        });
      }
      return new Promise<ProtocolResponse>((resolve) => {
        resolveStaleReset = resolve;
      });
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "reset-live-b",
    "reset-archived-a",
  ]);

  // 1. Fresh reset snapshot (< 200 rows) omits archived A -> A disappears immediately.
  serverSessions = [
    { ...sB, status: "completed", unread: true, agent_session_busy: false },
  ];
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "reset-live-b",
  ]);
  expect(hook.result.current.sessions[0]?.status).toBe("completed");

  // 2. Add session D via push (6, 1), start comp #2, push B failure at (8, 1), then
  //    resolve comp #2 as a stale reset (7, 1) omitting D -> reconcile prunes D
  //    without reverting B's newer (8, 1) failed status.
  const sD: Session = {
    ...session(),
    id: "reset-archived-d",
    project_id: "p",
    title: "Archived D",
    status: "completed",
    unread: false,
  };
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-reset-prune",
          event: {
            kind: "session_states",
            server_id: "srv-reset-prune",
            state_seq: 6,
            runtime_seq: 1,
            reset: false,
            patches: [],
            upserts: [{ session: sD, updated_at: 6, last_event_seq: 12 }],
          },
        },
      }),
    );
  });
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "reset-archived-d",
    "reset-live-b",
  ]);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-reset-prune",
          event: {
            kind: "session_states",
            server_id: "srv-reset-prune",
            state_seq: 8,
            runtime_seq: 1,
            reset: false,
            patches: [
              {
                id: "reset-live-b",
                project_id: "p",
                status: "failed",
                unread: true,
                archived: false,
                updated_at: 8,
                last_event_seq: 20,
                agent_session_open: false,
                agent_session_busy: false,
              },
            ],
            upserts: [],
          },
        },
      }),
    );
  });
  serverSessions = [
    {
      ...sB,
      status: "failed",
      unread: true,
      agent_session_open: false,
      agent_session_busy: false,
    },
  ];
  await act(async () => {
    resolveStaleReset?.({
      kind: "session_states",
      server_id: "srv-reset-prune",
      state_seq: 7,
      runtime_seq: 1,
      reset: true,
      patches: [],
      upserts: [
        {
          session: {
            ...sB,
            status: "completed",
            unread: true,
            agent_session_busy: false,
          },
          updated_at: 7,
          last_event_seq: 15,
        },
      ],
    });
  });
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "reset-live-b",
  ]);
  expect(hook.result.current.sessions[0]?.status).toBe("failed");
});

it("does not resurrect an archived session when a stale current-project sessions RPC resolves late", async () => {
  vi.useFakeTimers();
  const base = mocks.request.getMockImplementation()!;
  let resolveStaleSessions: ((r: ProtocolResponse) => void) | undefined;
  let sessionsCalls = 0;

  const sA: Session = {
    id: "stale-list-a",
    project_id: "p",
    title: "Session A",
    agent: "claude",
    native_id: null,
    model: null,
    effort: null,
    permission_mode: null,
    status: "completed",
    created_at: 1,
    custom_title: false,
    title_requested: false,
    pinned_at: null,
    unread: false,
    archived: false,
    agent_session_open: false,
    agent_session_busy: false,
  };
  const sB: Session = {
    ...sA,
    id: "stale-list-b",
    title: "Session B",
    created_at: 2,
  };

  mocks.connect.mockResolvedValue({
    kind: "hello",
    version: "0.1.0",
    server_id: "srv-stale-list",
    incremental_sync: true,
    event_stream: true,
    agents: [],
  });
  mocks.request.mockImplementation((host, req) => {
    if (req.method === "projects") {
      return Promise.resolve({
        kind: "projects",
        projects: [{ id: "p", name: "P", path: "/p" }],
      });
    }
    if (req.method === "sessions") {
      sessionsCalls += 1;
      if (sessionsCalls === 1) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveStaleSessions = resolve;
        });
      }
      return Promise.resolve({ kind: "sessions", sessions: [sB] });
    }
    if (req.method === "subscribe_host") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-stale-list",
        state_seq: 3,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [
          { session: sA, updated_at: 3, last_event_seq: 10 },
          { session: sB, updated_at: 3, last_event_seq: 10 },
        ],
      });
    }
    if (req.method === "sync_session_states") {
      return Promise.resolve({
        kind: "session_states",
        server_id: "srv-stale-list",
        state_seq: 4,
        runtime_seq: 1,
        reset: false,
        patches: [],
        upserts: [],
      });
    }
    return base(host, req);
  });

  const hook = renderHook(useWorkbench);
  await act(async () => {});
  expect(sessionsCalls).toBe(1);
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "stale-list-a",
    "stale-list-b",
  ]);

  // 1. Archive delta for session A arrives while the initial `sessions` RPC is still in flight.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-stale-list",
          event: {
            kind: "session_states",
            server_id: "srv-stale-list",
            state_seq: 4,
            runtime_seq: 1,
            reset: false,
            patches: [],
            upserts: [
              {
                session: { ...sA, archived: true },
                updated_at: 4,
                last_event_seq: 10,
              },
            ],
          },
        },
      }),
    );
  });
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "stale-list-b",
  ]);

  // 2. The stale `sessions` response containing unarchived A finally resolves.
  //    It must NOT resurrect A, and subsequent compensation syncs keep A absent.
  await act(async () => {
    resolveStaleSessions?.({ kind: "sessions", sessions: [sA, sB] });
  });
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "stale-list-b",
  ]);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(60_000);
  });
  expect(hook.result.current.sessions.map((s) => s.id)).toEqual([
    "stale-list-b",
  ]);
});

it("clears restoring state when navigating away during process restart and returning after turn completion", async () => {
  unread = false;
  const liveRows = new Map<string, Session>([
    [
      "s",
      { ...session(), id: "s", status: "completed", agent_session_open: false },
    ],
    [
      "t",
      { ...session(), id: "t", status: "completed", agent_session_open: true },
    ],
  ]);
  const pendingOpens = new Map<string, () => void>();
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions") {
      return { kind: "sessions", sessions: Array.from(liveRows.values()) };
    }
    if (r.method === "poll" || r.method === "poll_sync") {
      return {
        kind: "events",
        session: liveRows.get(r.session_id)!,
        events: [],
        has_more: false,
      };
    }
    if (r.method === "open_agent_session") {
      if (liveRows.get(r.session_id)?.agent_session_open) {
        return { kind: "ok" };
      }
      return new Promise((resolve) => {
        pendingOpens.set(r.session_id, () => {
          const cur = liveRows.get(r.session_id)!;
          liveRows.set(r.session_id, { ...cur, agent_session_open: true });
          resolve({ kind: "ok" });
        });
      });
    }
    return base(host, r);
  });

  const { result } = renderHook(useWorkbench);
  const stateOf = (id: string) => {
    const row =
      result.current.sessions.find((s) => s.id === id) ?? liveRows.get(id)!;
    return result.current.agentSessionState({ ...row, hostId: "local" });
  };
  await act(async () => {});

  // 1. First open of "s" records openedEvidence for the current connection.
  await act(async () =>
    result.current.openSession({ ...liveRows.get("s")!, hostId: "local" }),
  );
  expect(stateOf("s")).toBe("opening");
  await act(async () => pendingOpens.get("s")!());
  expect(stateOf("s")).toBe("open");

  // 2. Switch to "t" while "s" restarts its native process for a reconfigured turn.
  await act(async () =>
    result.current.openSession({ ...liveRows.get("t")!, hostId: "local" }),
  );
  liveRows.set("s", {
    ...liveRows.get("s")!,
    status: "running",
    agent_session_open: false,
  });

  // 3. Re-select "s" while its new native process is still initializing -> "restoring"
  //    (even before the background project list refresh has updated cached `sessions`).
  pendingOpens.delete("s");
  await act(async () =>
    result.current.openSession({ ...liveRows.get("s")!, hostId: "local" }),
  );
  expect(stateOf("s")).toBe("restoring");
  expect(pendingOpens.has("s")).toBe(true);

  // 4. Navigate away to "t" before open_agent_session("s") finishes:
  //    "s" must immediately clear its foreground "restoring" transition so the
  //    sidebar never stays stuck showing recovery dots after the turn completes.
  await act(async () =>
    result.current.openSession({ ...liveRows.get("t")!, hostId: "local" }),
  );
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  expect(stateOf("s")).toBe("closed");

  // 5. On the server, "s"'s native process finishes init and its turn completes.
  liveRows.set("s", {
    ...liveRows.get("s")!,
    status: "completed",
    agent_session_open: true,
  });
  await act(async () => pendingOpens.get("s")!());
  expect(stateOf("s")).toBe("open");
  expect(result.current.sessions.find((s) => s.id === "s")?.status).toBe(
    "completed",
  );

  // 6. Returning to "s" must remain "open" (never wedged on "restoring") without
  //    sending an extra open_agent_session RPC.
  const openCountBeforeReturn = mocks.request.mock.calls.filter(
    ([, r]) => r.method === "open_agent_session" && r.session_id === "s",
  ).length;
  await act(async () =>
    result.current.openSession({
      ...result.current.sessions.find((s) => s.id === "s")!,
      hostId: "local",
    }),
  );
  expect(stateOf("s")).toBe("open");
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "open_agent_session" && r.session_id === "s",
    ),
  ).toHaveLength(openCountBeforeReturn);
});

it("deduplicates in-flight recovery across tab switches and reconciles background host reconnects", async () => {
  unread = false;
  mocks.loadHosts.mockResolvedValue([
    { id: "local", name: "Local" },
    { id: "remote", name: "Devbox", ssh: "devbox" },
  ]);
  const opened = new Set<string>(["local:s", "local:t", "remote:r"]);
  const rowsFor = (host: string): Session[] =>
    host === "remote"
      ? [
          {
            ...session(),
            id: "r",
            agent_session_open: opened.has("remote:r"),
          },
        ]
      : ["s", "t"].map((id) => ({
          ...session(),
          id,
          agent_session_open: opened.has(`local:${id}`),
        }));
  const finishOpen = new Map<string, () => void>();
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions") {
      return { kind: "sessions", sessions: rowsFor(host) };
    }
    if (r.method === "poll" || r.method === "poll_sync") {
      return {
        kind: "events",
        session: rowsFor(host).find((s) => s.id === r.session_id)!,
        events: [],
        has_more: false,
      };
    }
    if (r.method === "open_agent_session") {
      const key = `${host}:${r.session_id}`;
      return new Promise((resolve) => {
        finishOpen.set(key, () => {
          opened.add(key);
          resolve({ kind: "ok" });
        });
      });
    }
    return base(host, r);
  });

  const { result } = renderHook(useWorkbench);
  await act(async () => {});

  // Open remote "r" first, then switch to local "s".
  await act(async () =>
    result.current.openSession({ ...rowsFor("remote")[0], hostId: "remote" }),
  );
  await act(async () => finishOpen.get("remote:r")!());
  expect(
    result.current.agentSessionState({
      ...rowsFor("remote")[0],
      hostId: "remote",
    }),
  ).toBe("open");

  await act(async () =>
    result.current.openSession({ ...rowsFor("local")[0], hostId: "local" }),
  );
  await act(async () => finishOpen.get("local:s")!());

  // Disconnect both local and background remote, then let auto-recovery reconnect both.
  opened.delete("local:s");
  opened.delete("remote:r");
  finishOpen.clear();
  act(() => {
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("local", "local lost"),
      }),
    );
    window.dispatchEvent(
      new CustomEvent(HOST_DISCONNECTED_EVENT, {
        detail: new HostConnectionError("remote", "remote lost"),
      }),
    );
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5000);
  });
  expect(
    result.current.agentSessionState({
      ...rowsFor("local")[0],
      hostId: "local",
    }),
  ).toBe("restoring");

  // Rapidly switch local "s" -> "t" -> "s" while "s" recovery is still in flight.
  const sOpensDuringRecovery = () =>
    mocks.request.mock.calls.filter(
      ([h, r]) =>
        h === "local" &&
        r.method === "open_agent_session" &&
        r.session_id === "s",
    ).length;
  const countBeforeSwitch = sOpensDuringRecovery();
  await act(async () =>
    result.current.openSession({ ...rowsFor("local")[1], hostId: "local" }),
  );
  expect(
    result.current.agentSessionTransitions[JSON.stringify(["local", "s"])],
  ).toBeUndefined();
  await act(async () =>
    result.current.openSession({ ...rowsFor("local")[0], hostId: "local" }),
  );
  expect(sOpensDuringRecovery()).toBe(countBeforeSwitch);
  expect(
    result.current.agentSessionState({
      ...rowsFor("local")[0],
      hostId: "local",
    }),
  ).toBe("restoring");
  await act(async () => finishOpen.get("local:s")!());
  expect(
    result.current.agentSessionState({
      ...rowsFor("local")[0],
      hostId: "local",
    }),
  ).toBe("open");

  // Now select remote "r" (which reconnected while non-selected): must immediately
  // enter restoring and complete cleanly without getting blocked by lostHosts.
  await act(async () =>
    result.current.openSession({ ...rowsFor("remote")[0], hostId: "remote" }),
  );
  expect(
    result.current.agentSessionState({
      ...rowsFor("remote")[0],
      hostId: "remote",
    }),
  ).toBe("restoring");
  await act(async () => finishOpen.get("remote:r")!());
  expect(
    result.current.agentSessionState({
      ...rowsFor("remote")[0],
      hostId: "remote",
    }),
  ).toBe("open");
});

it("restores live host version fence when saveSshHost fails before replacing transport", async () => {
  const remote = {
    id: "remote",
    name: "Remote",
    ssh: "fixture-host",
    server_path: null,
  };
  mocks.loadHosts.mockResolvedValue([{ id: "local", name: "Local" }, remote]);
  const hook = renderHook(useWorkbench);
  await act(async () => {});

  const connectBase = mocks.connect.getMockImplementation()!;
  mocks.connect.mockImplementationOnce(async () => {
    throw new Error("SSH handshake rejected");
  });
  await act(async () => {
    await expect(
      hook.result.current.saveSshHost({ ...remote, port: 2222 }),
    ).rejects.toThrow("SSH handshake rejected");
  });
  mocks.connect.mockImplementation(connectBase);

  // The existing live remote connection was never replaced and must remain usable
  // for opening and polling conversations without getting stuck in opening/restoring.
  await act(async () =>
    hook.result.current.openSession({ ...session(), hostId: "remote" }),
  );
  expect(
    hook.result.current.agentSessionState({ ...session(), hostId: "remote" }),
  ).toBe("open");
  expect(
    hook.result.current.agentSessionTransitions[
      JSON.stringify(["remote", "s"])
    ],
  ).toBeUndefined();
});

it("keeps the selected conversation usable when an SSH edit rejects after an in-flight open succeeds", async () => {
  unread = false;
  const ssh = {
    id: "remote",
    name: "Remote",
    ssh: "fixture-host",
    server_path: null,
  };
  mocks.loadHosts.mockResolvedValue([{ id: "local", name: "Local" }, ssh]);
  let nativeOpen = false;
  let finishOpen!: () => void;
  let rejectHandshake!: (error: Error) => void;
  const row = (): Session => ({ ...session(), agent_session_open: nativeOpen });
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (host === "remote") {
      if (r.method === "sessions")
        return { kind: "sessions", sessions: [row()] };
      if (r.method === "poll")
        return { kind: "events", session: row(), events: [], has_more: false };
      if (r.method === "open_agent_session") {
        if (nativeOpen) return { kind: "ok" };
        return new Promise((resolve) => {
          finishOpen = () => {
            nativeOpen = true;
            resolve({ kind: "ok" });
          };
        });
      }
    }
    return base(host, r);
  });
  const view = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    view.result.current.openSession({ ...row(), hostId: "remote" }),
  );
  const readState = () =>
    view.result.current.agentSessionState({
      ...view.result.current.sessions.find((s) => s.id === "s")!,
      hostId: "remote",
    });
  expect(readState()).toBe("opening");
  mocks.connect.mockImplementationOnce(
    () =>
      new Promise((_, reject) => {
        rejectHandshake = reject;
      }),
  );
  let failedEdit!: Promise<unknown>;
  await act(async () => {
    failedEdit = view.result.current
      .saveSshHost({ ...ssh, port: 2222 })
      .catch((e) => e);
  });
  await act(async () => finishOpen());
  await act(async () => {
    rejectHandshake(new Error("SSH handshake rejected"));
    await failedEdit;
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(view.result.current.isHostConnected("remote")).toBe(true);
  expect(
    view.result.current.sessions.find((s) => s.id === "s")?.agent_session_open,
  ).toBe(true);
  expect(readState()).toBe("open");
});

it("retains a newer background completion when the open verification poll returns late", async () => {
  unread = false;
  const a: Session = {
    ...session(),
    status: "running",
    agent_session_busy: true,
  };
  const b: Session = { ...session(), id: "t" };
  let currentA = a;
  let finishOldPoll!: () => void;
  const frame = (stateSeq: number, rows: Session[], reset: boolean) => ({
    kind: "session_states" as const,
    server_id: "srv",
    state_seq: stateSeq,
    runtime_seq: stateSeq,
    reset,
    patches: [],
    upserts: rows.map((item) => ({
      session: item,
      last_event_seq: stateSeq,
      updated_at: stateSeq,
    })),
  });
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "srv",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "fixture",
        provider_protocols: ["anthropic_messages"],
      },
    ],
    event_stream: true,
    multiplexed_rpc: true,
    incremental_sync: true,
  });
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [currentA, b] };
    if (r.method === "subscribe_host") return frame(1, [currentA, b], true);
    if (r.method === "sync_session_states") return frame(2, [], false);
    if (r.method === "set_focus_session") return { kind: "ok" };
    if (r.method === "poll" || r.method === "poll_sync") {
      const events = {
        kind: "events" as const,
        session: r.session_id === "s" ? currentA : b,
        events: [],
        has_more: false,
      };
      if (
        r.method === "poll" &&
        r.after === Number.MAX_SAFE_INTEGER &&
        r.session_id === "s"
      ) {
        return new Promise((resolve) => {
          finishOldPoll = () => resolve(events);
        });
      }
      return events;
    }
    return base(host, r);
  });
  const view = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    view.result.current.openSession({ ...a, hostId: "local" }),
  );
  expect(finishOldPoll).toBeTypeOf("function");
  await act(async () =>
    view.result.current.openSession({ ...b, hostId: "local" }),
  );
  currentA = {
    ...a,
    status: "completed",
    agent_session_busy: false,
    unread: true,
  };
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv",
          event: frame(2, [currentA], false),
        },
      }),
    );
  });
  const readA = () => view.result.current.sessions.find((s) => s.id === "s");
  expect(readA()?.status).toBe("completed");
  await act(async () => finishOldPoll());
  expect(view.result.current.sessionId).toBe("t");
  expect(readA()).toMatchObject({
    status: "completed",
    agent_session_busy: false,
    unread: true,
  });
});

it("does not revert a completed foreground conversation back to running when open verification or side-chat refresh resolves late", async () => {
  unread = false;
  focused = true;
  const initial: Session = {
    ...session(),
    status: "running",
    agent_session_open: false,
    agent_session_busy: true,
    side_chat_status: "running",
  };
  let current = initial;
  let finishOpenVerifyPoll!: () => void;
  let finishSideParentRead!: () => void;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "srv-fg-late",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "fixture",
        provider_protocols: ["anthropic_messages"],
      },
    ],
    event_stream: true,
    multiplexed_rpc: true,
    incremental_sync: true,
    history_window: true,
  });
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [current] };
    if (r.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-fg-late",
        state_seq: 1,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [{ session: current, last_event_seq: 10, updated_at: 1 }],
      };
    }
    if (r.method === "set_focus_session") return { kind: "ok" };
    if (r.method === "history") {
      return {
        kind: "history",
        session: current,
        events: [
          {
            seq: 10,
            at: 10,
            session_id: "s",
            event: { kind: "user", text: "Check status", request_id: "req-1" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (r.method === "poll" && r.after === Number.MAX_SAFE_INTEGER) {
      const staleOpenSnapshot = {
        ...initial,
        agent_session_open: true,
      };
      return new Promise((resolve) => {
        finishOpenVerifyPoll = () =>
          resolve({
            kind: "events",
            session: staleOpenSnapshot,
            events: [],
            has_more: false,
          });
      });
    }
    if (r.method === "session" && r.session_id === "s") {
      const staleSideSnapshot = {
        ...initial,
        agent_session_open: true,
        side_chat_status: "completed" as const,
      };
      return new Promise((resolve) => {
        finishSideParentRead = () =>
          resolve({ kind: "session", session: staleSideSnapshot });
      });
    }
    return base(host, r);
  });

  const view = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    view.result.current.openSession({ ...initial, hostId: "local" }),
  );
  expect(finishOpenVerifyPoll).toBeTypeOf("function");
  act(() => {
    view.result.current.notifySideChatStatus("local", "p", "s", "completed");
  });
  expect(finishSideParentRead).toBeTypeOf("function");

  // Foreground turn finishes via pushed SessionEvents before either slow Read RPC returns.
  current = {
    ...initial,
    status: "completed",
    agent_session_open: false,
    agent_session_busy: false,
    unread: false,
  };
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-fg-late",
          event: {
            kind: "session_events",
            session_id: "s",
            session: current,
            events: [
              {
                seq: 11,
                at: 11,
                session_id: "s",
                event: { kind: "state", status: "completed", message: null },
              },
            ],
            has_more: false,
            composer_prediction: null,
          },
        },
      }),
    );
  });
  expect(view.result.current.session?.status).toBe("completed");

  // Neither late point read may revert status/busy back to running, while still
  // merging verified `agent_session_open` and settled `side_chat_status`.
  await act(async () => finishOpenVerifyPoll());
  expect(view.result.current.session).toMatchObject({
    status: "completed",
    agent_session_open: true,
    agent_session_busy: false,
  });
  expect(
    view.result.current.agentSessionState({
      ...view.result.current.session!,
      hostId: "local",
    }),
  ).toBe("open");

  await act(async () => finishSideParentRead());
  expect(view.result.current.session).toMatchObject({
    status: "completed",
    agent_session_open: true,
    agent_session_busy: false,
    side_chat_status: "completed",
  });
});

it("does not revert a completed foreground conversation back to running when an in-flight compensation poll_sync resolves after SessionStates", async () => {
  unread = false;
  const runningRow: Session = {
    ...session(),
    status: "running",
    agent_session_busy: true,
  };
  let current = runningRow;
  let resolveStalePollSync!: (value: ProtocolResponse) => void;
  let pollSyncCalls = 0;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "srv-comp-poll",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "fixture",
        provider_protocols: ["anthropic_messages"],
      },
    ],
    event_stream: true,
    multiplexed_rpc: true,
    incremental_sync: true,
    history_window: true,
  });
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [current] };
    if (r.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-comp-poll",
        state_seq: 1,
        runtime_seq: 1,
        reset: true,
        patches: [],
        upserts: [{ session: current, last_event_seq: 10, updated_at: 1 }],
      };
    }
    if (r.method === "set_focus_session") return { kind: "ok" };
    if (r.method === "history") {
      return {
        kind: "history",
        session: current,
        events: [
          {
            seq: 10,
            at: 10,
            session_id: "s",
            event: { kind: "user", text: "Run task", request_id: "req-comp" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (r.method === "poll_sync") {
      pollSyncCalls += 1;
      if (pollSyncCalls === 1) {
        return new Promise<ProtocolResponse>((resolve) => {
          resolveStalePollSync = resolve;
        });
      }
      return {
        kind: "events",
        session: current,
        events: [
          {
            seq: 11,
            at: 11,
            session_id: "s",
            event: { kind: "text", text: "Done." },
          },
          {
            seq: 12,
            at: 12,
            session_id: "s",
            event: { kind: "state", status: "completed", message: null },
          },
        ],
        has_more: false,
        composer_prediction: null,
      };
    }
    return base(host, r);
  });

  const view = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    view.result.current.openSession({ ...runningRow, hostId: "local" }),
  );

  // Trigger the 10s active compensation `poll_sync`, which hangs in flight on the Read lane.
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10_000);
  });
  expect(pollSyncCalls).toBe(1);
  expect(resolveStalePollSync).toBeTypeOf("function");

  // Turn completes on the server; SessionStates arrives first on the Sync stream.
  current = {
    ...runningRow,
    status: "completed",
    agent_session_busy: false,
    unread: true,
  };
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_STREAM_EVENT, {
        detail: {
          host_id: "local",
          server_id: "srv-comp-poll",
          event: {
            kind: "session_states",
            server_id: "srv-comp-poll",
            state_seq: 2,
            runtime_seq: 2,
            reset: false,
            patches: [],
            upserts: [{ session: current, last_event_seq: 12, updated_at: 2 }],
          },
        },
      }),
    );
  });
  expect(view.result.current.session?.status).toBe("completed");

  // Resolve the stale pre-completion poll_sync (`status: "running"`, no new events).
  // It must NOT revert `session.status` back to "running", and must immediately catch up to seq 12.
  await act(async () => {
    resolveStalePollSync({
      kind: "events",
      session: runningRow,
      events: [],
      has_more: false,
    });
  });
  expect(view.result.current.session).toMatchObject({
    status: "completed",
    agent_session_busy: false,
  });
  expect(pollSyncCalls).toBe(2);
  expect(view.result.current.events.map((e) => e.seq)).toEqual([10, 11, 12]);
});

it("preserves foreground unread dot when side chat or background work finishes with its pane hidden and clears when viewed", async () => {
  unread = false;
  focused = true;
  let current: Session = {
    ...session(),
    id: "s-side-bg-unread",
    status: "completed",
    unread: false,
    agent_session_open: true,
    agent_session_busy: false,
    side_chat_status: undefined,
  };
  let stateSeq = 1;
  let runtimeSeq = 1;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "srv-side-bg-unread",
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "fixture",
        provider_protocols: ["anthropic_messages"],
      },
    ],
    event_stream: true,
    multiplexed_rpc: true,
    incremental_sync: true,
    history_window: true,
  });
  const base = mocks.request.getMockImplementation()!;
  mocks.request.mockImplementation(async (host: string, r: Request) => {
    if (r.method === "sessions")
      return { kind: "sessions", sessions: [current] };
    if (r.method === "subscribe_host") {
      return {
        kind: "session_states",
        server_id: "srv-side-bg-unread",
        state_seq: stateSeq,
        runtime_seq: runtimeSeq,
        reset: true,
        patches: [],
        upserts: [{ session: current, last_event_seq: 1, updated_at: 1 }],
      };
    }
    if (r.method === "set_focus_session") return { kind: "ok" };
    if (r.method === "history") {
      return {
        kind: "history",
        session: current,
        events: [
          {
            seq: 1,
            at: 1,
            session_id: "s-side-bg-unread",
            event: { kind: "user", text: "Hello", request_id: "req-1" },
          },
        ],
        has_more: false,
        needs_earlier: false,
        before: null,
        composer_prediction: null,
      };
    }
    if (
      r.method === "mark_session_unread" &&
      r.session_id === "s-side-bg-unread"
    ) {
      current = { ...current, unread: r.unread };
      return { kind: "session", session: current };
    }
    if (r.method === "session" && r.session_id === "s-side-bg-unread") {
      return { kind: "session", session: current };
    }
    return base(host, r);
  });

  const view = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    view.result.current.openSession({ ...current, hostId: "local" }),
  );
  expect(view.result.current.session?.unread).toBe(false);
  expect(view.result.current.workspace.visible).toBe(false);

  const pushSessionUpdate = async (next: Session, events: Event[] = []) => {
    current = next;
    stateSeq += 1;
    runtimeSeq += 1;
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(HOST_STREAM_EVENT, {
          detail: {
            host_id: "local",
            server_id: "srv-side-bg-unread",
            event: {
              kind: "session_states",
              server_id: "srv-side-bg-unread",
              state_seq: stateSeq,
              runtime_seq: runtimeSeq,
              reset: false,
              patches: [],
              upserts: [{ session: current, last_event_seq: 1, updated_at: 2 }],
            },
          },
        }),
      );
      window.dispatchEvent(
        new CustomEvent(HOST_STREAM_EVENT, {
          detail: {
            host_id: "local",
            server_id: "srv-side-bg-unread",
            event: {
              kind: "session_events",
              session_id: "s-side-bg-unread",
              session: current,
              events,
              has_more: false,
              composer_prediction: null,
            },
          },
        }),
      );
    });
  };

  // 1. Side chat runs while workspace is closed, then finishes -> unread stays true until Side Chat tab is opened.
  await pushSessionUpdate({ ...current, side_chat_status: "running" });
  expect(view.result.current.session?.side_chat_status).toBe("running");

  await pushSessionUpdate({
    ...current,
    side_chat_status: undefined,
    unread: true,
  });
  expect(view.result.current.session?.side_chat_status).toBeUndefined();
  expect(view.result.current.session?.unread).toBe(true);
  expect(acknowledgements()).toHaveLength(0);

  // Opening the Side Chat tab immediately acknowledges unread -> false.
  await act(async () => {
    openSideChatTab(view.result.current.workspaceId, "side-1", true);
  });
  expect(acknowledgements()).toHaveLength(1);
  expect(view.result.current.session?.unread).toBe(false);

  // When the Side Chat tab IS already open and visible, finishing another side-chat turn auto-acknowledges immediately.
  await pushSessionUpdate({ ...current, side_chat_status: "running" });
  await pushSessionUpdate({
    ...current,
    side_chat_status: undefined,
    unread: true,
  });
  expect(acknowledgements()).toHaveLength(2);
  expect(view.result.current.session?.unread).toBe(false);

  // 2. Close workspace; background task runs (`agent_session_busy: true`) and finishes -> unread stays true until Subagents pane opens.
  await act(async () => {
    updateWorkspace(view.result.current.workspaceId, { visible: false });
  });
  await pushSessionUpdate({
    ...current,
    agent_session_busy: true,
    unread: false,
  });
  expect(view.result.current.session?.agent_session_busy).toBe(true);

  await pushSessionUpdate({
    ...current,
    agent_session_busy: false,
    unread: true,
  });
  expect(view.result.current.session?.agent_session_busy).toBe(false);
  expect(view.result.current.session?.unread).toBe(true);
  expect(acknowledgements()).toHaveLength(2);

  await act(async () => {
    openSubagents(view.result.current.workspaceId);
  });
  expect(acknowledgements()).toHaveLength(3);
  expect(view.result.current.session?.unread).toBe(false);
});

async function setupUnreadReviewFixture(
  id: string,
  initial: Partial<Session> = {},
) {
  unread = false;
  focused = true;
  let row: Session = {
    ...session(),
    id,
    status: "completed",
    unread: false,
    ...initial,
  };
  let seq = 1;
  let lastEventSeq = 1;
  let hold = false;
  let finishReceipt: (() => void) | undefined;
  let receipts = 0;
  const base = mocks.request.getMockImplementation()!;
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: `fixture-srv-${id}`,
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        available: true,
        detail: "fixture",
        provider_protocols: ["anthropic_messages"],
      },
    ],
    history_window: true,
    event_stream: true,
    multiplexed_rpc: true,
    incremental_sync: true,
  });
  const allEvents: Event[] = [
    {
      seq: 1,
      at: 1,
      session_id: id,
      event: { kind: "user", request_id: "old", text: "previous turn" },
    },
  ];
  const buildState = (
    reset: boolean,
    related: SessionStatePatch[] = [],
  ): Extract<ProtocolResponse, { kind: "session_states" }> => ({
    kind: "session_states",
    server_id: `fixture-srv-${id}`,
    reset,
    state_seq: seq,
    runtime_seq: 1,
    patches: reset
      ? []
      : [
          ...related,
          {
            id: row.id,
            project_id: row.project_id,
            status: row.status,
            unread: row.unread,
            archived: row.archived,
            updated_at: seq,
            last_event_seq: lastEventSeq,
            agent_session_open: row.agent_session_open,
            agent_session_busy: row.agent_session_busy,
            ...(row.side_chat_status
              ? { side_chat_status: row.side_chat_status }
              : {}),
          },
        ],
    upserts: reset
      ? [{ session: { ...row }, last_event_seq: lastEventSeq, updated_at: seq }]
      : [],
  });
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "sessions")
      return { kind: "sessions", sessions: [{ ...row }] };
    if (req.method === "subscribe_host" || req.method === "sync_session_states")
      return buildState(req.method === "subscribe_host");
    if (req.method === "history") {
      return {
        kind: "history",
        session: { ...row },
        events: [...allEvents],
        has_more: false,
        before: null,
        needs_earlier: false,
      };
    }
    if (req.method === "poll" || req.method === "poll_sync") {
      return {
        kind: "events",
        session: { ...row },
        events: allEvents.filter((e) => e.seq > req.after),
        has_more: false,
      };
    }
    if (req.method === "set_focus_session") return { kind: "ok" };
    if (req.method === "session")
      return { kind: "session", session: { ...row } };
    if (req.method === "send" || req.method === "send_queued")
      return { kind: "accepted", duplicate: false };
    if (req.method === "mark_session_unread") {
      receipts++;
      row = { ...row, unread: req.unread };
      const ack = { kind: "session" as const, session: { ...row } };
      if (hold) {
        hold = false;
        return new Promise((resolve) => {
          finishReceipt = () => resolve(ack);
        });
      }
      return ack;
    }
    return base(host, req);
  });
  const hook = renderHook(useWorkbench);
  await act(async () => {});
  await act(async () =>
    hook.result.current.openSession({ ...row, hostId: "local" }),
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
        detail: {
          host_id: "local",
          server_id: `fixture-srv-${id}`,
          event,
        },
      }),
    );
  return {
    hook,
    receipts: () => receipts,
    serverUnread: () => row.unread,
    holdOneReceipt: () => {
      hold = true;
    },
    finishReceipt: async () => {
      expect(finishReceipt).toBeTypeOf("function");
      await act(async () => finishReceipt!());
    },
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
        session_id: id,
        session: { ...row },
        events,
        has_more: false,
        composer_prediction: null,
      };
      await act(async () => {
        emit(buildState(false, related));
        emit(focusFrame);
      });
    },
  };
}

it("acknowledges the main reply when a short foreground turn finishes in one pushed batch", async () => {
  const f = await setupUnreadReviewFixture("s-short-fg");
  const v = f.hook.result;
  expect(v.current.workspace.visible).toBe(false);
  let ok = false;
  await act(async () => {
    ok = await v.current.send("Short request", null, null, null);
  });
  expect(ok).toBe(true);
  expect(v.current.session?.status).toBe("running");
  await f.push(
    { status: "completed", agent_session_busy: false, unread: true },
    [
      {
        seq: 2,
        at: 2,
        session_id: "s-short-fg",
        event: { kind: "user", request_id: "fast", text: "Short request" },
      },
      {
        seq: 3,
        at: 3,
        session_id: "s-short-fg",
        event: { kind: "state", status: "running", message: null },
      },
      {
        seq: 4,
        at: 4,
        session_id: "s-short-fg",
        event: { kind: "text", text: "Done." },
      },
      {
        seq: 5,
        at: 5,
        session_id: "s-short-fg",
        event: { kind: "state", status: "completed", message: null },
      },
    ],
  );
  await act(async () => {
    await vi.advanceTimersByTimeAsync(650);
  });
  expect(v.current.events.map((e) => e.seq)).toContain(5);
  expect(v.current.session?.status).toBe("completed");
  expect(v.current.session?.unread).toBe(false);
  expect(f.receipts()).toBe(1);
});

it("does not acknowledge side B while the user is reading side A", async () => {
  const f = await setupUnreadReviewFixture("s-multi-side");
  const v = f.hook.result;
  await act(async () => {
    openSideChatTab(v.current.workspaceId, "side-B", false);
  });
  await act(async () => {
    openSideChatTab(v.current.workspaceId, "side-A", false);
  });
  expect(v.current.workspace.current).toBe("sideChat:side-A");
  const sideB: SessionStatePatch = {
    id: "side-B",
    parent_session_id: "s-multi-side",
    project_id: "p",
    archived: false,
    updated_at: 2,
    last_event_seq: 2,
    unread: false,
    status: "running",
  };
  await f.push({ side_chat_status: "running", unread: false }, [], [sideB]);
  await f.push(
    { side_chat_status: undefined, unread: true },
    [],
    [
      {
        ...sideB,
        updated_at: 3,
        last_event_seq: 3,
        unread: true,
        status: "completed",
      },
    ],
  );
  expect(v.current.workspace.current).toBe("sideChat:side-A");
  expect(f.receipts()).toBe(0);
  expect(f.serverUnread()).toBe(true);
  expect(v.current.session?.unread).toBe(true);
  await act(async () => {
    openSideChatTab(v.current.workspaceId, "side-B", false);
  });
  expect(f.receipts()).toBe(1);
  expect(f.serverUnread()).toBe(false);
  expect(v.current.session?.unread).toBe(false);
});

it("keeps the new side-chat unread when an older read receipt returns at the same main transcript sequence", async () => {
  const f = await setupUnreadReviewFixture("s-late-ack", {
    status: "running",
    agent_session_busy: true,
  });
  const v = f.hook.result;
  expect(v.current.workspace.visible).toBe(false);
  f.holdOneReceipt();
  await f.push(
    { status: "completed", agent_session_busy: false, unread: true },
    [
      {
        seq: 2,
        at: 2,
        session_id: "s-late-ack",
        event: { kind: "state", status: "completed", message: null },
      },
    ],
  );
  expect(f.receipts()).toBe(1);
  expect(f.serverUnread()).toBe(false);
  await f.push({ unread: false, side_chat_status: "running" });
  await f.push({ side_chat_status: undefined, unread: true });
  expect(v.current.session?.unread).toBe(true);
  await f.finishReceipt();
  expect(f.receipts()).toBe(1);
  expect(f.serverUnread()).toBe(true);
  expect(v.current.session?.unread).toBe(true);
});
