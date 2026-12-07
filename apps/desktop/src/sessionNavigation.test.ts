// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import {
  pinnedSessions,
  recentSessions,
  readPinnedCache,
  sessionKey,
  sessionSidebarActivity,
  loadConversation,
  conversationMarkdown,
} from "./sessionNavigation";
import type { Session, Event } from "./protocol";
it("copies a sent queued input once even after its execution starts", () => {
  const rows: Event[] = [
    {
      seq: 1,
      at: 1,
      session_id: "s",
      event: {
        kind: "queued_message_sent",
        request_id: "q",
        text: "follow up",
      },
    },
    {
      seq: 2,
      at: 2,
      session_id: "s",
      event: { kind: "user", request_id: "q", text: "follow up" },
    },
  ];
  expect(conversationMarkdown("title", rows)).toBe(
    "# title\n\n## 用户\n\nfollow up",
  );
});
const session = (id: string, pin: number | null = 1): Session => ({
  id,
  project_id: "p",
  title: id,
  agent: "claude",
  native_id: null,
  model: null,
  effort: null,
  permission_mode: null,
  status: "ready",
  created_at: 1,
  pinned_at: pin,
  custom_title: false,
  title_requested: false,
  archived: false,
  unread: false,
});
const projects = ["local", "remote"].map((hostId) => ({
  hostId,
  id: "p",
  path: "/repo",
  name: "project",
}));
describe("recent conversations", () => {
  it("merges host identities, deduplicates pages and sorts by actual activity", () => {
    const local = { session: session("same", null), updated_at: 3 };
    const remote = { session: session("same", null), updated_at: 5 };
    const rows = recentSessions(
      { local: [local, local], remote: [remote] },
      projects,
      "local",
      [],
      [],
    );
    expect(rows.map((row) => [row.hostId, row.updated_at])).toEqual([
      ["remote", 5],
      ["local", 3],
    ]);
  });
  it("overlays live metadata, omits hidden/archived/pinned rows and keeps activity timestamps", () => {
    const original = session("old", null);
    const cache = {
      local: [
        { session: original, updated_at: 9 },
        {
          session: { ...original, id: "gone", project_id: "removed" },
          updated_at: 10,
        },
      ],
    };
    expect(
      recentSessions(
        cache,
        projects,
        "local",
        [{ ...original, title: "Renamed" }],
        [],
      ),
    ).toMatchObject([{ title: "Renamed", updated_at: 9 }]);
    expect(
      recentSessions(
        cache,
        projects,
        "local",
        [{ ...original, archived: true }],
        [],
      ),
    ).toEqual([]);
    expect(
      recentSessions(
        cache,
        projects,
        "local",
        [],
        [{ ...original, pinned_at: 1, hostId: "local" }],
      ),
    ).toEqual([]);
  });
});
describe("global pinned conversations", () => {
  it("retains host identity for matching session ids and sorts by pin time", () => {
    const result = pinnedSessions(
      { local: [session("same", 2)], remote: [session("same", 3)] },
      projects,
      "local",
      [],
    );
    expect(result.map((s) => s.hostId)).toEqual(["remote", "local"]);
    expect(sessionKey("local", "same")).not.toBe(sessionKey("remote", "same"));
  });
  it("current rename/unpin/archive state overrides stale cached shortcuts without changing project rows", () => {
    const original = session("one");
    expect(
      pinnedSessions({ local: [original] }, projects, "local", [
        { ...original, title: "renamed", unread: true },
      ])[0],
    ).toMatchObject({ title: "renamed", unread: true, project_id: "p" });
    for (const current of [
      { ...original, pinned_at: null },
      { ...original, archived: true },
    ])
      expect(
        pinnedSessions({ local: [original] }, projects, "local", [current]),
      ).toEqual([]);
    expect(original.pinned_at).toBe(1);
    expect(pinnedSessions({ local: [original] }, [], "local", [])).toEqual([]);
  });
});
const event = (seq: number, text: string): Event => ({
  seq,
  session_id: "s",
  at: 1,
  event: { kind: "text", text },
});
describe("conversation copy", () => {
  it("reads through pagination before constructing Markdown", async () => {
    const cursors: number[] = [];
    const result = await loadConversation(async (after) => {
      cursors.push(after);
      return {
        kind: "events",
        session: session("s"),
        events: [event(after + 1, after === 0 ? "first " : "last")],
        has_more: after === 0,
      };
    });
    expect(cursors).toEqual([0, 1]);
    expect(conversationMarkdown("title", result)).toContain("first last");
  });
  it("fails instead of returning partial history for nonadvancing pages", async () => {
    await expect(
      loadConversation(async () => ({
        kind: "events",
        session: session("s"),
        events: [],
        has_more: true,
      })),
    ).rejects.toThrow("分页未前进");
  });
  it("excludes raw tool output while retaining both speakers", () => {
    const result = conversationMarkdown("title", [
      {
        ...event(1, ""),
        event: { kind: "user", text: "hello", request_id: "r" },
      },
      event(2, "answer"),
      {
        ...event(3, ""),
        event: {
          kind: "tool_result",
          id: "tool",
          content: "raw secret",
          is_error: false,
        },
      },
    ]);
    expect(result).toContain("## 用户\n\nhello");
    expect(result).toContain("## 助手\n\nanswer");
    expect(result).not.toContain("raw secret");
  });
});

it("does not restore live Agent session state from the persistent pinned cache", () => {
  localStorage.setItem(
    "latte-work.pinned-sessions.v1",
    JSON.stringify({
      local: [
        {
          ...session("old"),
          agent_session_open: true,
          agent_session_busy: true,
          side_chat_status: "running",
        },
      ],
    }),
  );
  expect(readPinnedCache().local[0].agent_session_open).toBeUndefined();
  expect(readPinnedCache().local[0].agent_session_busy).toBeUndefined();
  expect(readPinnedCache().local[0].side_chat_status).toBeUndefined();
  expect(readPinnedCache().local[0].title).toBe("old");
  localStorage.clear();
});

it("classifies main running vs background tasks and side chats without inferring activity when disconnected", () => {
  expect(
    sessionSidebarActivity({
      ...session("main"),
      status: "running",
      agent_session_busy: true,
    }),
  ).toEqual({ kind: "running", reason: "main" });

  expect(
    sessionSidebarActivity(
      {
        ...session("bg"),
        status: "completed",
        agent_session_open: true,
        agent_session_busy: true,
      },
      { hostConnected: true, agentOpen: true },
    ),
  ).toEqual({ kind: "background", reason: "tasks" });

  expect(
    sessionSidebarActivity(
      {
        ...session("disconnected"),
        status: "completed",
        agent_session_open: true,
        agent_session_busy: true,
      },
      { hostConnected: false, agentOpen: false },
    ),
  ).toEqual({ kind: "idle" });

  expect(
    sessionSidebarActivity({
      ...session("side"),
      status: "completed",
      side_chat_status: "running",
    }),
  ).toEqual({ kind: "running", reason: "sideChat" });

  // Offline host never claims side chat is still running or waiting.
  expect(
    sessionSidebarActivity(
      {
        ...session("side-offline"),
        status: "completed",
        side_chat_status: "running",
      },
      { hostConnected: false, agentOpen: false },
    ),
  ).toEqual({ kind: "idle" });
  expect(
    sessionSidebarActivity(
      {
        ...session("side-wait-offline"),
        status: "completed",
        side_chat_status: "waiting",
      },
      { hostConnected: false, agentOpen: false },
    ),
  ).toEqual({ kind: "idle" });

  // Selected Codex/non-Claude session with empty `subagents` still preserves `agent_session_busy`.
  expect(
    sessionSidebarActivity(
      {
        ...session("codex-busy"),
        agent: "codex",
        status: "completed",
        agent_session_open: true,
        agent_session_busy: true,
      },
      { hostConnected: true, agentOpen: true, activeTasks: undefined },
    ),
  ).toEqual({ kind: "background", reason: "tasks" });
});

it("clears stale recent side_chat_status when live session omits the field", () => {
  const staleRecent: Session = {
    ...session("s", null),
    status: "completed",
    side_chat_status: "running",
  };
  const liveSettled: Session = {
    ...session("s", null),
    status: "completed",
  };
  const rows = recentSessions(
    { local: [{ session: staleRecent, updated_at: 10 }] },
    [{ hostId: "local", id: "p", name: "Project", path: "/repo" }],
    "local",
    [liveSettled],
    [],
  );
  expect(rows).toHaveLength(1);
  expect(rows[0].side_chat_status).toBeUndefined();
});
