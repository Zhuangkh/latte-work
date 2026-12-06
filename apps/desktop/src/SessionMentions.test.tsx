// @vitest-environment jsdom
import { useState } from "react";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Composer } from "./Composer";
import { SessionMentionsProvider, useSessionMentions } from "./SessionMentions";
import type { Request } from "./protocol";
import { UserMessage } from "./UserMessage";
import type { ComposerReference } from "./pasteAttachments";
import { referenceMessage, referencePrompt } from "./referenceMessage";
import type { Workbench } from "./useWorkbench";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  send: vi.fn(),
  choose: vi.fn(),
  openSession: vi.fn(),
  setError: vi.fn(),
}));

vi.mock("./api", () => ({
  request: mocks.request,
  chooseReferencePath: mocks.choose,
  message: (e: unknown) => String(e),
  native: false,
}));

function makeWorkbench(hostId = "local"): Workbench {
  return {
    hostId,
    connected: true,
    hosts: [
      { id: "local", name: "本机", ssh_target: "", server_path: null },
      { id: "devbox", name: "devbox", ssh_target: "devbox", server_path: null },
      {
        id: "sandbox",
        name: "sandbox",
        ssh_target: "sandbox",
        server_path: null,
      },
    ],
    projects: [
      {
        id: "proj-local",
        hostId: "local",
        name: "latte-work",
        path: "/Users/me/latte-work",
        hidden: false,
      },
      {
        id: "proj-dev",
        hostId: "devbox",
        name: "dot-bench",
        path: "/workspace/dot-bench",
        hidden: false,
      },
    ],
    pinned: [],
    sessions: [],
    session: {
      id: "current-session",
      project_id: hostId === "local" ? "proj-local" : "proj-dev",
      title: "当前对话",
      agent: "claude",
      status: "ready",
      created_at: 1000,
    },
    hostConnectionStatus: () => "connected",
    openSession: mocks.openSession,
    setError: mocks.setError,
  } as unknown as Workbench;
}

function Harness({ hostId = "local" }: { hostId?: string }) {
  const [text, setText] = useState("");
  const workbench = makeWorkbench(hostId);
  return (
    <SessionMentionsProvider workbench={workbench}>
      <Composer
        agent="claude"
        hostId={hostId}
        projectId={hostId === "local" ? "proj-local" : "proj-dev"}
        sessionId="current-session"
        connected
        disabled={false}
        sending={false}
        sideChat={false}
        hidden={false}
        value={text}
        onChange={setText}
        onSubmit={mocks.send}
        onOpenSubagents={vi.fn()}
        onOpenModelSettings={() => null}
        placeholder="任务"
        toolbar={(submit, content) => (
          <button disabled={!content} onClick={submit}>
            发送
          </button>
        )}
      />
    </SessionMentionsProvider>
  );
}

function typeInComposer(value: string, cursor = value.length) {
  const input = screen.getByRole("textbox", { name: "任务输入" });
  if (input instanceof HTMLTextAreaElement) {
    fireEvent.change(input, {
      target: { value, selectionStart: cursor, selectionEnd: cursor },
    });
    return;
  }
  const nodes = Array.from(input.childNodes).filter(
    (node) => node.nodeType === Node.TEXT_NODE,
  );
  const first = nodes[0] ?? input.appendChild(document.createTextNode(""));
  first.textContent = value;
  const range = document.createRange();
  range.setStart(first, cursor);
  range.collapse(true);
  window.getSelection()?.removeAllRanges();
  window.getSelection()?.addRange(range);
  fireEvent.input(input);
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("requestAnimationFrame", (fn: FrameRequestCallback) => {
    fn(0);
    return 0;
  });
  mocks.send.mockResolvedValue(true);
  mocks.choose.mockResolvedValue(null);
  mocks.request.mockImplementation(async (host, req) => {
    if (req.method === "agent_commands") {
      return { kind: "agent_commands", commands: [] };
    }
    if (req.method === "files") {
      return {
        kind: "files",
        entries: [
          {
            name: "深度调研笔记.md",
            path: "docs/research/深度调研笔记.md",
            directory: false,
          },
        ],
      };
    }
    if (req.method === "local_session_catalog") {
      if (host === "local") {
        return {
          kind: "session_catalog",
          sessions: [
            {
              host_id: "local",
              host_name: "本机",
              project_id: "proj-local",
              project_name: "latte-work",
              project_path: "/Users/me/latte-work",
              session_id: "sess-local-1",
              title: "深度研究 Always-On Agents",
              agent: "claude",
              status: "completed",
              updated_at: 2000,
              created_at: 1500,
              archived: false,
            },
            {
              host_id: "local",
              host_name: "本机",
              project_id: "proj-local",
              project_name: "latte-work",
              project_path: "/Users/me/latte-work",
              session_id: "current-session",
              title: "深度当前对话（应排除自身）",
              agent: "claude",
              status: "ready",
              updated_at: 3000,
              created_at: 1000,
              archived: false,
            },
          ],
        };
      }
      if (host === "devbox") {
        return {
          kind: "session_catalog",
          sessions: [
            {
              host_id: "devbox",
              host_name: "devbox",
              project_id: "proj-dev",
              project_name: "dot-bench",
              project_path: "/workspace/dot-bench",
              session_id: "sess-dev-1",
              title: "深度评审 dot-bench MR 1",
              agent: "claude",
              status: "completed",
              updated_at: 2500,
              created_at: 1800,
              archived: false,
            },
          ],
        };
      }
      if (host === "sandbox") {
        return {
          kind: "session_catalog",
          sessions: [
            {
              host_id: "sandbox",
              host_name: "sandbox",
              project_id: "proj-sbx",
              project_name: "rl-research",
              project_path: "/workspace/rl-research",
              session_id: "sess-sbx-1",
              title:
                "[BotMux·Lark] 深度研究 OBM 轨迹数据在 RL 训练中提升泛化能力的机制",
              agent: "codex",
              status: "running",
              updated_at: 2200,
              created_at: 1700,
              archived: false,
            },
          ],
        };
      }
    }
    if (req.method === "local_session_snapshot" && host === "devbox") {
      return {
        kind: "session_snapshot",
        snapshot: {
          meta: {
            host_id: "devbox",
            host_name: "devbox",
            project_id: "proj-dev",
            project_name: "dot-bench",
            project_path: "/workspace/dot-bench",
            session_id: "sess-dev-1",
            title: "深度评审 dot-bench MR 1",
            agent: "claude",
            status: "completed",
            updated_at: 2500,
            created_at: 1800,
            archived: false,
          },
          turns: [
            {
              turn_index: 1,
              user_text: "请评审 MR 1",
              assistant_text: "发现 2 个边界问题",
              created_at: 1800,
              completed_at: 2500,
              tool_calls: [],
              changed_files: [],
              subagents: [],
            },
          ],
          truncated: false,
          cached_at: 2600,
        },
      };
    }
    if (req.method === "stage_peer_session_snapshots") {
      return { kind: "ok" };
    }
    if (req.method === "session" && host === "devbox") {
      return {
        kind: "session",
        session: {
          id: "sess-dev-1",
          project_id: "proj-dev",
          title: "深度评审 dot-bench MR 1",
          agent: "claude",
          status: "completed",
          created_at: 1800,
        },
      };
    }
    return { kind: "ok" };
  });
});

afterEach(() => {
  vi.useRealTimers();
  cleanup();
  vi.unstubAllGlobals();
});

it("lists cross-host conversations alongside files on @深度, stages snapshot on Send, and appends session:// manifest", async () => {
  render(<Harness hostId="local" />);
  typeInComposer("结合 @深度");

  await waitFor(() => {
    expect(
      screen.getByRole("option", { name: /深度评审 dot-bench MR 1/ }),
    ).toBeTruthy();
  });

  // Excludes the active conversation itself (`current-session`)
  expect(screen.queryByRole("option", { name: /深度当前对话/ })).toBeNull();

  const devboxOption = screen.getByRole("option", {
    name: /深度评审 dot-bench MR 1/,
  });
  expect(devboxOption.textContent).toContain("devbox");

  const localOption = screen.getByRole("option", {
    name: /深度研究 Always-On Agents/,
  });
  // Local session omits host suffix when the active composer is already on `local`
  expect(localOption.textContent).not.toContain("本机");

  const sandboxOption = screen.getByRole("option", {
    name: /深度研究 OBM 轨迹数据/,
  });
  expect(sandboxOption.textContent).toContain("sandbox");

  // Workspace file matches remain visible below session matches once the 120ms file listing settles
  await waitFor(() => {
    expect(
      screen.getByRole("option", { name: /深度调研笔记\.md/ }),
    ).toBeTruthy();
  });

  // Verify GPT-style section grouping ("对话" above "文件") and circular bubble icon
  const sectionLabels = Array.from(
    document.querySelectorAll(".composer-menu-section-label"),
  ).map((el) => el.textContent);
  expect(sectionLabels).toEqual(["对话", "文件"]);
  expect(devboxOption.querySelector(".lucide-message-circle")).toBeTruthy();

  // Select the remote `devbox` conversation
  fireEvent.click(devboxOption);

  await waitFor(() => {
    const chip = document.querySelector(".composer-inline-reference--session");
    expect(chip).toBeTruthy();
    expect(chip?.textContent).toContain("深度评审 dot-bench MR 1");
    expect(chip?.textContent).toContain("devbox");
  });

  // Click Send and verify snapshot staging from `devbox` -> `local` before `onSubmit`
  fireEvent.click(screen.getByRole("button", { name: "发送" }));

  await waitFor(() => {
    expect(mocks.send).toHaveBeenCalledTimes(1);
  });

  expect(mocks.request).toHaveBeenCalledWith("devbox", {
    method: "local_session_snapshot",
    session_id: "sess-dev-1",
  });
  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "stage_peer_session_snapshots",
      snapshots: [
        expect.objectContaining({
          meta: expect.objectContaining({
            host_id: "devbox",
            session_id: "sess-dev-1",
          }),
        }),
      ],
    }),
  );

  const submittedPrompt = String(mocks.send.mock.calls[0][0]);
  expect(submittedPrompt).toContain(
    "cli=latte-continue+show+devbox%2Fsess-dev-1",
  );
  const parsed = referenceMessage(submittedPrompt);
  expect(parsed.references).toHaveLength(1);
  expect(parsed.references[0].sessionRef).toMatchObject({
    hostId: "devbox",
    hostName: "devbox",
    projectId: "proj-dev",
    sessionId: "sess-dev-1",
  });
});

it("shows 350ms origin hover card and jumps to target host conversation on click in UserMessage", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const workbench = makeWorkbench("local");
  const prompt = referencePrompt("请参考  的实现", [
    {
      name: "深度评审 dot-bench MR 1",
      path: "session://devbox/sess-dev-1",
      directory: false,
      inlineOffset: 4,
      sessionRef: {
        hostId: "devbox",
        hostName: "devbox",
        projectId: "proj-dev",
        projectName: "dot-bench",
        projectPath: "/workspace/dot-bench",
        sessionId: "sess-dev-1",
        status: "completed",
      },
    },
  ]);

  render(
    <SessionMentionsProvider workbench={workbench}>
      <UserMessage text={prompt} at={1700000000} hostId="local" connected />
    </SessionMentionsProvider>,
  );

  const chip = screen.getByRole("button", {
    name: /深度评审 dot-bench MR 1/,
  });
  expect(chip.className).toContain("composer-inline-reference--session");

  fireEvent.mouseEnter(chip);
  expect(screen.queryByRole("tooltip")).toBeNull();

  act(() => {
    vi.advanceTimersByTime(360);
  });

  const tooltip = screen.getByRole("tooltip");
  expect(tooltip.textContent).toContain("深度评审 dot-bench MR 1");
  expect(tooltip.textContent).toContain("dot-bench");
  expect(tooltip.textContent).toContain("devbox · 已完成");

  fireEvent.click(chip);
  await waitFor(() => {
    expect(mocks.openSession).toHaveBeenCalledWith(
      expect.objectContaining({
        id: "sess-dev-1",
        project_id: "proj-dev",
        hostId: "devbox",
      }),
    );
  });
});

it("renders leading offset-0 session references cleanly inside sent UserMessage without exposing raw manifest JSON", () => {
  const workbench = makeWorkbench("91015fb1-6189-4377-beb1-c0fc6f3d0cb4");
  const rawPersisted =
    '这会对话在做什么\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n[{"path":"session://91015fb1-6189-4377-beb1-c0fc6f3d0cb4/67e42273-fa04-4f31-92a2-68f382289186","type":"session","name":"RA2 RTS 游戏Task","host_id":"91015fb1-6189-4377-beb1-c0fc6f3d0cb4","host_name":"Devbox","project_id":"8e3e613f-784b-4c07-a455-4ff809666c44","project_name":"Evaluation","project_path":"/data00/projects/evaluation","session_id":"67e42273-fa04-4f31-92a2-68f382289186","status":"running","cli":"latte-continue show 91015fb1-6189-4377-beb1-c0fc6f3d0cb4/67e42273-fa04-4f31-92a2-68f382289186","offset":0}]';

  const view = render(
    <SessionMentionsProvider workbench={workbench}>
      <UserMessage
        text={rawPersisted}
        at={1700000000}
        hostId="91015fb1-6189-4377-beb1-c0fc6f3d0cb4"
        connected
      />
    </SessionMentionsProvider>,
  );

  const bubble = view.container.querySelector(".user-message")!;
  expect(bubble.textContent).not.toContain("引用（相对项目");
  expect(bubble.textContent).not.toContain("session://");
  expect(bubble.textContent).toContain("RA2 RTS 游戏Task");
  expect(bubble.textContent).toContain("这会对话在做什么");
  expect(screen.getByRole("button", { name: /RA2 RTS 游戏Task/ })).toBeTruthy();
});

it("stages multiple cross-host session snapshots in bounded batches without blocking send", async () => {
  const workbench = makeWorkbench("local");
  const stagedBatches: number[] = [];
  mocks.request.mockImplementation(async (host: string, req: Request) => {
    if (req.method === "local_session_snapshot" && host === "devbox") {
      return {
        kind: "session_snapshot",
        snapshot: {
          meta: {
            host_id: "devbox",
            host_name: "devbox",
            session_id: req.session_id,
            project_id: "proj-dev",
            project_name: "dot-bench",
            project_path: "/srv/dot-bench",
            title: `Session ${req.session_id}`,
            agent: "claude",
            status: "completed",
            created_at: 1800,
            updated_at: 2500,
            archived: false,
          },
          turns: [],
          subagents: [],
          captured_at: 2600,
        },
      };
    }
    if (req.method === "stage_peer_session_snapshots") {
      stagedBatches.push(req.snapshots.length);
      return { kind: "ok" };
    }
    return { kind: "ok" };
  });

  let capturedStage:
    | ((targetHostId: string, refs: ComposerReference[]) => Promise<void>)
    | null = null;
  function Probe() {
    const ctx = useSessionMentions();
    capturedStage = ctx?.stageSessionSnapshots ?? null;
    return null;
  }

  render(
    <SessionMentionsProvider workbench={workbench}>
      <Probe />
    </SessionMentionsProvider>,
  );

  const refs: ComposerReference[] = Array.from({ length: 5 }, (_, idx) => ({
    name: `Sess ${idx + 1}`,
    path: `session://devbox/sess-${idx + 1}`,
    directory: false,
    sessionRef: {
      hostId: "devbox",
      hostName: "devbox",
      projectId: "proj-dev",
      sessionId: `sess-${idx + 1}`,
    },
  }));
  await act(async () => {
    await capturedStage!("local", refs);
  });
  expect(stagedBatches).toEqual([2, 2, 1]);
});
