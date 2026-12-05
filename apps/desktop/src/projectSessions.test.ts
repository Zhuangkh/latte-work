import { beforeEach, expect, it, vi } from "vitest";
import {
  INACTIVE_SESSION_THRESHOLDS,
  openProjectSessions,
  inactiveProjectSessions,
  needsCloseConfirmation,
  closeProjectSessions,
  supportsInactiveSessions,
} from "./projectSessions";
import type { Session } from "./protocol";
const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({
  request: mocks.request,
  message: String,
  ServerRequestError: class extends Error {
    constructor(
      public readonly code: string,
      message: string,
    ) {
      super(message);
    }
  },
}));
import { ServerRequestError } from "./api";
const session = (id: string, patch = {}) =>
  ({
    id,
    project_id: "p",
    status: "completed",
    agent_session_open: true,
    agent_session_busy: false,
    ...patch,
  }) as Session;
beforeEach(() => vi.clearAllMocks());
it("reads managed actors without enumerating bounded parent history", async () => {
  mocks.request.mockResolvedValue({
    kind: "project_agent_sessions",
    next: null,
    sessions: [session("pinned", { pinned_at: 1 }), session("other")],
  });
  expect((await openProjectSessions("remote", "p")).map((s) => s.id)).toEqual([
    "pinned",
    "other",
  ]);
  expect(mocks.request).toHaveBeenCalledWith("remote", {
    method: "project_agent_sessions",
    project_id: "p",
    after: null,
  });
});
it("does not infer closed state from older servers or task completion", async () => {
  mocks.request.mockResolvedValue({
    kind: "project_agent_sessions",
    next: null,
    sessions: [session("old", { agent_session_open: undefined })],
  });
  await expect(openProjectSessions("remote", "p")).rejects.toThrow(
    "未提供会话状态",
  );
  expect(
    needsCloseConfirmation([
      session("background", { agent_session_busy: true }),
    ]),
  ).toBe(true);
  expect(
    needsCloseConfirmation([session("waiting", { status: "waiting" })]),
  ).toBe(true);
  expect(
    needsCloseConfirmation([
      session("unknown", { agent_session_busy: undefined }),
    ]),
  ).toBe(true);
  expect(needsCloseConfirmation([session("idle")])).toBe(false);
});
it("reports partial failures and retries only failed sessions on their host", async () => {
  const close = vi
    .fn()
    .mockResolvedValueOnce(undefined)
    .mockRejectedValueOnce(new Error("offline"));
  const result = await closeProjectSessions(
    "remote",
    "p",
    [session("a"), session("b")],
    close,
  );
  expect(result.closed).toEqual(["a"]);
  expect(result.failed[0].session.id).toBe("b");
  close.mockResolvedValue(undefined);
  await closeProjectSessions(
    "remote",
    "p",
    result.failed.map((x) => x.session),
    close,
  );
  expect(close.mock.calls).toEqual([
    ["remote", "a"],
    ["remote", "b"],
    ["remote", "b"],
  ]);
});

it("reads all managed pages including processless actors and side chats", async () => {
  mocks.request.mockImplementation(async (_host, action) => {
    return action.after === null
      ? {
          kind: "project_agent_sessions",
          sessions: [session("a-processless", { agent_session_open: false })],
          next: "a-processless",
        }
      : {
          kind: "project_agent_sessions",
          sessions: [
            session("running-side", {
              status: "running",
              agent_session_busy: true,
            }),
          ],
          next: null,
        };
  });
  const sessions = await openProjectSessions("remote", "p");
  expect(sessions.map((s) => s.id)).toEqual(["a-processless", "running-side"]);
  expect(needsCloseConfirmation(sessions)).toBe(true);
  expect(mocks.request).toHaveBeenCalledWith("remote", {
    method: "project_agent_sessions",
    project_id: "p",
    after: "a-processless",
  });
  const close = vi.fn().mockResolvedValue({ kind: "ok" });
  const result = await closeProjectSessions("remote", "p", sessions, close);
  expect(result.closed).toEqual(["a-processless", "running-side"]);
  expect(result.failed).toEqual([]);
});

it("fails incomplete side inventory instead of closing a partial project", async () => {
  mocks.request.mockImplementation(async () => {
    return {
      kind: "project_agent_sessions",
      sessions: [session("side")],
      next: "same",
    };
  });
  await expect(openProjectSessions("remote", "p")).rejects.toThrow(
    "分页未前进",
  );
});

it("requires an updated server rather than claiming a capped history is complete", async () => {
  mocks.request.mockImplementation(async () => {
    throw new ServerRequestError("invalid_request", "unknown method");
  });
  await expect(openProjectSessions("remote", "p")).rejects.toThrow(
    "更新 Server",
  );
  expect(mocks.request).toHaveBeenCalledTimes(1);
});

it("filters inactive sessions across 2h/12h/24h thresholds using server-computed idle_ms while protecting busy sessions and active side-chat families", () => {
  const hour = 60 * 60 * 1000;
  expect(supportsInactiveSessions([session("legacy")])).toBe(false);
  expect(inactiveProjectSessions([session("legacy")], 2 * hour)).toHaveLength(
    0,
  );

  const sessions: Session[] = [
    session("recent-30m", { idle_ms: 30 * 60 * 1000 }),
    session("idle-3h", { idle_ms: 3 * hour }),
    session("idle-15h", { idle_ms: 15 * hour }),
    session("idle-30h", { idle_ms: 30 * hour }),
    session("busy-40h", {
      idle_ms: 40 * hour,
      agent_session_busy: true,
    }),
    session("waiting-40h", {
      idle_ms: 40 * hour,
      status: "waiting",
    }),
    session("parent-old-with-fresh-side", {
      idle_ms: 28 * hour,
    }),
    session("fresh-side", {
      parent_session_id: "parent-old-with-fresh-side",
      idle_ms: 20 * 60 * 1000,
    }),
    session("parent-fresh-with-old-side", {
      idle_ms: 15 * 60 * 1000,
    }),
    session("old-side", {
      parent_session_id: "parent-fresh-with-old-side",
      idle_ms: 14 * hour,
    }),
  ];

  expect(supportsInactiveSessions(sessions)).toBe(true);
  const [t2h, t12h, t24h] = INACTIVE_SESSION_THRESHOLDS;
  expect(inactiveProjectSessions(sessions, t2h.ms).map((s) => s.id)).toEqual([
    "idle-3h",
    "idle-15h",
    "idle-30h",
    "old-side",
  ]);
  expect(inactiveProjectSessions(sessions, t12h.ms).map((s) => s.id)).toEqual([
    "idle-15h",
    "idle-30h",
    "old-side",
  ]);
  expect(inactiveProjectSessions(sessions, t24h.ms).map((s) => s.id)).toEqual([
    "idle-30h",
  ]);
});
