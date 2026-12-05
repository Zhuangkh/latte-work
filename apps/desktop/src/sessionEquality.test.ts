import { describe, expect, it } from "vitest";
import { HistoryCache } from "./historyCache";
import type { Event, Session } from "./protocol";
import {
  replaceSessionIfChanged,
  sameSession,
  sameSessionList,
} from "./sessionEquality";

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "session-1",
    project_id: "project-1",
    title: "Session 1",
    agent: "claude",
    native_id: "native-1",
    model: "sonnet",
    effort: null,
    permission_mode: null,
    status: "completed",
    created_at: 1_700_000_000,
    custom_title: false,
    title_requested: true,
    pinned_at: null,
    unread: false,
    archived: false,
    ...overrides,
  };
}

describe("sessionEquality", () => {
  it("treats structurally identical sessions and omitted undefined projections as equal", () => {
    const a = makeSession({ agent_session_open: false });
    const b = makeSession({
      agent_session_open: false,
      side_chat_status: undefined,
    });
    expect(sameSession(a, b)).toBe(true);
    expect(sameSession(b, a)).toBe(true);
    expect(sameSession(a, makeSession({ agent_session_open: true }))).toBe(
      false,
    );
    expect(sameSession(a, makeSession({ unread: true }))).toBe(false);
  });

  it("preserves list identity when polled sessions have not changed", () => {
    const first = makeSession({ id: "s-1" });
    const second = makeSession({ id: "s-2", status: "ready" });
    const list = [first, second];
    expect(
      sameSessionList(list, [
        makeSession({ id: "s-1" }),
        makeSession({ id: "s-2", status: "ready" }),
      ]),
    ).toBe(true);
    expect(sameSessionList(list, [makeSession({ id: "s-1" })])).toBe(false);
    expect(
      replaceSessionIfChanged(
        list,
        makeSession({ id: "s-2", status: "ready" }),
      ),
    ).toBe(list);
    const updated = replaceSessionIfChanged(
      list,
      makeSession({ id: "s-2", status: "running" }),
    );
    expect(updated).not.toBe(list);
    expect(updated[0]).toBe(first);
    expect(updated[1].status).toBe("running");
  });
});

describe("HistoryCache byte sizing", () => {
  it("matches UTF-16 JSON array size without re-serializing shared event objects and enforces bounds", () => {
    const makeEvent = (seq: number, text: string): Event => ({
      seq,
      session_id: "session-1",
      at: seq,
      event: { kind: "text", text },
    });
    const e1 = makeEvent(1, "alpha".repeat(40));
    const e2 = makeEvent(2, "beta".repeat(40));
    const exactBytes = JSON.stringify([e1, e2]).length * 2;

    const fitting = new HistoryCache(12, exactBytes);
    fitting.set('["local","s1"]', [e1, e2]);
    expect(fitting.get('["local","s1"]')).toEqual([e1, e2]);

    const tooSmall = new HistoryCache(12, exactBytes - 2);
    tooSmall.set('["local","s1"]', [e1, e2]);
    expect(tooSmall.get('["local","s1"]')).toBeUndefined();
  });
});
