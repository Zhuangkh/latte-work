// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAgentPreferences } from "./useAgentPreferences";
import type { Session } from "./protocol";

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const savedSession = (
  model: string | null,
  effort: Session["effort"],
  extra?: Partial<Session>,
) => ({ id: "session", model, effort, ...extra }) as Session;

it("remembers independent user choices per (host, project, agent) across project switches and restarts, and falls back to legacy host/agent storage", () => {
  localStorage.setItem(
    'continue.agent-selection.v1:["local","claude"]',
    JSON.stringify({ model: "legacy-sonnet", effort: "medium" }),
  );
  const hook = renderHook(
    ({ host, agent, project }) =>
      useAgentPreferences(host, agent, project, undefined, false),
    {
      initialProps: { host: "local", agent: "claude", project: "a" },
    },
  );
  // Before project "a" saves an explicit choice, it reads legacy host/agent fallback.
  expect(hook.result.current.model).toBe("legacy-sonnet");
  expect(hook.result.current.effort).toBe("medium");
  expect(hook.result.current.providerSelection).toBeNull();

  act(() =>
    hook.result.current.chooseProviderSelection({
      mode: "provider",
      provider_id: "relay",
    }),
  );
  expect(hook.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "relay",
  });
  // Switching provider resets remembered model for this project so the new provider's default settles cleanly.
  expect(hook.result.current.model).toBeNull();
  act(() => hook.result.current.chooseModel("relay/opus[1m]"));
  act(() => hook.result.current.chooseEffort("xhigh"));

  // Project "b" stays isolated from project "a"'s explicit choices (still reading legacy fallback until customized).
  hook.rerender({ host: "local", agent: "claude", project: "b" });
  expect(hook.result.current.providerSelection).toBeNull();
  expect(hook.result.current.model).toBe("legacy-sonnet");
  expect(hook.result.current.effort).toBe("medium");

  act(() => {
    hook.result.current.chooseProviderSelection({ mode: "cli" });
    hook.result.current.chooseModel("haiku");
    hook.result.current.chooseEffort("low");
  });

  // Other agent on project "b" has its own clean slot.
  hook.rerender({ host: "local", agent: "other", project: "b" });
  expect(hook.result.current.model).toBeNull();
  expect(hook.result.current.providerSelection).toBeNull();

  hook.unmount();

  const restoredA = renderHook(() =>
    useAgentPreferences("local", "claude", "a", undefined, false),
  );
  expect(restoredA.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "relay",
  });
  expect(restoredA.result.current.model).toBe("relay/opus[1m]");
  expect(restoredA.result.current.effort).toBe("xhigh");
  restoredA.unmount();

  const restoredB = renderHook(() =>
    useAgentPreferences("local", "claude", "b", undefined, false),
  );
  expect(restoredB.result.current.providerSelection).toEqual({ mode: "cli" });
  expect(restoredB.result.current.model).toBe("haiku");
  expect(restoredB.result.current.effort).toBe("low");
});

it("keeps existing session overrides and locked provider_selection separate from new-task preferences", () => {
  const hook = renderHook(
    ({ session }) =>
      useAgentPreferences("local", "claude", "p", session, false),
    { initialProps: { session: undefined as Session | undefined } },
  );
  act(() => {
    hook.result.current.chooseProviderSelection({
      mode: "provider",
      provider_id: "draft-provider",
    });
    hook.result.current.chooseModel("opus");
    hook.result.current.chooseEffort("high");
  });
  hook.rerender({
    session: savedSession("sonnet", null, {
      provider_selection: { mode: "provider", provider_id: "locked-provider" },
    }),
  });
  expect(hook.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "locked-provider",
  });
  expect(hook.result.current.model).toBe("sonnet");
  expect(hook.result.current.effort).toBeNull();
  act(() => hook.result.current.chooseEffort("low"));
  hook.rerender({ session: undefined });
  expect(hook.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "draft-provider",
  });
  expect(hook.result.current.model).toBe("opus");
  expect(hook.result.current.effort).toBe("low");
  act(() => {
    hook.result.current.chooseModel(null);
    hook.result.current.chooseEffort(null);
  });
  hook.unmount();
  const restored = renderHook(() =>
    useAgentPreferences("local", "claude", "p", undefined, false),
  );
  expect(restored.result.current.model).toBeNull();
  expect(restored.result.current.effort).toBeNull();
});

it("does not reset an in-flight or failed first send when the draft becomes a session", () => {
  const hook = renderHook(
    ({ session, sending }) =>
      useAgentPreferences("local", "claude", "p", session, sending),
    {
      initialProps: {
        session: undefined as Session | undefined,
        sending: false,
      },
    },
  );
  act(() => {
    hook.result.current.chooseModel("opus");
    hook.result.current.chooseEffort("high");
  });
  hook.rerender({ session: savedSession(null, null), sending: true });
  hook.rerender({ session: savedSession(null, null), sending: false });
  expect(hook.result.current.model).toBe("opus");
  expect(hook.result.current.effort).toBe("high");
});

it("capability cleanup and deleted-provider fallback do not erase the user's remembered choice and storage failures are visible", () => {
  const hook = renderHook(() =>
    useAgentPreferences("local", "claude", "p", undefined, false),
  );
  act(() => {
    hook.result.current.chooseProviderSelection({
      mode: "provider",
      provider_id: "deleted-provider",
    });
    hook.result.current.chooseModel("opus");
    hook.result.current.chooseEffort("high");
  });
  act(() => {
    hook.result.current.replaceUnsupportedProviderSelection(null);
    hook.result.current.replaceUnsupportedModel("provider-default");
    hook.result.current.clearUnsupportedEffort();
  });
  expect(hook.result.current.providerSelection).toBeNull();
  expect(hook.result.current.model).toBe("provider-default");
  expect(hook.result.current.effort).toBeNull();
  hook.unmount();
  const restored = renderHook(() =>
    useAgentPreferences("local", "claude", "p", undefined, false),
  );
  expect(restored.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "deleted-provider",
  });
  expect(restored.result.current.model).toBe("opus");
  expect(restored.result.current.effort).toBe("high");
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new Error("quota");
  });
  act(() => restored.result.current.chooseModel("sonnet"));
  expect(restored.result.current.model).toBe("sonnet");
  expect(restored.result.current.error).toContain("无法保存");
});

it("ignores malformed or unbounded stored preferences", () => {
  const key = 'continue.project-selection.v1:["local","p","claude"]';
  for (const raw of [
    "{",
    "null",
    "[]",
    JSON.stringify({
      providerSelection: { mode: "provider", provider_id: "" },
      model: "a".repeat(4097),
      effort: "invalid",
    }),
  ]) {
    localStorage.setItem(key, raw);
    const hook = renderHook(() =>
      useAgentPreferences("local", "claude", "p", undefined, false),
    );
    expect(hook.result.current.providerSelection).toBeNull();
    expect(hook.result.current.model).toBeNull();
    expect(hook.result.current.effort).toBeNull();
    hook.unmount();
  }
});

it("isolates Cursor model and permission preferences per project, host, and Agent without inventing effort", () => {
  const hook = renderHook(
    ({ host, agent, project, session }) =>
      useAgentPreferences(host, agent, project, session, false),
    {
      initialProps: {
        host: "local",
        agent: "cursor",
        project: "a",
        session: undefined as Session | undefined,
      },
    },
  );
  act(() => {
    hook.result.current.chooseModel("native-cursor-model");
    hook.result.current.choosePermissionMode("plan");
  });
  expect(hook.result.current.effort).toBeNull();

  // Different project on the same host starts clean without inheriting project "a".
  hook.rerender({
    host: "local",
    agent: "cursor",
    project: "b",
    session: undefined,
  });
  expect(hook.result.current.model).toBeNull();
  expect(hook.result.current.permissionMode).toBeNull();

  // Returning to project "a" restores its remembered Cursor model and permission.
  hook.rerender({
    host: "local",
    agent: "cursor",
    project: "a",
    session: undefined,
  });
  expect(hook.result.current.model).toBe("native-cursor-model");
  expect(hook.result.current.permissionMode).toBe("plan");
  expect(hook.result.current.effort).toBeNull();

  hook.rerender({
    host: "local",
    agent: "cursor",
    project: "a",
    session: savedSession("session-cursor-model", null),
  });
  expect(hook.result.current.model).toBe("session-cursor-model");
  expect(hook.result.current.permissionMode).toBeNull();
  hook.unmount();

  const restored = renderHook(() =>
    useAgentPreferences("local", "cursor", "a", undefined, false),
  );
  expect(restored.result.current.model).toBe("native-cursor-model");
  expect(restored.result.current.permissionMode).toBe("plan");
  expect(restored.result.current.effort).toBeNull();
});

it("remembers native permission ids per project/host/agent and restores session inheritance", () => {
  const hook = renderHook(
    ({ host, agent, project, session }) =>
      useAgentPreferences(host, agent, project, session, false),
    {
      initialProps: {
        host: "local",
        agent: "claude",
        project: "p",
        session: undefined as Session | undefined,
      },
    },
  );
  expect(hook.result.current.permissionMode).toBeNull();
  act(() => hook.result.current.choosePermissionMode("bypassPermissions"));
  hook.rerender({
    host: "local",
    agent: "claude",
    project: "p2",
    session: undefined,
  });
  expect(hook.result.current.permissionMode).toBeNull();
  hook.rerender({
    host: "remote",
    agent: "claude",
    project: "p",
    session: undefined,
  });
  expect(hook.result.current.permissionMode).toBeNull();
  hook.rerender({
    host: "local",
    agent: "claude",
    project: "p",
    session: savedSession(null, null),
  });
  expect(hook.result.current.permissionMode).toBeNull();
  hook.unmount();

  const restored = renderHook(() =>
    useAgentPreferences("local", "claude", "p", undefined, false),
  );
  expect(restored.result.current.permissionMode).toBe("bypassPermissions");
  act(() => restored.result.current.choosePermissionMode(null));
  restored.unmount();
  const inherited = renderHook(() =>
    useAgentPreferences("local", "claude", "p", undefined, false),
  );
  expect(inherited.result.current.permissionMode).toBeNull();
});

it("preserves transient fallback models per draft scope across project round-trips without overwriting localStorage", () => {
  localStorage.setItem(
    'continue.agent-selection.v1:["devbox","claude"]',
    JSON.stringify({ model: "opus", effort: "high", permissionMode: null }),
  );
  const hook = renderHook(
    ({ project, conversationKey }) =>
      useAgentPreferences(
        "devbox",
        "claude",
        project,
        undefined,
        false,
        conversationKey,
      ),
    {
      initialProps: { project: "p1", conversationKey: "draft-1" },
    },
  );
  expect(hook.result.current.model).toBe("opus");
  act(() => hook.result.current.replaceUnsupportedModel("real"));
  expect(hook.result.current.model).toBe("real");

  // Switching to an unvisited project P2 reads legacy stored "opus" again.
  hook.rerender({ project: "p2", conversationKey: "draft-1" });
  expect(hook.result.current.model).toBe("opus");
  act(() => hook.result.current.replaceUnsupportedModel("next-model"));
  expect(hook.result.current.model).toBe("next-model");

  // Returning to P1 on the same draft restores "real" while localStorage stays "opus".
  hook.rerender({ project: "p1", conversationKey: "draft-1" });
  expect(hook.result.current.model).toBe("real");
  expect(hook.result.current.effort).toBe("high");
  expect(
    JSON.parse(
      localStorage.getItem('continue.agent-selection.v1:["devbox","claude"]') ??
        "{}",
    ).model,
  ).toBe("opus");

  // Rotating conversationKey for a new draft starts fresh from stored "opus".
  hook.rerender({ project: "p1", conversationKey: "draft-2" });
  expect(hook.result.current.model).toBe("opus");

  // An explicit user choice on P2 saves to P2 only without disturbing P1's draft state.
  hook.rerender({ project: "p2", conversationKey: "draft-1" });
  expect(hook.result.current.model).toBe("next-model");
  act(() => hook.result.current.chooseModel("chosen-model"));
  hook.rerender({ project: "p1", conversationKey: "draft-1" });
  expect(hook.result.current.model).toBe("real");
  hook.rerender({ project: "p2", conversationKey: "draft-1" });
  expect(hook.result.current.model).toBe("chosen-model");
});

it("prunes the exited draft's transient fallback when transitioning to a session", () => {
  localStorage.setItem(
    'continue.agent-selection.v1:["devbox","claude"]',
    JSON.stringify({ model: "opus", effort: "high", permissionMode: null }),
  );
  const hook = renderHook(
    ({ session, sending, conversationKey }) =>
      useAgentPreferences(
        "devbox",
        "claude",
        "p1",
        session,
        sending,
        conversationKey,
      ),
    {
      initialProps: {
        session: undefined as Session | undefined,
        sending: false,
        conversationKey: "new-task",
      },
    },
  );
  act(() => hook.result.current.replaceUnsupportedModel("real"));
  expect(hook.result.current.model).toBe("real");

  // Draft persists into a session while sending, keeping in-flight selection.
  hook.rerender({
    session: savedSession(null, null),
    sending: true,
    conversationKey: "s1",
  });
  expect(hook.result.current.model).toBe("real");
  hook.rerender({
    session: savedSession("real", "high"),
    sending: false,
    conversationKey: "s1",
  });
  expect(hook.result.current.model).toBe("real");

  // Starting a fresh draft later must read "opus" from localStorage rather than the consumed draft's "real".
  hook.rerender({
    session: undefined,
    sending: false,
    conversationKey: "new-task",
  });
  expect(hook.result.current.model).toBe("opus");
});

it("adopts the newly created session's locked provider_selection immediately even when the first send fails", () => {
  const hook = renderHook(
    ({ session, sending, conversationKey }) =>
      useAgentPreferences(
        "devbox",
        "claude",
        "p1",
        session,
        sending,
        conversationKey,
      ),
    {
      initialProps: {
        session: undefined as Session | undefined,
        sending: false,
        conversationKey: "new-task",
      },
    },
  );
  // Draft starts with providerSelection = null (following Environment Default Provider A).
  expect(hook.result.current.providerSelection).toBeNull();
  act(() => {
    hook.result.current.chooseModel("provider-a-opus");
    hook.result.current.chooseEffort("high");
  });

  const lockedSession = savedSession(null, null, {
    id: "s-locked",
    provider_selection: { mode: "provider", provider_id: "provider-a" },
    provider_name: "Provider A",
  });

  // `create_session` succeeds while `sending` is true, then `send_queued` fails (`sending` -> false).
  hook.rerender({
    session: lockedSession,
    sending: true,
    conversationKey: "s-locked",
  });
  expect(hook.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "provider-a",
  });

  hook.rerender({
    session: lockedSession,
    sending: false,
    conversationKey: "s-locked",
  });
  expect(hook.result.current.providerSelection).toEqual({
    mode: "provider",
    provider_id: "provider-a",
  });
  expect(hook.result.current.model).toBe("provider-a-opus");
  expect(hook.result.current.effort).toBe("high");
});
