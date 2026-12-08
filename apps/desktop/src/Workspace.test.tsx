// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { renderWithStatus as render } from "./test/renderWithStatus";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MAX_RETAINED_IDLE_WORKSPACE_PAGES, Workspace } from "./Workspace";
import { useState } from "react";
import { StatusCenter } from "./StatusCenter";
import {
  updateWorkspace,
  readWorkspace,
  useWorkspaceState,
} from "./workspaceState";
import type { Request, Response, TerminalInfo } from "./protocol";
const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  disposed: vi.fn(),
  exits: new Map<string, () => void>(),
}));
vi.mock("./api", () => ({
  native: false,
  request: mocks.request,
  message: (e: unknown) => String(e),
}));
vi.mock("./WorkspaceFiles", () => ({
  WorkspaceFiles: () => <div>文件预览</div>,
}));
vi.mock("./TerminalPane", async () => {
  const { useEffect, useRef } = await import("react");
  return {
    TerminalPane: ({
      terminal,
      onExited,
    }: {
      terminal: TerminalInfo;
      onExited: () => void;
    }) => {
      const reported = useRef(false);
      useEffect(() => {
        mocks.exits.set(terminal.id, onExited);
        if (terminal.exited && !reported.current) {
          reported.current = true;
          onExited();
        }
      }, [terminal, onExited]);
      useEffect(() => () => mocks.disposed(terminal.id), [terminal.id]);
      return <div>Shell {terminal.id}</div>;
    },
  };
});
const project = { id: "one", name: "One", path: "/one" };
const props = {
  workspaceId: "",
  hostId: "local",
  hostName: "本机",
  project,
  visible: true,
  connected: true,
  close: vi.fn(),
};
beforeEach(() => {
  vi.clearAllMocks();
  mocks.exits.clear();
  localStorage.clear();
  props.workspaceId = crypto.randomUUID();
  HTMLElement.prototype.scrollIntoView = vi.fn();
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> => {
      if (r.method === "terminals") return { kind: "terminals", terminals: [] };
      if (r.method === "create_terminal")
        return {
          kind: "terminal",
          terminal: {
            id: r.terminal_id,
            project_id: r.project_id,
            title: "sh",
            exited: false,
            exit_code: null,
          },
        };
      return { kind: "ok" };
    },
  );
});
afterEach(cleanup);
it.each([true, false])(
  "provides the unified status entry in a merged workspace (project=%s)",
  async (hasProject) => {
    updateWorkspace(props.workspaceId, { expanded: true });
    // Use the native slot, without the test wrapper's separate entry.
    const { render: renderWorkspace } = await import("@testing-library/react");
    renderWorkspace(
      <Workspace
        {...props}
        project={hasProject ? project : undefined}
        sidebarOpen={false}
        toggleSidebar={() => {}}
        statusCenter={<StatusCenter />}
        conversationActions={<button>当前对话操作</button>}
        overview={<button>对话概览</button>}
      />,
    );
    await act(async () => {});
    expect(screen.getAllByRole("button", { name: "状态提示" })).toHaveLength(1);
    const buttons = Array.from(
      screen.getByRole("button", { name: "状态提示" }).parentElement!.children,
    ).filter((element) => element.tagName === "BUTTON");
    expect(buttons.slice(0, 2)).toEqual([
      screen.getByRole("button", { name: "状态提示" }),
      screen.getByRole("button", { name: "展开侧栏" }),
    ]);
    expect(
      screen.getAllByRole("button", { name: "当前对话操作" }),
    ).toHaveLength(1);
    const header = screen.getByRole("button", {
      name: "分离右侧栏",
    }).parentElement!;
    expect(header.querySelectorAll(".titlebar-divider")).toHaveLength(2);
    expect(
      screen.getByRole("button", { name: "对话概览" }).nextElementSibling
        ?.className,
    ).toBe("titlebar-divider");
  },
);
it.each([true, false])(
  "ignores hover on the merged workspace sidebar trigger and toggles only on click (project=%s)",
  (hasProject) => {
    vi.useFakeTimers();
    try {
      updateWorkspace(props.workspaceId, { expanded: true });
      function MergedWorkspace() {
        const [open, setOpen] = useState(false);
        return (
          <>
            <aside aria-label="导航" hidden={!open} />
            <Workspace
              {...props}
              project={hasProject ? project : undefined}
              sidebarOpen={open}
              toggleSidebar={() => setOpen((old) => !old)}
            />
          </>
        );
      }
      render(<MergedWorkspace />);
      const trigger = screen.getByRole("button", { name: "展开侧栏" });
      fireEvent.pointerEnter(trigger);
      act(() => vi.advanceTimersByTime(500));
      expect(screen.getByLabelText("导航").hidden).toBe(true);
      fireEvent.click(trigger);
      expect(screen.queryByRole("button", { name: "展开侧栏" })).toBeNull();
      expect(screen.getByLabelText("导航").hidden).toBe(false);
    } finally {
      cleanup();
      vi.useRealTimers();
    }
  },
);
it("keeps a single unified subagents tab while switching children in place, toggling the task list, and closing without stopping", async () => {
  updateWorkspace(props.workspaceId, {
    tabs: [{ id: "subagents", kind: "subagents" }],
    current: "subagents",
    visible: true,
  });
  const subagents = {
    tasks: ["alpha", "beta"].map((id) => ({
      id,
      native_id: `native-${id}`,
      tool_use_id: `tool-${id}`,
      title: id,
      status: "completed" as const,
      summary: `${id} result`,
      last_tool: "Read",
      started_at: 1,
      updated_at: 2,
    })),
    loading: false,
    error: "",
    truncated: false,
  };
  const view = render(<Workspace {...props} subagents={subagents} />);
  await act(async () => {});
  expect(screen.getAllByRole("tab")).toHaveLength(1);
  expect(
    screen.getByRole("tab", { name: "子智能体" }).getAttribute("aria-selected"),
  ).toBe("true");
  expect(screen.getByText("alpha result")).toBeTruthy();
  expect(screen.queryByText("任务标识")).toBeNull();
  expect(screen.getByText("1/2")).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "完成 · 2" }));
  fireEvent.click(screen.getByRole("button", { name: /beta.*已完成/ }));
  expect(screen.getAllByRole("tab")).toHaveLength(1);
  expect(screen.getByText("beta result")).toBeTruthy();
  expect(screen.getByText("2/2")).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: /alpha.*已完成/ }));
  expect(screen.getAllByRole("tab")).toHaveLength(1);
  expect(screen.getByText("1/2")).toBeTruthy();

  const live = {
    ...subagents,
    tasks: subagents.tasks.map((task) =>
      task.id === "alpha" ? { ...task, summary: "updated alpha result" } : task,
    ),
  };
  view.rerender(<Workspace {...props} subagents={live} />);
  expect(screen.getByText("updated alpha result")).toBeTruthy();

  const listToggle = screen.getByRole("button", { name: "子智能体列表" });
  expect(listToggle.dataset.active).toBe("true");
  expect(listToggle.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(listToggle);
  expect(listToggle.dataset.active).toBeUndefined();
  expect(listToggle.getAttribute("aria-expanded")).toBe("false");
  expect(
    screen.queryByRole("complementary", { name: "子智能体列表" }),
  ).toBeNull();
  fireEvent.click(listToggle);
  expect(
    screen.getByRole("complementary", { name: "子智能体列表" }),
  ).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "关闭子智能体" }));
  expect(screen.queryAllByRole("tab")).toHaveLength(0);
  expect(
    mocks.request.mock.calls.some(([, request]) =>
      ["send", "cancel", "close_agent_session"].includes(request.method),
    ),
  ).toBe(false);
});
it("adds independent tabs, retains mounted shells on hide, and closes explicitly", async () => {
  const view = render(<Workspace {...props} />);
  await act(async () => {});
  const add = async () => {
    if (screen.queryByRole("button", { name: "添加工作区标签" })) {
      fireEvent.click(screen.getByRole("button", { name: "添加工作区标签" }));
      await act(async () => {
        fireEvent.click(screen.getByRole("menuitem", { name: "终端" }));
      });
    } else
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "终端" }));
      });
  };
  await add();
  await add();
  expect(screen.getAllByRole("tab")).toHaveLength(2);
  const ids = mocks.request.mock.calls
    .filter((c) => c[1].method === "create_terminal")
    .map((c) => c[1].terminal_id);
  expect(new Set(ids).size).toBe(2);
  view.rerender(<Workspace {...props} visible={false} />);
  view.rerender(<Workspace {...props} />);
  expect(mocks.disposed).not.toHaveBeenCalled();
  expect(
    mocks.request.mock.calls.filter((c) => c[1].method === "close_terminal"),
  ).toHaveLength(0);
  await act(async () => {
    fireEvent.click(
      screen.getAllByRole("button", { name: "关闭sh · 本机" })[1],
    );
  });
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "close_terminal",
    terminal_id: ids[1],
  });
  expect(mocks.disposed).toHaveBeenCalledWith(ids[1]);
  expect(screen.getAllByRole("tab")).toHaveLength(1);
});
it("closes only the exited terminal on its original host and persists the remaining selection", async () => {
  const local: TerminalInfo = {
    id: "local-shell",
    project_id: project.id,
    title: "local",
    exited: false,
    exit_code: null,
  };
  const remote: TerminalInfo = {
    ...local,
    id: "remote-shell",
    title: "remote",
  };
  updateWorkspace(props.workspaceId, {
    tabs: [
      { id: local.id, kind: "terminal", hostId: "local", terminal: local },
      {
        id: remote.id,
        kind: "terminal",
        hostId: "remote",
        hostName: "Devbox",
        terminal: remote,
      },
    ],
    current: remote.id,
    expanded: true,
    conversationActive: false,
  });
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> =>
      r.method === "terminals"
        ? { kind: "terminals", terminals: [local, remote] }
        : { kind: "ok" },
  );
  render(<Workspace {...props} />);
  await act(async () => {});
  await act(async () => {
    mocks.exits.get(remote.id)!();
  });
  expect(mocks.request).toHaveBeenLastCalledWith("remote", {
    method: "close_terminal",
    terminal_id: remote.id,
  });
  expect(screen.queryByRole("tab", { name: "remote · Devbox" })).toBeNull();
  expect(
    screen
      .getByRole("tab", { name: "local · 本机" })
      .getAttribute("aria-selected"),
  ).toBe("true");
  expect(mocks.disposed).toHaveBeenCalledWith(remote.id);
  expect(mocks.disposed).not.toHaveBeenCalledWith(local.id);
  const saved = JSON.parse(
    localStorage.getItem(
      `latte-work.conversation-workspace.v1:${props.workspaceId}`,
    )!,
  );
  expect(saved.tabs.map((tab: { id: string }) => tab.id)).toEqual([local.id]);
  expect(saved.current).toBe(local.id);
  await act(async () => {
    mocks.exits.get(local.id)!();
  });
  expect(readWorkspace(props.workspaceId)).toMatchObject({
    tabs: [],
    visible: false,
    expanded: false,
  });
});

it("removes restored exited tabs without replacing the current file tab", async () => {
  const terminal: TerminalInfo = {
    id: "restored-exit",
    project_id: project.id,
    title: "sh",
    exited: false,
    exit_code: null,
  };
  updateWorkspace(props.workspaceId, {
    tabs: [
      { id: "files", kind: "files" },
      { id: terminal.id, kind: "terminal", terminal },
    ],
    current: "files",
  });
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> =>
      r.method === "terminals"
        ? {
            kind: "terminals",
            terminals: [{ ...terminal, exited: true, exit_code: 0 }],
          }
        : { kind: "ok" },
  );
  const view = render(<Workspace {...props} />);
  await act(async () => {});
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "close_terminal",
    terminal_id: terminal.id,
  });
  expect(screen.getAllByRole("tab")).toHaveLength(1);
  expect(readWorkspace(props.workspaceId).current).toBe("files");
  view.unmount();
  render(<Workspace {...props} />);
  await act(async () => {});
  expect(screen.getAllByRole("tab")).toHaveLength(1);
  expect(
    screen.getByRole("tab", { name: "文件" }).getAttribute("aria-selected"),
  ).toBe("true");
});

it("keeps an exited tab after failed cleanup for explicit retry without replay", async () => {
  const terminal: TerminalInfo = {
    id: "cleanup-failed",
    project_id: project.id,
    title: "sh",
    exited: true,
    exit_code: 0,
  };
  let fail = true;
  updateWorkspace(props.workspaceId, {
    tabs: [{ id: terminal.id, kind: "terminal", terminal }],
    current: terminal.id,
  });
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> => {
      if (r.method === "terminals")
        return { kind: "terminals", terminals: [terminal] };
      if (r.method === "close_terminal" && fail) throw new Error("offline");
      return { kind: "ok" };
    },
  );
  render(<Workspace {...props} />);
  await act(async () => {});
  fireEvent.click(screen.getByRole("button", { name: /^状态提示（/ }));
  expect(
    screen.getByRole("dialog", { name: "状态提示" }).textContent,
  ).toContain("offline");
  expect(screen.getByRole("tab", { name: "sh · 本机" })).toBeTruthy();
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "close_terminal"),
  ).toHaveLength(1);
  fail = false;
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "关闭sh · 本机" }));
  });
  expect(screen.queryAllByRole("tab")).toHaveLength(0);
  expect(screen.getByLabelText("工作区入口")).toBeTruthy();
});

it("keeps a terminal tab when closing fails and scopes host project restoration", async () => {
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> => {
      if (r.method === "terminals")
        return {
          kind: "terminals",
          terminals:
            r.project_id === "one"
              ? [
                  {
                    id: "shell-one",
                    project_id: "one",
                    title: "sh",
                    exited: false,
                    exit_code: null,
                  },
                ]
              : [],
        };
      if (r.method === "close_terminal") throw new Error("offline");
      return { kind: "ok" };
    },
  );
  updateWorkspace(props.workspaceId, {
    tabs: [
      {
        id: "shell-one",
        kind: "terminal",
        terminal: {
          id: "shell-one",
          project_id: "one",
          title: "sh",
          exited: false,
          exit_code: null,
        },
      },
    ],
    current: "shell-one",
  });
  const view = render(<Workspace {...props} />);
  await act(async () => {});
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "关闭sh · 本机" }));
  });
  fireEvent.click(screen.getByRole("button", { name: /^状态提示（/ }));
  expect(
    screen.getByRole("dialog", { name: "状态提示" }).textContent,
  ).toContain("offline");
  expect(screen.getByRole("tab", { name: "sh · 本机" })).toBeTruthy();
  view.rerender(
    <Workspace
      {...props}
      workspaceId="ssh-other-conversation"
      hostId="ssh"
      hostName="远程"
      project={{ id: "two", name: "Two", path: "/two" }}
    />,
  );
  await act(async () => {});
  expect(
    within(screen.getByRole("tablist")).queryByRole("tab", {
      name: "sh · 本机",
    }),
  ).toBeNull();
  expect(screen.getByLabelText("工作区入口")).toBeTruthy();
  expect(mocks.request.mock.calls.some((c) => c[0] === "ssh")).toBe(false);
  expect(mocks.disposed).not.toHaveBeenCalled();
  view.rerender(<Workspace {...props} />);
  await act(async () => {});
  expect(screen.getByRole("tab", { name: "sh · 本机" })).toBeTruthy();
  expect(mocks.disposed).not.toHaveBeenCalled();
});

it("collapses the workspace after last close and persists the empty state", async () => {
  const view = render(<Workspace {...props} />);
  await act(async () => {});
  expect(screen.queryAllByRole("tab")).toHaveLength(0);
  expect(screen.queryByRole("button", { name: "添加工作区标签" })).toBeNull();
  expect(screen.getByLabelText("工作区入口")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "侧边聊天" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "文件" }));
  expect(screen.getByRole("tab", { name: "文件" })).toBeTruthy();
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "关闭文件" }));
  });
  expect(readWorkspace(props.workspaceId)).toMatchObject({
    visible: false,
    tabs: [],
  });
  view.unmount();
  render(<Workspace {...props} />);
  await act(async () => {});
  expect(screen.queryAllByRole("tab")).toHaveLength(0);
  expect(readWorkspace(props.workspaceId).tabs).toEqual([]);
});
it("isolates conversations in the same project and restores selection and expansion", async () => {
  const one = props.workspaceId,
    two = crypto.randomUUID();
  const view = render(<Workspace {...props} />);
  await act(async () => {});
  fireEvent.click(screen.getByRole("button", { name: "文件" }));
  fireEvent.click(screen.getByRole("button", { name: "展开工作区到主区域" }));
  view.rerender(<Workspace {...props} workspaceId={two} />);
  await act(async () => {});
  expect(screen.getByLabelText("工作区入口")).toBeTruthy();
  expect(
    screen.getByRole("button", { name: "展开工作区到主区域" }),
  ).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "变更" }));
  view.rerender(<Workspace {...props} workspaceId={one} />);
  await act(async () => {});
  expect(
    screen.getByRole("tab", { name: "文件" }).getAttribute("aria-selected"),
  ).toBe("true");
  expect(screen.queryByRole("tab", { name: "变更" })).toBeNull();
  expect(screen.getByRole("button", { name: "分离右侧栏" })).toBeTruthy();
});
it("reconciles only this conversation's terminal IDs, never imports project terminals", async () => {
  const terminal = {
    id: "mine",
    project_id: "one",
    title: "sh",
    exited: false,
    exit_code: null,
  };
  updateWorkspace(props.workspaceId, {
    tabs: [{ id: "mine", kind: "terminal", terminal }],
    current: "mine",
  });
  mocks.request.mockResolvedValue({
    kind: "terminals",
    terminals: [terminal, { ...terminal, id: "other-conversation" }],
  });
  render(<Workspace {...props} />);
  await act(async () => {});
  expect(screen.getAllByRole("tab")).toHaveLength(1);
  expect(readWorkspace(props.workspaceId).tabs.map((t) => t.id)).toEqual([
    "mine",
  ]);
});

it("keeps the same conversation sidebar when its host/project changes and routes old terminals to their original host", async () => {
  const terminal = {
    id: "original",
    project_id: "one",
    title: "sh",
    exited: false,
    exit_code: null,
  };
  updateWorkspace(props.workspaceId, {
    tabs: [
      {
        id: "original",
        kind: "terminal",
        hostId: "local",
        hostName: "本机",
        project,
        terminal,
      },
    ],
    current: "original",
  });
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> =>
      r.method === "terminals"
        ? { kind: "terminals", terminals: [terminal] }
        : { kind: "ok" },
  );
  const view = render(<Workspace {...props} />);
  await act(async () => {});
  view.rerender(
    <Workspace
      {...props}
      hostId="remote"
      hostName="远程"
      project={{ id: "two", name: "Two", path: "/two" }}
    />,
  );
  await act(async () => {});
  expect(screen.getByRole("tab", { name: "sh · 本机" })).toBeTruthy();
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "terminals",
    project_id: "one",
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "关闭sh · 本机" }));
  });
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "close_terminal",
    terminal_id: "original",
  });
});

it("keeps conversation first in merged tabs, supports keyboard selection, and preserves resource instances", async () => {
  const terminal = {
    id: "merged-shell",
    project_id: "one",
    title: "sh",
    exited: false,
    exit_code: null,
  };
  mocks.request.mockResolvedValue({ kind: "terminals", terminals: [terminal] });
  updateWorkspace(props.workspaceId, {
    tabs: [
      { id: "files", kind: "files" },
      { id: terminal.id, kind: "terminal", terminal },
    ],
    current: "files",
    expanded: true,
    conversationActive: true,
  });
  const view = render(<Workspace {...props} conversationTitle="测试对话" />);
  await act(async () => {});
  const tabs = screen.getAllByRole("tab");
  expect(tabs.map((tab) => tab.textContent)).toEqual([
    "测试对话",
    "文件",
    "sh · 本机",
  ]);
  expect(tabs[0].getAttribute("aria-selected")).toBe("true");
  expect(screen.queryByRole("button", { name: "关闭测试对话" })).toBeNull();
  expect(screen.queryByRole("tabpanel")).toBeNull();
  fireEvent.keyDown(tabs[0], { key: "ArrowRight" });
  expect(screen.getByRole("tabpanel").textContent).toContain("文件预览");
  expect(document.activeElement).toBe(tabs[1]);
  fireEvent.keyDown(tabs[1], { key: "End" });
  expect(screen.getByRole("tabpanel").textContent).toContain(
    "Shell merged-shell",
  );
  fireEvent.keyDown(tabs[2], { key: "Home" });
  expect(screen.queryByRole("tabpanel")).toBeNull();
  expect(mocks.disposed).not.toHaveBeenCalled();
  view.rerender(
    <Workspace {...props} conversationTitle="测试对话" visible={false} />,
  );
  view.rerender(<Workspace {...props} conversationTitle="测试对话" />);
  expect(
    screen.getByRole("tab", { name: "测试对话" }).getAttribute("aria-selected"),
  ).toBe("true");
  fireEvent.click(screen.getByRole("button", { name: "分离右侧栏" }));
  expect(props.close).toHaveBeenCalledTimes(1);
  act(() => updateWorkspace(props.workspaceId, { expanded: false }));
  expect(screen.queryByRole("tab", { name: "测试对话" })).toBeNull();
  expect(screen.getByRole("tabpanel").textContent).toContain(
    "Shell merged-shell",
  );
  expect(mocks.disposed).not.toHaveBeenCalled();
});
it("returns from merged mode when all resources close and can reopen without a project", async () => {
  updateWorkspace(props.workspaceId, {
    tabs: [{ id: "files", kind: "files" }],
    current: "files",
    expanded: true,
  });
  const view = render(<Workspace {...props} conversationTitle="保留对话" />);
  await act(async () => {});
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "关闭文件" })),
  );
  expect(screen.queryAllByRole("tab")).toHaveLength(0);
  expect(readWorkspace(props.workspaceId)).toMatchObject({
    visible: false,
    expanded: false,
  });
  act(() =>
    updateWorkspace(props.workspaceId, {
      visible: true,
      expanded: true,
      conversationActive: true,
    }),
  );
  view.rerender(
    <Workspace {...props} project={undefined} conversationTitle="新任务" />,
  );
  expect(
    screen.getByRole("tab", { name: "新任务" }).getAttribute("aria-selected"),
  ).toBe("true");
  expect(screen.getByRole("button", { name: "分离右侧栏" })).toBeTruthy();
});

it("keeps a side chat tab when closing fails and collapses after closing", async () => {
  const { openSideChatTab } = await import("./workspaceState");
  const sideId = crypto.randomUUID();
  openSideChatTab(props.workspaceId, sideId);
  const close = vi
    .fn()
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce(undefined);
  function LinkedWorkspace() {
    const [workspace] = useWorkspaceState(props.workspaceId);
    return (
      <Workspace {...props} visible={workspace.visible} closeSideChat={close} />
    );
  }
  render(<LinkedWorkspace />);
  const closeButton = () =>
    screen.getByRole("button", { name: "关闭侧边聊天" });
  await act(async () => fireEvent.click(closeButton()));
  expect(screen.getByRole("tab", { name: "侧边聊天" })).toBeTruthy();
  expect(readWorkspace(props.workspaceId).visible).toBe(true);
  await act(async () => fireEvent.click(closeButton()));
  expect(close).toHaveBeenLastCalledWith(`sideChat:${sideId}`);
  expect(screen.queryByRole("tab", { name: "侧边聊天" })).toBeNull();
  expect(document.getElementById("project-workspace")?.hidden).toBe(true);
});

it("offers browser access without a project and defers saved project previews", async () => {
  updateWorkspace(props.workspaceId, {
    tabs: [{ id: "diff", kind: "diff" }],
    current: "diff",
  });
  render(<Workspace {...props} project={undefined} />);
  expect(screen.getByText("选择项目后打开此标签。")).toBeTruthy();
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "关闭变更" }));
  });
  expect(
    (screen.getByRole("button", { name: "浏览器" }) as HTMLButtonElement)
      .disabled,
  ).toBe(false);
});
it("focuses task information after pinning and closes its tab without host mutations", async () => {
  const { openTaskInfo } = await import("./workspaceState");
  render(<Workspace {...props} taskInfo={<p>任务摘要内容</p>} />);
  act(() => openTaskInfo(props.workspaceId));
  const tab = screen.getByRole("tab", { name: "任务摘要" });
  expect(document.activeElement).toBe(tab);
  expect(screen.getByText("任务摘要内容")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "关闭任务摘要" }));
  expect(screen.queryByRole("tab", { name: "任务摘要" })).toBeNull();
  expect(mocks.request).not.toHaveBeenCalled();
});

it("opens a side chat draft from the empty workspace without creating a session", () => {
  render(<Workspace {...props} sessionId="parent" canOpenSideChat />);
  const launcher = within(screen.getByLabelText("工作区入口"));
  expect(launcher.getAllByRole("button")[0].textContent).toBe("侧边聊天");
  fireEvent.click(launcher.getByRole("button", { name: "侧边聊天" }));
  expect(screen.getByRole("tab", { name: "侧边聊天" })).toBeTruthy();
  expect(readWorkspace(props.workspaceId).tabs).toMatchObject([
    { kind: "sideChat", draft: true },
  ]);
  expect(mocks.request).not.toHaveBeenCalled();
});

it("creates side chats from the plus menu and reopens them from the history button", async () => {
  const past = crypto.randomUUID();
  mocks.request.mockImplementation(async (_host: string, r: Request) => {
    if (r.method === "side_chat_history")
      return {
        kind: "side_chat_history",
        next: null,
        sessions: [
          {
            id: past,
            title: "先前的侧边聊天",
            created_at: 1,
            status: "running",
          },
        ],
      };
    return { kind: "ok" };
  });
  render(
    <Workspace
      {...props}
      sessionId="parent"
      canOpenSideChat
      renderSideChat={(tab, active) =>
        active ? <div>当前侧边聊天 {tab.id}</div> : null
      }
    />,
  );
  const add = screen.getByRole("button", { name: "添加工作区标签" });
  fireEvent.click(add);
  expect(mocks.request).not.toHaveBeenCalled();
  expect(screen.queryByText("历史")).toBeNull();
  fireEvent.click(screen.getByRole("menuitem", { name: "侧边聊天" }));
  const history = screen.getByRole("button", { name: "历史" });
  fireEvent.click(history);
  const entry = await screen.findByRole("button", { name: /先前的侧边聊天/ });
  expect(entry.getAttribute("title")).toBe("先前的侧边聊天");
  fireEvent.click(entry);
  expect(screen.getByText(`当前侧边聊天 sideChat:${past}`)).toBeTruthy();
  expect(screen.queryByRole("dialog", { name: "历史" })).toBeNull();
  const sideTabs = readWorkspace(props.workspaceId).tabs.filter(
    (tab) => tab.kind === "sideChat",
  );
  expect(sideTabs).toHaveLength(2);
  expect(sideTabs[0].draft).toBe(true);
  expect(sideTabs[1].draft).toBe(false);
  expect(sideTabs[1].id).not.toBe(sideTabs[0].id);
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "side_chat_history",
    session_id: "parent",
    before: null,
  });
});

it("keeps a single history button when the expanded side chat shares its session ID with the overview", () => {
  const sessionId = props.workspaceId;
  const sideId = `sideChat:${crypto.randomUUID()}` as const;
  updateWorkspace(sessionId, {
    tabs: [{ id: sideId, kind: "sideChat" }],
    current: sideId,
  });
  const workspace = (turn: number) => (
    <Workspace
      {...props}
      sessionId={sessionId}
      canOpenSideChat
      overview={<button key={sessionId}>任务概览 {turn}</button>}
    />
  );
  const view = render(workspace(0));
  const history = screen.getByRole("button", { name: "历史" });
  act(() => updateWorkspace(sessionId, { expanded: true }));
  for (let turn = 1; turn <= 5; turn++) {
    view.rerender(workspace(turn));
    expect(screen.getAllByRole("button", { name: "历史" })).toEqual([history]);
    expect(
      screen.getByRole("button", { name: `任务概览 ${turn}` }),
    ).toBeTruthy();
  }
  act(() => updateWorkspace(sessionId, { conversationActive: true }));
  expect(screen.queryByRole("button", { name: "历史" })).toBeNull();
  fireEvent.click(screen.getByRole("tab", { name: "侧边聊天" }));
  expect(screen.getAllByRole("button", { name: "历史" })).toHaveLength(1);
});

it("displays settled side-chat tab titles while numbering untitled sibling tabs", async () => {
  const { openSideChatTab, setSideChatTitle } =
    await import("./workspaceState");
  const first = crypto.randomUUID();
  const second = crypto.randomUUID();
  const completedHistory = crypto.randomUUID();
  openSideChatTab(props.workspaceId, first, true);
  openSideChatTab(props.workspaceId, second, true);
  mocks.request.mockImplementation(async (_host: string, r: Request) => {
    if (r.method === "side_chat_history")
      return {
        kind: "side_chat_history",
        next: null,
        sessions: [
          {
            id: completedHistory,
            title: "历史侧聊自动标题",
            created_at: 1,
            status: "completed",
            title_requested: true,
            custom_title: false,
          },
        ],
      };
    return { kind: "ok" };
  });
  render(<Workspace {...props} sessionId="parent" canOpenSideChat />);
  expect(screen.getByRole("tab", { name: "侧边聊天 1" })).toBeTruthy();
  expect(screen.getByRole("tab", { name: "侧边聊天 2" })).toBeTruthy();

  act(() => setSideChatTitle(props.workspaceId, first, "侧聊缓存优化"));
  expect(screen.getByRole("tab", { name: "侧聊缓存优化" })).toBeTruthy();
  expect(screen.getByRole("tab", { name: "侧边聊天 2" })).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "历史" }));
  fireEvent.click(
    await screen.findByRole("button", { name: /历史侧聊自动标题/ }),
  );
  expect(screen.getByRole("tab", { name: "历史侧聊自动标题" })).toBeTruthy();
});

it("forwards active session or side-chat ID and selected repo_path when creating a terminal and badges worktree cwd", async () => {
  const { terminalDirectoryBadge } = await import("./Workspace");
  const { setSelectedGitRepository } = await import("./gitRepositories");
  const { openSideChatTab } = await import("./workspaceState");

  expect(terminalDirectoryBadge("/work/app", "/work/app")).toBeNull();
  expect(
    terminalDirectoryBadge(
      "/work/app",
      "/work/app/.oh-my-code/worktree/continue/fix-ux",
    ),
  ).toBe("continue/fix-ux");
  expect(
    terminalDirectoryBadge(
      "/work/app",
      "/work/app/continue/.claude/worktrees/feat-a",
    ),
  ).toBe("continue/feat-a");
  expect(
    terminalDirectoryBadge("/work/app", "/Users/dev/.codex/worktrees/ext-wt"),
  ).toBe("ext-wt");

  setSelectedGitRepository(
    "local",
    project,
    ".oh-my-code/worktree/continue/fix-ux",
  );
  const worktreeCwd = `${project.path}/.oh-my-code/worktree/continue/fix-ux`;
  mocks.request.mockImplementation(async (_host: string, req: Request) => {
    if (req.method === "terminals") return { kind: "terminals", terminals: [] };
    if (req.method === "create_terminal") {
      return {
        kind: "terminal",
        terminal: {
          id: req.terminal_id,
          project_id: project.id,
          title: "zsh",
          exited: false,
          exit_code: null,
          cwd: worktreeCwd,
        },
      };
    }
    return { kind: "ok" };
  });

  render(<Workspace {...props} sessionId="main-session-1" canOpenSideChat />);
  await act(async () => {});
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "终端" }));
  });
  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "create_terminal",
      project_id: project.id,
      session_id: "main-session-1",
      repo_path: ".oh-my-code/worktree/continue/fix-ux",
    }),
  );
  const wtTab = await screen.findByRole("tab", {
    name: "zsh (continue/fix-ux) · 本机",
  });
  expect(wtTab.getAttribute("title")).toContain(worktreeCwd);

  // Opening a terminal while focused on a side-chat tab forwards the side-chat session ID.
  const sideId = crypto.randomUUID();
  act(() => openSideChatTab(props.workspaceId, sideId, true));
  fireEvent.click(screen.getByRole("button", { name: "添加工作区标签" }));
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: "终端" }));
  });
  expect(mocks.request).toHaveBeenLastCalledWith(
    "local",
    expect.objectContaining({
      method: "create_terminal",
      project_id: project.id,
      session_id: sideId,
    }),
  );
  setSelectedGitRepository("local", project, undefined);
});

it("renames open side-chat tabs via the header more-actions menu while keeping history click-to-open", async () => {
  const { openSideChatTab } = await import("./workspaceState");
  const draftId = crypto.randomUUID();
  const savedId = crypto.randomUUID();
  const historyId = crypto.randomUUID();
  let historyTitle = "旧的历史侧聊标题";
  let savedTitle = "初始首轮侧聊标题";

  openSideChatTab(props.workspaceId, draftId, true);
  openSideChatTab(props.workspaceId, savedId, false, savedTitle);

  mocks.request.mockImplementation(async (_host: string, r: Request) => {
    if (r.method === "side_chat_history") {
      return {
        kind: "side_chat_history",
        next: null,
        sessions: [
          {
            id: historyId,
            project_id: project.id,
            agent: "claude",
            title: historyTitle,
            created_at: 1,
            status: "completed",
            custom_title: false,
            title_requested: true,
          },
        ],
      };
    }
    if (r.method === "rename_session") {
      if (r.session_id === savedId) savedTitle = r.title.trim();
      if (r.session_id === historyId) historyTitle = r.title.trim();
      return {
        kind: "session",
        session: {
          id: r.session_id,
          project_id: project.id,
          agent: "claude",
          title: r.title.trim(),
          created_at: 1,
          status: "completed",
          custom_title: true,
          title_requested: true,
          pinned_at: null,
          unread: false,
          archived: false,
          native_id: "side-native",
          model: null,
          effort: null,
          permission_mode: "inherit",
        },
      };
    }
    return { kind: "ok" };
  });

  render(<Workspace {...props} sessionId="parent" canOpenSideChat />);

  // 1. Rename active persisted side-chat tab via the header `...` menu.
  fireEvent.click(screen.getByRole("button", { name: "侧边聊天操作" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "重命名" }));
  const input = await screen.findByLabelText("会话名称");
  fireEvent.change(input, { target: { value: "手动重命名的活跃侧聊" } });
  fireEvent.click(screen.getByRole("button", { name: "保存" }));
  await waitFor(() =>
    expect(
      screen.getByRole("tab", { name: "手动重命名的活跃侧聊" }),
    ).toBeTruthy(),
  );
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "rename_session",
    session_id: savedId,
    title: "手动重命名的活跃侧聊",
  });

  // 2. Switch to draft side-chat tab and rename via `...` menu without creating a server session prematurely.
  mocks.request.mockClear();
  fireEvent.click(screen.getByRole("tab", { name: "侧边聊天 1" }));
  fireEvent.click(screen.getByRole("button", { name: "侧边聊天操作" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "重命名" }));
  const draftInput = await screen.findByLabelText("会话名称");
  fireEvent.change(draftInput, { target: { value: "草稿侧聊自定义标题" } });
  fireEvent.click(screen.getByRole("button", { name: "保存" }));
  await waitFor(() =>
    expect(
      screen.getByRole("tab", { name: "草稿侧聊自定义标题" }),
    ).toBeTruthy(),
  );
  expect(mocks.request).not.toHaveBeenCalled();
  expect(readWorkspace(props.workspaceId).tabs[0]).toMatchObject({
    kind: "sideChat",
    draft: true,
    title: "草稿侧聊自定义标题",
    customTitle: true,
  });

  // 3. History list only opens the selected side chat into a tab; rename then goes through the header `...` menu.
  fireEvent.click(screen.getByRole("button", { name: "历史" }));
  const historyRow = await screen.findByRole("button", {
    name: /旧的历史侧聊标题/,
  });
  fireEvent.contextMenu(historyRow);
  expect(screen.queryByRole("menuitem", { name: "重命名" })).toBeNull();
  fireEvent.click(historyRow);
  expect(screen.getByRole("tab", { name: "旧的历史侧聊标题" })).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: "侧边聊天操作" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "重命名" }));
  const historyInput = await screen.findByLabelText("会话名称");
  fireEvent.change(historyInput, {
    target: { value: "打开后重命名的历史侧聊" },
  });
  fireEvent.click(screen.getByRole("button", { name: "保存" }));
  await waitFor(() =>
    expect(
      screen.getByRole("tab", { name: "打开后重命名的历史侧聊" }),
    ).toBeTruthy(),
  );
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "rename_session",
    session_id: historyId,
    title: "打开后重命名的历史侧聊",
  });
});

it("preserves open tabs across inactive and unanswered conversations until explicitly closed", async () => {
  const keptShell: TerminalInfo = {
    id: "kept-shell",
    project_id: project.id,
    title: "zsh",
    exited: false,
    exit_code: null,
  };
  const unansweredWorkspace = "ws-unanswered-session";
  const otherWorkspaces = [
    "ws-other-1",
    "ws-other-2",
    "ws-other-3",
    "ws-other-4",
  ];
  const sideId = crypto.randomUUID();
  updateWorkspace(unansweredWorkspace, {
    tabs: [
      { id: "files", kind: "files", file: "README.md" },
      { id: `sideChat:${sideId}`, kind: "sideChat", draft: true },
      { id: keptShell.id, kind: "terminal", terminal: keptShell },
    ],
    current: `sideChat:${sideId}`,
    visible: true,
  });
  for (const id of otherWorkspaces) {
    updateWorkspace(id, {
      tabs: [{ id: "files", kind: "files" }],
      current: "files",
      visible: true,
    });
  }
  mocks.request.mockImplementation(
    async (_host: string, req: Request): Promise<Response> =>
      req.method === "terminals"
        ? { kind: "terminals", terminals: [keptShell] }
        : { kind: "ok" },
  );

  const renderSideChat = vi.fn((tab: { id: string }, active: boolean) => (
    <div data-testid={`side-${tab.id}`} data-active={String(active)}>
      Unanswered side chat
    </div>
  ));

  const view = render(
    <Workspace
      {...props}
      workspaceId={unansweredWorkspace}
      canOpenSideChat
      renderSideChat={renderSideChat}
    />,
  );
  await act(async () => {});
  expect(screen.getByText("Unanswered side chat")).toBeTruthy();

  for (const id of otherWorkspaces) {
    view.rerender(
      <Workspace
        {...props}
        workspaceId={id}
        canOpenSideChat
        renderSideChat={renderSideChat}
      />,
    );
    await act(async () => {});
  }

  // Re-opening the unanswered conversation after visiting many others keeps every tab intact.
  view.rerender(
    <Workspace
      {...props}
      workspaceId={unansweredWorkspace}
      canOpenSideChat
      renderSideChat={renderSideChat}
    />,
  );
  await act(async () => {});
  expect(mocks.disposed).not.toHaveBeenCalled();
  expect(screen.getAllByRole("tab")).toHaveLength(3);
  expect(
    screen.getByRole("tab", { name: "侧边聊天" }).getAttribute("aria-selected"),
  ).toBe("true");
  expect(screen.getByText("Unanswered side chat")).toBeTruthy();
  expect(screen.getByText("Shell kept-shell")).toBeTruthy();
});

it("uses the retained terminal owner's syntax for directory changes and back navigation", async () => {
  const terminal: TerminalInfo = {
    id: "remote-shell",
    project_id: project.id,
    title: "PowerShell",
    cwd: "/work/previous",
    exited: false,
    exit_code: null,
    foreground_busy: false,
  };
  const owner = "windows-host";
  updateWorkspace(props.workspaceId, {
    current: terminal.id,
    tabs: [
      { id: terminal.id, kind: "terminal", hostId: owner, project, terminal },
    ],
  });
  mocks.request.mockImplementation(async (_host: string, req: Request) =>
    req.method === "terminals"
      ? { kind: "terminals", terminals: [terminal] }
      : { kind: "ok" },
  );
  render(
    <Workspace
      {...props}
      hostPathSyntax={(host) => (host === owner ? "windows" : "posix")}
    />,
  );
  const trigger = await screen.findByRole("button", { name: "切换终端目录" });
  for (const [label, cwd] of [
    [/工作区主目录/, project.path],
    [/返回上一目录/, terminal.cwd!],
  ] as const) {
    fireEvent.click(trigger);
    fireEvent.click(await screen.findByRole("menuitem", { name: label }));
    await waitFor(() =>
      expect(mocks.request).toHaveBeenCalledWith(owner, {
        method: "write_terminal",
        terminal_id: terminal.id,
        only_if_idle: true,
        data: Array.from(
          new TextEncoder().encode(`Set-Location -LiteralPath '${cwd}'\r`),
        ),
      }),
    );
  }
});

it("switches idle terminal directory via topbar menu, persists recent directories, and spawns a new tab automatically when foreground_busy is true", async () => {
  const { recordTerminalDirectory } =
    await import("./terminalDirectoryHistory");
  recordTerminalDirectory("local", project.id, "/tmp/logs");
  recordTerminalDirectory("local", project.id, "/one/benchmarks/game-policy");

  const agentWt = "/one/.oh-my-code/worktree/continue/feat-dir";
  let nextBusy: boolean | undefined = false;
  let rejectNextIdleWrite = false;
  const liveTerminals = new Map<string, TerminalInfo>();
  mocks.request.mockImplementation(async (_host: string, req: Request) => {
    if (req.method === "terminals") {
      return {
        kind: "terminals",
        terminals: [...liveTerminals.values()].filter(
          (t) => t.project_id === req.project_id,
        ),
      };
    }
    if (req.method === "terminal_workdir") {
      return {
        kind: "terminal_workdir",
        project_cwd: project.path,
        agent_cwd: agentWt,
      };
    }
    if (req.method === "create_terminal") {
      const created: TerminalInfo = {
        id: req.terminal_id,
        project_id: req.project_id,
        title: "zsh",
        exited: false,
        exit_code: null,
        cwd: req.cwd ?? agentWt,
        foreground_busy: nextBusy,
      };
      liveTerminals.set(created.id, created);
      return {
        kind: "terminal",
        terminal: created,
      };
    }
    if (req.method === "write_terminal" && rejectNextIdleWrite) {
      rejectNextIdleWrite = false;
      throw new Error("TERMINAL_FOREGROUND_BUSY: 终端当前正在运行前台程序");
    }
    return { kind: "ok" };
  });

  render(<Workspace {...props} sessionId="sess-dir" />);
  await act(async () => {});
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "终端" }));
  });
  const initialId = [...liveTerminals.keys()][0]!;

  const trigger = await screen.findByRole("button", { name: "切换终端目录" });
  expect(trigger.textContent).toContain("continue/feat-dir");

  await act(async () => {
    fireEvent.click(trigger);
  });
  const menu = await screen.findByRole("menu", { name: "切换终端目录" });
  expect(menu.textContent).toContain("工作区主目录");
  expect(menu.textContent).toContain("Agent 工作目录");
  expect(menu.textContent).toContain("最近目录 · 2");
  expect(menu.textContent).toContain("logs");

  // Idle terminal: clicking Workspace Root writes safe cd with only_if_idle=true
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: /工作区主目录/ }));
  });
  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "write_terminal",
      terminal_id: initialId,
      only_if_idle: true,
      data: Array.from(new TextEncoder().encode("\x05\x15cd -- '/one'\r")),
    }),
  );

  // Foreground program starts AFTER menu opens (cached tab state still says idle):
  // selecting a directory re-checks live Host `terminals` and spawns a new tab instead of sending keystrokes.
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "切换终端目录" }));
  });
  liveTerminals.set(initialId, {
    ...liveTerminals.get(initialId)!,
    foreground_busy: true,
  });
  const writeCountBeforeLateBusy = mocks.request.mock.calls.filter(
    ([, r]) => r.method === "write_terminal",
  ).length;
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: /logs/ }));
  });
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "write_terminal"),
  ).toHaveLength(writeCountBeforeLateBusy);
  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "create_terminal",
      cwd: "/tmp/logs",
    }),
  );

  // TOCTOU race: `terminals` reports idle (`false`), then a foreground job starts right before `write_terminal`:
  // server rejects `only_if_idle: true` with `TERMINAL_FOREGROUND_BUSY:` and Workspace spawns a fresh tab cleanly.
  rejectNextIdleWrite = true;
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "切换终端目录" }));
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: /game-policy/ }));
  });
  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "create_terminal",
      cwd: "/one/benchmarks/game-policy",
    }),
  );

  // Legacy/unconfirmed Host (`foreground_busy: undefined`) never injects cd keystrokes into an unconfirmed PTY.
  nextBusy = undefined;
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "切换终端目录" }));
  });
  await act(async () => {
    fireEvent.click(
      screen.getByRole("button", { name: "在 Agent 工作目录新建终端" }),
    );
  });
  const writeCountBeforeUnconfirmed = mocks.request.mock.calls.filter(
    ([, r]) => r.method === "write_terminal",
  ).length;
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "切换终端目录" }));
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: /工作区主目录/ }));
  });
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "write_terminal"),
  ).toHaveLength(writeCountBeforeUnconfirmed);
  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "create_terminal",
      cwd: "/one",
    }),
  );
});

it("resolves Agent working directory against the owning Side Chat session rather than the main conversation", async () => {
  const mainWt = "/one/.oh-my-code/worktree/continue/main-wt";
  const sideWt = "/one/.oh-my-code/worktree/continue/side-wt";
  const liveTerminals = new Map<string, TerminalInfo>();

  mocks.request.mockImplementation(async (_host: string, req: Request) => {
    if (req.method === "terminals") {
      return { kind: "terminals", terminals: [...liveTerminals.values()] };
    }
    if (req.method === "terminal_workdir") {
      return {
        kind: "terminal_workdir",
        project_cwd: project.path,
        agent_cwd:
          req.session_id && req.session_id !== "main-sess" ? sideWt : mainWt,
      };
    }
    if (req.method === "create_terminal") {
      const created: TerminalInfo = {
        id: req.terminal_id,
        project_id: req.project_id,
        title: "zsh",
        exited: false,
        exit_code: null,
        cwd: req.cwd ?? project.path,
        foreground_busy: false,
      };
      liveTerminals.set(created.id, created);
      return { kind: "terminal", terminal: created };
    }
    return { kind: "ok" };
  });

  render(
    <Workspace
      {...props}
      sessionId="main-sess"
      canOpenSideChat
      renderSideChat={(tab) => <div>Side {tab.id}</div>}
    />,
  );
  await act(async () => {});

  // Open a Side Chat tab first, then add a Terminal tab while Side Chat is active.
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "侧边聊天" }));
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "添加工作区标签" }));
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: /终端/ }));
  });

  const createCall = mocks.request.mock.calls.find(
    ([, r]) => r.method === "create_terminal",
  )?.[1] as Extract<Request, { method: "create_terminal" }>;
  expect(createCall.session_id).toBeTruthy();
  expect(createCall.session_id).not.toBe("main-sess");

  await act(async () => {
    fireEvent.click(
      await screen.findByRole("button", { name: "切换终端目录" }),
    );
  });

  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "terminal_workdir",
      project_id: project.id,
      session_id: createCall.session_id,
    }),
  );
  const menu = await screen.findByRole("menu", { name: "切换终端目录" });
  expect(menu.textContent).toContain("continue/side-wt");
  expect(menu.textContent).not.toContain("continue/main-wt");
});

it("surfaces an explicit notice when a legacy Host ignores create_terminal.cwd and opens the default root", async () => {
  const { recordTerminalDirectory } =
    await import("./terminalDirectoryHistory");
  recordTerminalDirectory("local", project.id, "/one/logs");

  const liveTerminals = new Map<string, TerminalInfo>();
  mocks.request.mockImplementation(async (_host: string, req: Request) => {
    if (req.method === "terminals") {
      return { kind: "terminals", terminals: [...liveTerminals.values()] };
    }
    if (req.method === "create_terminal") {
      // Simulate an older Host that ignores `req.cwd` and omits `foreground_busy`.
      const created: TerminalInfo = {
        id: req.terminal_id,
        project_id: req.project_id,
        title: "sh",
        exited: false,
        exit_code: null,
        cwd: "/one",
      };
      liveTerminals.set(created.id, created);
      return { kind: "terminal", terminal: created };
    }
    return { kind: "ok" };
  });

  render(<Workspace {...props} sessionId="legacy-host-sess" />);
  await act(async () => {});
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "终端" }));
  });
  await act(async () => {
    fireEvent.click(
      await screen.findByRole("button", { name: "切换终端目录" }),
    );
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: /logs/ }));
  });

  expect(mocks.request).toHaveBeenCalledWith(
    "local",
    expect.objectContaining({
      method: "create_terminal",
      cwd: "/one/logs",
    }),
  );
  // Trigger reflects actual `/one` directory (`one`) rather than falsely claiming `logs`, and StatusCenter notifies user.
  expect(
    screen.getByRole("button", { name: "切换终端目录" }).textContent,
  ).toContain("one");
  fireEvent.click(screen.getByRole("button", { name: /^状态提示（/ }));
  expect(
    screen.getByRole("dialog", { name: "状态提示" }).textContent,
  ).toContain("未切换到目标目录 /one/logs（实际目录：/one）");
});

it("evicts abandoned empty draft workspaces and caps idle mounted pages while restoring evicted tabs", async () => {
  const view = render(<Workspace {...props} workspaceId="draft:0" />);
  await act(async () => {});
  for (let index = 1; index <= 20; index += 1) {
    view.rerender(<Workspace {...props} workspaceId={`draft:${index}`} />);
    await act(async () => {});
  }
  expect(view.container.querySelectorAll(".workspace-page")).toHaveLength(1);

  const sideId = crypto.randomUUID();
  const evictedWorkspace = "ws-evicted-with-draft-side";
  updateWorkspace(evictedWorkspace, {
    tabs: [
      { id: "files", kind: "files", file: "README.md" },
      { id: `sideChat:${sideId}`, kind: "sideChat", draft: true },
    ],
    current: `sideChat:${sideId}`,
    visible: true,
  });
  const totalIdle = MAX_RETAINED_IDLE_WORKSPACE_PAGES + 4;
  for (let index = 0; index < totalIdle; index += 1) {
    updateWorkspace(`ws-idle-${index}`, {
      tabs: [{ id: "files", kind: "files", file: `file-${index}.ts` }],
      current: "files",
      visible: true,
    });
  }

  const renderSideChat = vi.fn((tab: { id: string }, active: boolean) => (
    <div data-testid={`side-${tab.id}`} data-active={String(active)}>
      Restored draft side chat
    </div>
  ));
  view.rerender(
    <Workspace
      {...props}
      workspaceId={evictedWorkspace}
      canOpenSideChat
      renderSideChat={renderSideChat}
    />,
  );
  await act(async () => {});

  for (let index = 0; index < totalIdle; index += 1) {
    view.rerender(
      <Workspace
        {...props}
        workspaceId={`ws-idle-${index}`}
        canOpenSideChat
        renderSideChat={renderSideChat}
      />,
    );
    await act(async () => {});
  }
  // Only the active workspace plus the bounded MRU idle window stay mounted.
  expect(view.container.querySelectorAll(".workspace-page")).toHaveLength(
    1 + MAX_RETAINED_IDLE_WORKSPACE_PAGES,
  );

  // Switching back to the evicted conversation restores every persisted tab and draft side chat.
  view.rerender(
    <Workspace
      {...props}
      workspaceId={evictedWorkspace}
      canOpenSideChat
      renderSideChat={renderSideChat}
    />,
  );
  await act(async () => {});
  expect(screen.getAllByRole("tab")).toHaveLength(2);
  expect(screen.getByText("Restored draft side chat")).toBeTruthy();
});
