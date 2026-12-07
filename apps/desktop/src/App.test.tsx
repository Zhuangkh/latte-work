// @vitest-environment jsdom
import type { DraftStore } from "./drafts";
import type { ReactNode } from "react";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "./App";
import type { Workbench } from "./useWorkbench";
import type { SidebarPreview } from "./useSidebarPreview";
const mocks = vi.hoisted(() => ({
  state: {} as Workbench,
  drafts: undefined as DraftStore | undefined,
  openConversationFile: undefined as ((path: string) => void) | undefined,
  workspaceSideChat: vi.fn(),
  queuedPredictionCapture: undefined as
    Workbench["captureQueuedPredictionRetirement"] | undefined,
}));
vi.mock("./useWorkbench", () => ({ useWorkbench: () => mocks.state }));
vi.mock("./appLifecycle", () => ({ useAppLifecycle: () => {} }));
vi.mock("./useSubagents", () => ({
  useSubagents: () => ({ tasks: [], loading: false, error: "" }),
}));
vi.mock("./Sidebar", () => ({
  Sidebar: ({
    statusCenter,
    preview,
  }: {
    statusCenter: ReactNode;
    preview: SidebarPreview;
  }) => (
    <aside
      id="project-sidebar"
      hidden={!mocks.state.sidebarOpen && !preview.visible}
      ref={preview.panel}
      {...preview.panelProps}
    >
      <div className="window-drag">{statusCenter}</div>
      <button>侧栏项目</button>
    </aside>
  ),
}));
vi.mock("./Conversation", () => ({
  Conversation: ({
    drafts,
    openFile,
    captureQueuedPredictionRetirement,
  }: {
    drafts: DraftStore;
    openFile?: (path: string) => void;
    captureQueuedPredictionRetirement?: Workbench["captureQueuedPredictionRetirement"];
  }) => {
    mocks.drafts = drafts;
    mocks.openConversationFile = openFile;
    mocks.queuedPredictionCapture = captureQueuedPredictionRetirement;
    return null;
  },
}));
vi.mock("./TaskOverview", () => ({ TaskOverview: () => null }));
vi.mock("./Workspace", () => ({
  Workspace: ({
    statusCenter,
    conversationActions,
    canOpenSideChat,
  }: {
    statusCenter: ReactNode;
    conversationActions: ReactNode;
    canOpenSideChat?: boolean;
  }) => {
    mocks.workspaceSideChat(canOpenSideChat);
    return mocks.state.panel && mocks.state.workspace.expanded ? (
      <header data-testid="merged-header">
        {statusCenter}
        {conversationActions}
      </header>
    ) : null;
  },
}));
vi.mock("./SkillsPage", () => ({
  SkillsPage: ({
    active,
    controls,
    onClose,
    onCreate,
  }: {
    onCreate: (hostId: string) => void;
    active: boolean;
    controls: ReactNode;
    onClose: () => void;
  }) => (
    <main aria-label="技能管理" hidden={!active}>
      {controls}
      <button onClick={onClose}>返回对话</button>
      <button onClick={() => onCreate("remote")}>创建技能</button>
    </main>
  ),
}));
vi.mock("./SettingsPage", () => ({ SettingsPage: () => null }));
vi.mock("./HostDialogs", () => ({ HostDialogs: () => null }));
vi.mock("./SshPasswordDialog", () => ({ SshPasswordDialog: () => null }));
beforeEach(() => {
  mocks.state = {
    hosts: [
      { id: "local", name: "本机" },
      { id: "remote", name: "Devbox" },
    ],
    hostId: "local",
    host: { id: "local", name: "本机" },
    connected: true,
    hostSupportsTerminal: () => true,
    hostSupportsUndo: () => true,
    connecting: false,
    composerPrediction: null,
    setPredictionVisible: vi.fn(),
    hostErrors: { remote: "SSH 连接已关闭" },
    hostConnectionStatus: (id: string) =>
      id === "local" ? "connected" : "failed",
    events: [],
    projects: [],
    sessions: [],
    projectId: "",
    sessionId: "",
    workspaceId: "test",
    historyScope: "test",
    workspace: {
      expanded: false,
      conversationActive: true,
      current: "files",
      tabs: [],
    },
    error: "",
    setError: vi.fn(),
    refreshHost: vi.fn(),
    sidebarOpen: true,
    toggleSidebar: vi.fn(),
    panel: false,
    setPanel: vi.fn(),
    modal: null,
    setModal: vi.fn(),
    setSettingsTab: vi.fn(),
    leftWidth: 260,
    rightWidth: 480,
  } as unknown as Workbench;
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});
it("routes the Workbench queue retirement capture factory to Conversation", () => {
  const capture = vi.fn(() => vi.fn());
  mocks.state = { ...mocks.state, captureQueuedPredictionRetirement: capture };
  render(<App />);
  expect(mocks.queuedPredictionCapture).toBe(capture);
});
it("offers Claude side chat through the workspace without adding a title bar button", () => {
  mocks.state = {
    ...mocks.state,
    session: {
      id: "main",
      agent: "claude",
      native_id: "native",
      archived: false,
    } as Workbench["session"],
    supportsSideChat: true,
    supportsClaudeSideChat: false,
    agentSessionState: vi.fn(),
    agentSessionTransitions: {},
  };
  const view = render(<App />);
  expect(mocks.workspaceSideChat).toHaveBeenLastCalledWith(false);
  mocks.state = { ...mocks.state, supportsClaudeSideChat: true };
  view.rerender(<App />);
  expect(mocks.workspaceSideChat).toHaveBeenLastCalledWith(true);
  expect(screen.queryByRole("button", { name: "打开侧边聊天" })).toBeNull();
});
it("keeps one status entry accessible with the sidebar collapsed and when the workspace is merged", () => {
  const view = render(<App />);
  expect(screen.getAllByRole("button", { name: "状态提示（1）" })).toHaveLength(
    1,
  );
  expect(
    screen.getByRole("button", { name: "状态提示（1）" }).closest("aside")?.id,
  ).toBe("project-sidebar");
  expect(
    document.querySelector(".topbar-actions .status-center-trigger"),
  ).toBeNull();
  expect(screen.queryByText("本机")).toBeNull();
  expect(screen.queryByText("SSH 连接已关闭")).toBeNull();
  expect(screen.getAllByRole("button", { name: "当前对话操作" })).toHaveLength(
    1,
  );
  expect(document.querySelectorAll(".topbar .titlebar-divider")).toHaveLength(
    1,
  );
  mocks.state = { ...mocks.state, sidebarOpen: false };
  view.rerender(<App />);
  expect(document.querySelectorAll(".topbar .titlebar-divider")).toHaveLength(
    2,
  );
  expect(screen.getAllByRole("button", { name: "状态提示（1）" })).toHaveLength(
    1,
  );
  expect(
    screen
      .getByRole("button", { name: "状态提示（1）" })
      .closest(".topbar-controls"),
  ).toBeTruthy();
  expect(
    within(document.querySelector(".topbar-controls")!).getAllByRole("button"),
  ).toEqual([
    screen.getByRole("button", { name: "状态提示（1）" }),
    screen.getByRole("button", { name: "展开侧栏" }),
    screen.getByRole("button", { name: "新对话" }),
  ]);
  mocks.state = {
    ...mocks.state,
    panel: true,
    workspace: { ...mocks.state.workspace, expanded: true },
  };
  view.rerender(<App />);
  expect(screen.getAllByRole("button", { name: "状态提示（1）" })).toHaveLength(
    1,
  );
  expect(
    within(screen.getByTestId("merged-header")).getByRole("button", {
      name: "状态提示（1）",
    }),
  ).toBeTruthy();
  expect(screen.getAllByRole("button", { name: "当前对话操作" })).toHaveLength(
    1,
  );
  expect(
    within(screen.getByTestId("merged-header")).getByRole("button", {
      name: "当前对话操作",
    }),
  ).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  expect(screen.getByText("Devbox 暂时无法连接")).toBeTruthy();
  fireEvent.keyDown(window, { key: "Escape" });
  mocks.state = { ...mocks.state, sidebarOpen: true };
  view.rerender(<App />);
  expect(screen.getAllByRole("button", { name: "状态提示（1）" })).toHaveLength(
    1,
  );
  expect(
    screen.getByRole("button", { name: "状态提示（1）" }).closest("aside")?.id,
  ).toBe("project-sidebar");
});
it("keeps a hovered sidebar visible while interacting with its status popover", () => {
  vi.useFakeTimers();
  mocks.state = { ...mocks.state, sidebarOpen: false };
  render(<App />);
  const trigger = screen.getByRole("button", { name: "展开侧栏" });
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  act(() => vi.advanceTimersByTime(200));
  const sidebar = document.getElementById("project-sidebar")!;
  expect(sidebar.hidden).toBe(false);
  expect(
    document.querySelector(".topbar-controls .titlebar-control-slot"),
  ).toBeTruthy();
  fireEvent.click(
    within(sidebar).getByRole("button", { name: "状态提示（1）" }),
  );
  const panel = screen.getByRole("dialog", { name: "状态提示" });
  fireEvent.pointerLeave(trigger);
  fireEvent.pointerLeave(sidebar);
  fireEvent.pointerDown(within(panel).getByText("Devbox 暂时无法连接"));
  act(() => vi.advanceTimersByTime(200));
  expect(sidebar.hidden).toBe(false);
  expect(screen.getByRole("dialog", { name: "状态提示" })).toBe(panel);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(document.activeElement).toBe(
    within(sidebar).getByRole("button", { name: "状态提示（1）" }),
  );
  act(() => screen.getByRole("button", { name: "新对话" }).focus());
  act(() => vi.advanceTimersByTime(200));
  expect(sidebar.hidden).toBe(true);
  expect(screen.getAllByRole("button", { name: "状态提示（1）" })).toHaveLength(
    1,
  );
  expect(mocks.state.refreshHost).not.toHaveBeenCalled();
});
it("clears a background host failure after recovery and only reconnects on an explicit click", async () => {
  const view = render(<App />);
  expect(mocks.state.refreshHost).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "重新连接" })),
  );
  expect(mocks.state.refreshHost).toHaveBeenCalledWith(mocks.state.hosts[1]);
  mocks.state = {
    ...mocks.state,
    hostErrors: {},
    hostConnectionStatus: () => "connected",
  };
  view.rerender(<App />);
  expect(screen.getByRole("button", { name: "状态提示" })).toBeTruthy();
  expect(screen.queryByText("SSH 连接已关闭")).toBeNull();
  expect(screen.getByRole("dialog").textContent).toContain("当前没有状态提示");
});

it("shows Skills in the main content area while preserving the sidebar and hiding conversation/workspace", () => {
  mocks.state = {
    ...mocks.state,
    modal: "skills",
    panel: true,
    workspace: { ...mocks.state.workspace, expanded: true },
  };
  const view = render(<App />);
  expect(screen.getByRole("main", { name: "技能管理" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "侧栏项目" })).toBeTruthy();
  expect(document.getElementById("conversation-panel")?.hidden).toBe(true);
  expect(document.querySelector(".app.workspace-visible")).toBeNull();
  expect(screen.queryByRole("tablist", { name: "设置分类" })).toBeNull();
  mocks.state = { ...mocks.state, modal: null };
  view.rerender(<App />);
  expect(screen.queryByRole("main", { name: "技能管理" })).toBeNull();
  expect(document.getElementById("conversation-panel")?.hidden).toBe(false);
});

it("opens a creator draft on the requested host and preserves unsent text without sending", async () => {
  mocks.state.modal = "skills";
  mocks.state.createSession = vi.fn().mockResolvedValue(undefined);
  mocks.state.selectProject = vi.fn();
  render(<App />);
  mocks.drafts!.update("new-task", { text: "保留已有草稿" });
  fireEvent.click(screen.getByRole("button", { name: "创建技能" }));
  await act(async () => {
    await Promise.resolve();
  });
  expect(mocks.state.createSession).toHaveBeenCalledWith(undefined, "remote");
  expect(mocks.state.selectProject).not.toHaveBeenCalled();
  expect(mocks.drafts!.get("new-task")).toMatchObject({
    text: "保留已有草稿",
    skillCreator: true,
  });
});

it("requests Markdown preview mode only when opening Markdown files from the conversation", async () => {
  const { readWorkspace } = await import("./workspaceState");
  const workspaceId = crypto.randomUUID();
  mocks.state = { ...mocks.state, workspaceId };
  render(<App />);
  act(() => mocks.openConversationFile?.("docs/Spec.MD"));
  const mdTab = readWorkspace(workspaceId).tabs.find(
    (tab) => tab.id === "files",
  );
  expect(mdTab).toMatchObject({
    kind: "files",
    file: "docs/Spec.MD",
  });
  expect(
    mdTab?.kind === "files" ? typeof mdTab.markdownPreviewRequest : "none",
  ).toBe("number");

  act(() => mocks.openConversationFile?.("src/lib.rs"));
  const codeTab = readWorkspace(workspaceId).tabs.find(
    (tab) => tab.id === "files",
  );
  expect(codeTab).toMatchObject({
    kind: "files",
    file: "src/lib.rs",
  });
  expect(
    codeTab?.kind === "files" ? codeTab.markdownPreviewRequest : undefined,
  ).toBeUndefined();
});

it("hides the main topbar workspace toggle when the right workspace panel is open", () => {
  const view = render(<App />);
  const expandBtn = screen.getByRole("button", { name: "展开工作区" });
  expect(expandBtn.closest(".topbar-actions")).toBeTruthy();
  expect(document.querySelectorAll(".topbar .titlebar-divider")).toHaveLength(
    1,
  );
  fireEvent.click(expandBtn);
  expect(mocks.state.setPanel).toHaveBeenCalledWith(true);

  mocks.state = { ...mocks.state, panel: true };
  view.rerender(<App />);
  expect(
    within(document.querySelector(".topbar-actions")!).queryByRole("button", {
      name: /工作区/,
    }),
  ).toBeNull();
  expect(document.querySelectorAll(".topbar .titlebar-divider")).toHaveLength(
    0,
  );
});
