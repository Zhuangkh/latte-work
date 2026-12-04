// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useSubagentTranscript } from "./useSubagentTranscript";
import {
  clearAllSubagentTranscriptCache,
  clearSubagentSessionCache,
  subagentTranscriptCache,
  SubagentTranscriptCache,
} from "./subagentTranscriptCache";
const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({ request: mocks.request, message: String }));
beforeEach(() => {
  mocks.request.mockReset();
  clearAllSubagentTranscriptCache();
});
afterEach(() => {
  cleanup();
  clearAllSubagentTranscriptCache();
  vi.useRealTimers();
});
const reply = (text: string) => ({
  kind: "subagent_history",
  events: [{ seq: 1, session_id: "s", at: 1, event: { kind: "text", text } }],
  incomplete: false,
  has_more: false,
  source_has_more: false,
  source: "stream",
  after: 1,
});
it.each(["child", "host", "connection"])(
  "rejects a delayed response after %s changes",
  async (change) => {
    let resolve!: (value: unknown) => void;
    mocks.request
      .mockImplementationOnce(
        () =>
          new Promise((r) => {
            resolve = r;
          }),
      )
      .mockResolvedValue(reply("fresh"));
    const hook = renderHook(
      ({ host, task, version }) =>
        useSubagentTranscript(host, "s", task, true, false, undefined, version),
      { initialProps: { host: "local", task: "a", version: 0 } },
    );
    hook.rerender({
      host: change === "host" ? "remote" : "local",
      task: change === "child" ? "b" : "a",
      version: change === "connection" ? 1 : 0,
    });
    await act(async () => {});
    await act(async () => resolve(reply("stale")));
    expect(hook.result.current.events[0].event).toEqual({
      kind: "text",
      text: "fresh",
    });
  },
);
it("polls visible running children, retains evidence while hidden and ignores a pending read after close", async () => {
  vi.useFakeTimers();
  mocks.request.mockResolvedValue(reply("first"));
  const hook = renderHook(
    ({ active }) => useSubagentTranscript("local", "s", "a", active, true),
    { initialProps: { active: true } },
  );
  await act(async () => {});
  let resolve!: (value: unknown) => void;
  mocks.request.mockImplementationOnce(
    () =>
      new Promise((r) => {
        resolve = r;
      }),
  );
  await act(async () => {
    await vi.advanceTimersByTimeAsync(2000);
  });
  hook.rerender({ active: false });
  await act(async () => resolve(reply("late")));
  expect(hook.result.current.events[0].event).toEqual({
    kind: "text",
    text: "first",
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10000);
  });
  expect(mocks.request).toHaveBeenCalledTimes(2);
});
it("keeps recorded output on read failure and explains unsupported old servers", async () => {
  mocks.request
    .mockResolvedValueOnce(reply("recorded"))
    .mockRejectedValueOnce(new Error("unknown variant `subagent_history`"));
  const hook = renderHook(
    ({ revision }) =>
      useSubagentTranscript("local", "s", "a", true, false, revision),
    { initialProps: { revision: 0 } },
  );
  await act(async () => {});
  hook.rerender({ revision: 1 });
  await act(async () => {});
  expect(hook.result.current.events).toHaveLength(1);
  expect(hook.result.current.error).toContain("请更新 Server");
});

it("coalesces frequent task revisions without cancelling or overlapping a slow read", async () => {
  let resolve!: (v: unknown) => void;
  mocks.request
    .mockImplementationOnce(
      () =>
        new Promise((r) => {
          resolve = r;
        }),
    )
    .mockResolvedValue(reply("latest"));
  const hook = renderHook(
    ({ revision }) =>
      useSubagentTranscript("local", "s", "a", true, true, revision),
    { initialProps: { revision: 0 } },
  );
  for (let revision = 1; revision <= 5; revision++) hook.rerender({ revision });
  expect(mocks.request).toHaveBeenCalledTimes(1);
  await act(async () => resolve(reply("first read")));
  expect(mocks.request).toHaveBeenCalledTimes(2);
  expect(hook.result.current.events[0].event).toEqual({
    kind: "text",
    text: "latest",
  });
});
it("does a final read when completion arrives during an active read, then stops polling", async () => {
  vi.useFakeTimers();
  let resolve!: (v: unknown) => void;
  mocks.request
    .mockImplementationOnce(
      () =>
        new Promise((r) => {
          resolve = r;
        }),
    )
    .mockResolvedValue(reply("final"));
  const hook = renderHook(
    ({ running }) => useSubagentTranscript("local", "s", "a", true, running),
    { initialProps: { running: true } },
  );
  hook.rerender({ running: false });
  expect(mocks.request).toHaveBeenCalledTimes(1);
  await act(async () => resolve(reply("progress")));
  expect(hook.result.current.events[0].event).toEqual({
    kind: "text",
    text: "final",
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10000);
  });
  expect(mocks.request).toHaveBeenCalledTimes(2);
});
it("retains captured output across a failed reconnect and rejects the old connection's response", async () => {
  mocks.request.mockResolvedValueOnce(reply("saved"));
  const hook = renderHook(
    ({ version }) =>
      useSubagentTranscript("local", "s", "a", true, false, 0, version),
    { initialProps: { version: 0 } },
  );
  await act(async () => {});
  let resolve!: (v: unknown) => void;
  mocks.request.mockImplementationOnce(
    () =>
      new Promise((r) => {
        resolve = r;
      }),
  );
  hook.rerender({ version: 1 });
  mocks.request.mockRejectedValueOnce(new Error("disconnected"));
  hook.rerender({ version: 2 });
  await act(async () => {});
  await act(async () => resolve(reply("stale connection")));
  expect(hook.result.current.events[0].event).toEqual({
    kind: "text",
    text: "saved",
  });
  expect(hook.result.current.error).toContain("disconnected");
});

it("reads every bounded page after completion and keeps the full final prose", async () => {
  const page = (seq: number, text: string, more: boolean) => ({
    kind: "subagent_history",
    source: "native",
    after: seq,
    events: [{ seq, session_id: "s", at: 1, event: { kind: "text", text } }],
    has_more: more,
    source_has_more: false,
    incomplete: false,
  });
  mocks.request
    .mockResolvedValueOnce(page(0, "完整正文前半", true))
    .mockResolvedValueOnce(page(1, "完整正文后半", false));
  const hook = renderHook(() =>
    useSubagentTranscript("local", "s", "a", true, false),
  );
  await act(async () => {});
  expect(mocks.request).toHaveBeenCalledTimes(2);
  expect(mocks.request.mock.calls[1][1]).toMatchObject({
    method: "subagent_history",
    after: 0,
    source: "native",
  });
  expect(
    hook.result.current.events
      .map((e) => (e.event.kind === "text" ? e.event.text : ""))
      .join(""),
  ).toBe("完整正文前半完整正文后半");
  expect(hook.result.current.readingMore).toBe(false);
  expect(hook.result.current.incomplete).toBe(false);
});
it("replaces stream identities with native history and retains pages across a retry", async () => {
  const stream = { ...reply("stream"), source_has_more: true };
  const native = {
    ...reply("native beginning"),
    source: "native",
    source_has_more: true,
  };
  mocks.request
    .mockResolvedValueOnce(stream)
    .mockResolvedValueOnce(native)
    .mockRejectedValueOnce(new Error("disconnected"));
  const hook = renderHook(() =>
    useSubagentTranscript("local", "s", "a", true, false),
  );
  await act(async () => {});
  expect(hook.result.current.events).toHaveLength(1);
  expect(hook.result.current.error).toContain("disconnected");
  mocks.request.mockResolvedValueOnce({
    ...reply("native end"),
    source: "native",
    after: 2,
    events: [
      {
        seq: 2,
        session_id: "s",
        at: 1,
        event: { kind: "text", text: "native end" },
      },
    ],
  });
  await act(async () => hook.result.current.reload());
  expect(hook.result.current.events).toHaveLength(2);
  expect(hook.result.current.error).toBe("");
});
it("rejects a repeated pagination cursor instead of making an infinite request loop", async () => {
  mocks.request.mockResolvedValue({ ...reply("record"), has_more: true });
  const hook = renderHook(() =>
    useSubagentTranscript("local", "s", "a", true, false),
  );
  await act(async () => {});
  expect(mocks.request).toHaveBeenCalledTimes(2);
  expect(hook.result.current.error).toContain("分页未前进");
});

it("serves cached running subagent transcripts immediately on reopen and resumes incrementally until parent session closes", async () => {
  mocks.request.mockResolvedValueOnce({
    kind: "subagent_history",
    events: [
      {
        seq: 1,
        session_id: "s",
        at: 1,
        event: { kind: "text", text: "part-1" },
      },
    ],
    prompt: "Original prompt",
    incomplete: false,
    has_more: false,
    source_has_more: false,
    source: "stream",
    after: 1,
  });
  const first = renderHook(() =>
    useSubagentTranscript("local", "s", "fc-084", true, true, 10, 0, "srv-1"),
  );
  await act(async () => {});
  expect(first.result.current.events).toHaveLength(1);
  expect(first.result.current.prompt).toBe("Original prompt");
  first.unmount();

  let resolveSecond!: (value: unknown) => void;
  mocks.request.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        resolveSecond = resolve;
      }),
  );

  // Reopening the tab renders cached content on frame 0 and queries after: 1 incrementally.
  const reopened = renderHook(() =>
    useSubagentTranscript("local", "s", "fc-084", true, true, 20, 0, "srv-1"),
  );
  expect(reopened.result.current.events).toHaveLength(1);
  expect(reopened.result.current.events[0].event).toEqual({
    kind: "text",
    text: "part-1",
  });
  expect(reopened.result.current.prompt).toBe("Original prompt");
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "subagent_history",
    session_id: "s",
    task_id: "fc-084",
    after: 1,
    source: "stream",
  });

  await act(async () =>
    resolveSecond({
      kind: "subagent_history",
      events: [
        {
          seq: 2,
          session_id: "s",
          at: 2,
          event: { kind: "text", text: "part-2" },
        },
      ],
      prompt: "Original prompt",
      incomplete: false,
      has_more: false,
      source_has_more: false,
      source: "stream",
      after: 2,
    }),
  );
  expect(reopened.result.current.events).toHaveLength(2);
  reopened.unmount();

  // Closing the owning main session clears only that session's subagent cache.
  clearSubagentSessionCache("local", "other-session");
  mocks.request.mockResolvedValueOnce({
    kind: "subagent_history",
    events: [],
    prompt: "Original prompt",
    incomplete: false,
    has_more: false,
    source_has_more: false,
    source: "stream",
    after: 2,
  });
  const stillCached = renderHook(() =>
    useSubagentTranscript("local", "s", "fc-084", true, true, 20, 0, "srv-1"),
  );
  expect(stillCached.result.current.events).toHaveLength(2);
  await act(async () => {});
  stillCached.unmount();

  clearSubagentSessionCache("local", "s");
  mocks.request.mockResolvedValueOnce(reply("reloaded-from-start"));
  const afterParentClose = renderHook(() =>
    useSubagentTranscript("local", "s", "fc-084", true, true, 20, 0, "srv-1"),
  );
  expect(afterParentClose.result.current.events).toHaveLength(0);
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "subagent_history",
    session_id: "s",
    task_id: "fc-084",
    after: null,
    source: null,
  });
  await act(async () => {});
  expect(afterParentClose.result.current.events[0].event).toEqual({
    kind: "text",
    text: "reloaded-from-start",
  });
});

it("reopens settled completed subagent tabs from memory without redundant network reads and invalidates on server restart", async () => {
  mocks.request.mockResolvedValueOnce({
    ...reply("done-summary"),
    prompt: "Check repo",
  });
  const first = renderHook(() =>
    useSubagentTranscript("local", "s", "done-1", true, false, 100, 0, "srv-1"),
  );
  await act(async () => {});
  expect(mocks.request).toHaveBeenCalledTimes(1);
  first.unmount();

  mocks.request.mockClear();
  const second = renderHook(() =>
    useSubagentTranscript("local", "s", "done-1", true, false, 100, 0, "srv-1"),
  );
  expect(second.result.current.events[0].event).toEqual({
    kind: "text",
    text: "done-summary",
  });
  expect(second.result.current.prompt).toBe("Check repo");
  expect(second.result.current.loading).toBe(false);
  await act(async () => {});
  expect(mocks.request).not.toHaveBeenCalled();

  // Daemon restart (serverId change) drops stale cache and refetches from after: null.
  mocks.request.mockResolvedValueOnce(reply("new-server-data"));
  const afterRestart = renderHook(() =>
    useSubagentTranscript("local", "s", "done-1", true, false, 100, 1, "srv-2"),
  );
  await act(async () => {});
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "subagent_history",
    session_id: "s",
    task_id: "done-1",
    after: null,
    source: null,
  });
  expect(afterRestart.result.current.events[0].event).toEqual({
    kind: "text",
    text: "new-server-data",
  });
});

it("bounds SubagentTranscriptCache entries by LRU count and byte budget", () => {
  const cache = new SubagentTranscriptCache(2, 4096);
  const makePage = (text: string) => ({
    events: [
      {
        seq: 1,
        session_id: "s",
        at: 1,
        event: { kind: "text" as const, text },
      },
    ],
    prompt: null,
    incomplete: false,
    has_more: false,
    source_has_more: false,
    source: "stream",
    after: 1,
  });
  cache.applyPage({
    hostId: "local",
    sessionId: "s",
    taskId: "t1",
    connectionVersion: 0,
    response: makePage("one"),
    settledCompleted: true,
  });
  cache.applyPage({
    hostId: "local",
    sessionId: "s",
    taskId: "t2",
    connectionVersion: 0,
    response: makePage("two"),
    settledCompleted: true,
  });
  expect(cache.get("local", "s", "t1")).toBeDefined();
  cache.applyPage({
    hostId: "local",
    sessionId: "s",
    taskId: "t3",
    connectionVersion: 0,
    response: makePage("three"),
    settledCompleted: true,
  });
  expect(cache.get("local", "s", "t2")).toBeUndefined();
  expect(cache.get("local", "s", "t1")).toBeDefined();
  expect(cache.get("local", "s", "t3")).toBeDefined();
});

it("retains an independent pagination cursor across 160 pages exceeding cache budget without resetting after to null", async () => {
  subagentTranscriptCache.setMaxSizeForTests(4096);
  const totalPages = 160;
  const seenCursors: Array<number | null> = [];
  mocks.request.mockImplementation(
    async (_host: string, payload: { after: number | null }) => {
      seenCursors.push(payload.after);
      const nextSeq = (payload.after ?? 0) + 1;
      return {
        kind: "subagent_history",
        source: "native",
        after: nextSeq,
        events: [
          {
            seq: nextSeq,
            session_id: "s",
            at: nextSeq,
            event: {
              kind: "text",
              text: `page-${nextSeq}-${"x".repeat(120)}`,
            },
          },
        ],
        has_more: nextSeq < totalPages,
        source_has_more: false,
        incomplete: false,
      };
    },
  );

  const hook = renderHook(() =>
    useSubagentTranscript(
      "local",
      "s",
      "huge-subagent",
      true,
      false,
      1,
      0,
      "srv-1",
    ),
  );

  for (let i = 0; i < totalPages + 2; i++) {
    await act(async () => {});
    if (
      !hook.result.current.readingMore &&
      hook.result.current.page >= totalPages
    ) {
      break;
    }
  }

  expect(seenCursors).toHaveLength(totalPages);
  expect(seenCursors[0]).toBeNull();
  for (let idx = 1; idx < totalPages; idx++) {
    expect(seenCursors[idx]).toBe(idx);
  }
  expect(hook.result.current.readingMore).toBe(false);
  expect(hook.result.current.truncatedEvents).toBeGreaterThan(0);
  expect(hook.result.current.events.at(-1)?.seq).toBe(totalPages);
});
