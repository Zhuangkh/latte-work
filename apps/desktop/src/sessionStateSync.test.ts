import { describe, expect, it } from "vitest";
import { decodeWireBytes, encodeWireBase64 } from "./binary";
import type { Response, Session } from "./protocol";
import {
  applyStatesToPinnedSessions,
  applyStatesToProjectSessions,
  applyStatesToRecentSessions,
  SESSION_STATES_RESET_LIMIT,
} from "./sessionStateSync";

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "s1",
    project_id: "p1",
    title: "Initial task",
    agent: "codex",
    native_id: null,
    model: null,
    effort: null,
    permission_mode: null,
    status: "running",
    created_at: 1000,
    custom_title: false,
    title_requested: false,
    pinned_at: null,
    unread: false,
    archived: false,
    ...overrides,
  };
}

describe("binary wire helpers", () => {
  it("round-trips Uint8Array through Base64 and falls back to byte arrays", () => {
    const sample = new Uint8Array([0, 1, 2, 128, 254, 255, 65, 66, 67]);
    const b64 = encodeWireBase64(sample);
    expect(decodeWireBytes([], b64)).toEqual(sample);
    expect(decodeWireBytes([10, 20, 30])).toEqual(new Uint8Array([10, 20, 30]));
    expect(() => decodeWireBytes([999])).toThrow();
  });
});

describe("sessionStateSync incremental reducers", () => {
  it("applies lightweight patches and metadata upserts across project, pinned, and recent views", () => {
    const base = makeSession({ id: "s1", status: "running", unread: false });
    const patchFrame: Extract<Response, { kind: "session_states" }> = {
      kind: "session_states",
      server_id: "srv-1",
      state_seq: 12,
      runtime_seq: 1,
      reset: false,
      patches: [
        {
          id: "s1",
          project_id: "p1",
          status: "completed",
          unread: true,
          archived: false,
          pinned_at: 2000,
          updated_at: 2500,
          last_event_seq: 42,
          agent_session_open: true,
          agent_session_busy: false,
        },
      ],
      upserts: [
        {
          session: makeSession({
            id: "s2",
            project_id: "p1",
            title: "Second task",
            status: "ready",
            pinned_at: 3000,
          }),
          updated_at: 3000,
          last_event_seq: 1,
        },
      ],
    };

    const projectUpdated = applyStatesToProjectSessions(
      [base],
      "p1",
      patchFrame,
    );
    expect(projectUpdated.map((s) => s.id)).toEqual(["s2", "s1"]);
    expect(projectUpdated[1].status).toBe("completed");
    expect(projectUpdated[1].unread).toBe(true);
    expect(projectUpdated[1].title).toBe("Initial task");

    const pinnedUpdated = applyStatesToPinnedSessions([base], patchFrame);
    expect(pinnedUpdated.map((s) => s.id)).toEqual(["s2", "s1"]);

    const recentUpdated = applyStatesToRecentSessions(
      [{ session: base, updated_at: 1000 }],
      patchFrame,
    );
    expect(recentUpdated.map((r) => [r.session.id, r.updated_at])).toEqual([
      ["s2", 3000],
      ["s1", 2500],
    ]);
  });

  it("inserts previously unseen pinned and unarchived sessions delivered as upserts", () => {
    const existing = makeSession({ id: "s1", status: "completed" });
    const pinUpsertFrame: Extract<Response, { kind: "session_states" }> = {
      kind: "session_states",
      server_id: "srv-1",
      state_seq: 20,
      runtime_seq: 1,
      reset: false,
      patches: [],
      upserts: [
        {
          session: makeSession({
            id: "s-other-client-pin",
            project_id: "p1",
            title: "Pinned from another client",
            status: "completed",
            pinned_at: 5000,
            archived: false,
          }),
          updated_at: 4000,
          last_event_seq: 5,
        },
      ],
    };

    const pinned = applyStatesToPinnedSessions([], pinUpsertFrame);
    expect(pinned.map((s) => s.id)).toEqual(["s-other-client-pin"]);

    const projectSessions = applyStatesToProjectSessions(
      [existing],
      "p1",
      pinUpsertFrame,
    );
    expect(projectSessions.map((s) => s.id)).toEqual([
      "s-other-client-pin",
      "s1",
    ]);

    const recent = applyStatesToRecentSessions(
      [{ session: existing, updated_at: 1000 }],
      pinUpsertFrame,
    );
    expect(recent.map((r) => r.session.id)).toEqual([
      "s-other-client-pin",
      "s1",
    ]);
  });

  it("prunes absent archived sessions on complete reset snapshots while preserving older sessions when truncated", () => {
    const sA = makeSession({ id: "s-archived-a", status: "completed" });
    const sB = makeSession({ id: "s-live-b", status: "running" });
    const sSel = makeSession({ id: "s-selected", status: "completed" });

    // Complete baseline (< 200 rows): s-archived-a is omitted -> pruned,
    // while currently selected s-selected stays open.
    const completeReset: Extract<Response, { kind: "session_states" }> = {
      kind: "session_states",
      server_id: "srv-1",
      state_seq: 10,
      runtime_seq: 1,
      reset: true,
      patches: [],
      upserts: [{ session: sB, updated_at: 10, last_event_seq: 5 }],
    };
    const afterComplete = applyStatesToProjectSessions(
      [sA, sB, sSel],
      "p1",
      completeReset,
      "s-selected",
    );
    expect(afterComplete.map((s) => s.id)).toEqual(["s-live-b", "s-selected"]);

    // Truncated baseline (>= 200 rows): older unarchived sessions in this project
    // outside the global top-200 window remain preserved until reconciled.
    const truncatedUpserts = Array.from(
      { length: SESSION_STATES_RESET_LIMIT },
      (_, idx) => ({
        session: makeSession({
          id: idx === 0 ? "s-live-b" : `other-${idx}`,
          project_id: idx === 0 ? "p1" : "p-other",
        }),
        updated_at: 1000 - idx,
        last_event_seq: 1,
      }),
    );
    const truncatedReset: Extract<Response, { kind: "session_states" }> = {
      kind: "session_states",
      server_id: "srv-1",
      state_seq: 20,
      runtime_seq: 1,
      reset: true,
      patches: [],
      upserts: truncatedUpserts,
    };
    const afterTruncated = applyStatesToProjectSessions(
      [sA, sB],
      "p1",
      truncatedReset,
    );
    expect(afterTruncated.map((s) => s.id)).toEqual([
      "s-live-b",
      "s-archived-a",
    ]);
  });
});
