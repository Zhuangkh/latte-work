// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  within,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { renderWithStatus as render } from "./test/renderWithStatus";
import { Sidebar } from "./Sidebar";
import { useState } from "react";
import { SidebarToggle } from "./SidebarToggle";
import type { Workbench } from "./useWorkbench";
import type {
  Request as ProtocolRequest,
  Response as ProtocolResponse,
  Session,
} from "./protocol";
import {
  HOST_SESSION_STATES_EVENT,
  SESSION_STATES_RESET_LIMIT,
} from "./sessionStateSync";
import { projectOrderKey } from "./projectOrder";
const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({ request: mocks.request, message: String }));
const session = (status: Session["status"], unread = false): Session => ({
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
});
const state = (sessions: Session[]) =>
  ({
    hosts: [{ id: "local", name: "Local" }],
    hostId: "local",
    connected: true,
    projects: [{ hostId: "local", id: "p", name: "Project", path: "/repo" }],
    projectId: "p",
    sessions,
    sessionId: "s",
    pinned: [],
    hostErrors: {},
    sidebarOpen: true,
    showArchived: false,
    openSession: vi.fn(),
  }) as unknown as Workbench;
const historySessions = (count: number, prefix: string, projectId = "p") =>
  Array.from({ length: count }, (_, i) => ({
    ...session("completed"),
    id: `${prefix}-${i + 1}`,
    title: `${prefix} ${i + 1}`,
    project_id: projectId,
  }));
beforeEach(() => {
  localStorage.clear();
  // Existing cases isolate project/pinned rows; recent navigation is covered below.
  localStorage.setItem(
    "continue.sidebar-sections.v1",
    JSON.stringify({ recent: false }),
  );
  vi.clearAllMocks();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});
it("never opens the sidebar on hover and toggles cleanly on explicit click", () => {
  vi.useFakeTimers();
  function ToggleableSidebar() {
    const [open, setOpen] = useState(false);
    const toggle = () => setOpen((old) => !old);
    return (
      <>
        {!open && <SidebarToggle toggle={toggle} />}
        <Sidebar
          state={{
            ...state([session("completed")]),
            sidebarOpen: open,
            toggleSidebar: toggle,
          }}
        />
      </>
    );
  }
  render(<ToggleableSidebar />);
  const trigger = screen.getByRole("button", { name: "展开侧栏" });
  fireEvent.pointerEnter(trigger);
  act(() => vi.advanceTimersByTime(500));
  const panel = document.getElementById("project-sidebar")!;
  expect(panel.hidden).toBe(true);
  expect(screen.queryByRole("button", { name: "固定侧栏" })).toBeNull();

  fireEvent.click(trigger);
  expect(panel.hidden).toBe(false);
  expect(screen.queryByRole("button", { name: "展开侧栏" })).toBeNull();
  const collapseBtn = screen.getByRole("button", { name: "收起侧栏" });
  expect(collapseBtn).toBeTruthy();

  fireEvent.click(collapseBtn);
  expect(panel.hidden).toBe(true);
  expect(screen.getByRole("button", { name: "展开侧栏" })).toBeTruthy();
});
it("shows five project conversations after filtering and lets the user reveal and collapse the rest", () => {
  const histories = historySessions(7, "History");
  const pinned = {
    ...session("completed"),
    id: "pinned",
    title: "Pinned history",
    pinned_at: 1,
    hostId: "local",
  };
  const cachedPin = {
    ...session("completed"),
    id: "cached-pin",
    title: "Cached pin",
    hostId: "local",
  };
  const props = {
    ...state([
      { ...session("completed"), title: "Archived history", archived: true },
      pinned,
      cachedPin,
      ...histories,
    ]),
    pinned: [pinned, { ...cachedPin, pinned_at: 1 }],
  };
  const view = render(<Sidebar state={props} />);
  const project = screen.getByRole("button", { name: "Project" });
  const list = within(document.getElementById("sessions-local:p")!);
  expect(list.getAllByRole("button", { name: /^History \d$/ })).toHaveLength(5);
  expect(list.queryByRole("button", { name: "Archived history" })).toBeNull();
  expect(list.queryByRole("button", { name: "Pinned history" })).toBeNull();
  expect(list.queryByRole("button", { name: "Cached pin" })).toBeNull();
  expect(list.queryByRole("button", { name: "History 6" })).toBeNull();
  const more = list.getByRole("button", { name: "展开显示 Project 的对话" });
  expect(more.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(more);
  expect(list.getAllByRole("button", { name: /^History \d$/ })).toHaveLength(7);
  expect(props.openSession).not.toHaveBeenCalled();
  fireEvent.click(list.getByRole("button", { name: "History 7" }));
  expect(props.openSession).toHaveBeenCalledWith({
    ...histories[6],
    hostId: "local",
  });
  fireEvent.click(project);
  fireEvent.click(project);
  expect(list.getAllByRole("button", { name: /^History \d$/ })).toHaveLength(7);
  fireEvent.click(
    list.getByRole("button", { name: "收起显示 Project 的对话" }),
  );
  expect(list.queryByRole("button", { name: "History 6" })).toBeNull();
  view.rerender(
    <Sidebar state={{ ...props, sessions: histories.slice(0, 5) }} />,
  );
  expect(
    list.queryByRole("button", { name: /显示 Project 的对话/ }),
  ).toBeNull();
});
it("keeps earlier projects expanded when selection moves or the recent section opens", async () => {
  const first = historySessions(2, "First");
  const second = historySessions(2, "Second", "other");
  const base = state(first);
  const props = {
    ...base,
    projects: [
      ...base.projects,
      { hostId: "local", id: "other", name: "Other", path: "/other" },
    ],
  };
  mocks.request.mockImplementation(async (_host, req) =>
    req.method === "recent_sessions"
      ? { kind: "recent_sessions", sessions: [], next: null }
      : {
          kind: "sessions",
          sessions: req.project_id === "other" ? second : first,
        },
  );
  const view = render(<Sidebar state={props} />);
  expect(
    screen
      .getByRole("button", { name: "Project" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
  view.rerender(
    <Sidebar
      state={{
        ...props,
        projectId: "other",
        sessions: second,
        sessionId: second[0].id,
      }}
    />,
  );
  expect(
    screen
      .getByRole("button", { name: "Project" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
  expect(
    screen.getByRole("button", { name: "Other" }).getAttribute("aria-expanded"),
  ).toBe("true");
  expect(screen.getByRole("button", { name: "First 1" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Second 1" })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "最近" }));
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith(
      "local",
      expect.objectContaining({ method: "recent_sessions" }),
    ),
  );
  expect(
    screen
      .getByRole("button", { name: "Project" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
  expect(
    screen.getByRole("button", { name: "Other" }).getAttribute("aria-expanded"),
  ).toBe("true");
  expect(props.openSession).not.toHaveBeenCalled();
});
it("restores project folders by host after restart without opening the default project", async () => {
  const base = state([]);
  const props = {
    ...base,
    sessionId: "",
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Remote", ssh: "remote", server_path: null },
    ],
    isHostConnected: () => true,
    projects: [
      ...base.projects,
      { id: "p", hostId: "remote", name: "Remote project", path: "/remote" },
    ],
  };
  mocks.request.mockResolvedValue({
    kind: "sessions",
    sessions: historySessions(1, "Remote"),
  });
  const project = (name: string) => screen.getByRole("button", { name });
  const first = render(<Sidebar state={props} />);
  expect(project("Project").getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(project("Project"));
  fireEvent.click(project("Project"));
  fireEvent.click(project("Remote project"));
  await screen.findByRole("button", { name: "Remote 1" });
  first.unmount();

  const restarted = render(<Sidebar state={{ ...props, projects: [] }} />);
  restarted.rerender(
    <Sidebar state={{ ...props, projects: [...props.projects].reverse() }} />,
  );
  expect(project("Project").getAttribute("aria-expanded")).toBe("false");
  expect(project("Remote project").getAttribute("aria-expanded")).toBe("true");
  await screen.findByRole("button", { name: "Remote 1" });
  restarted.rerender(
    <Sidebar
      state={{ ...props, sessionId: "s", sessions: [session("completed")] }}
    />,
  );
  expect(project("Project").getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(project("Remote project"));
  restarted.unmount();

  render(<Sidebar state={props} />);
  expect(project("Project").getAttribute("aria-expanded")).toBe("false");
  expect(project("Remote project").getAttribute("aria-expanded")).toBe("false");
});
it("keeps reveal and manual collapse choices separate for projects with the same ID on different hosts", async () => {
  const local = historySessions(7, "Local");
  const remote = historySessions(6, "Remote");
  const base = state(local);
  const props = {
    ...base,
    isHostConnected: () => true,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Remote host", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      { hostId: "remote", id: "p", name: "Remote project", path: "/remote" },
    ],
  };
  mocks.request.mockImplementation(async (host) => ({
    kind: "sessions",
    sessions: host === "remote" ? remote : local,
  }));
  const view = render(<Sidebar state={props} />);
  fireEvent.click(
    screen.getByRole("button", { name: "展开显示 Project 的对话" }),
  );
  const remoteProject = screen.getByRole("button", { name: "Remote project" });
  fireEvent.click(remoteProject);
  await screen.findByRole("button", { name: "Remote 5" });
  expect(screen.getByRole("button", { name: "Local 7" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Remote 6" })).toBeNull();
  const switched = {
    ...props,
    hostId: "remote",
    projectId: "p",
    sessions: remote,
    sessionId: remote[0].id,
  };
  view.rerender(<Sidebar state={switched} />);
  expect(screen.getByRole("button", { name: "Local 7" })).toBeTruthy();
  expect(
    screen
      .getByRole("button", { name: "Project" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
  fireEvent.click(
    screen.getByRole("button", { name: "展开显示 Remote project 的对话" }),
  );
  expect(screen.getByRole("button", { name: "Remote 6" })).toBeTruthy();
  fireEvent.click(
    screen.getByRole("button", { name: "收起显示 Project 的对话" }),
  );
  expect(screen.queryByRole("button", { name: "Local 6" })).toBeNull();
  expect(screen.getByRole("button", { name: "Remote 6" })).toBeTruthy();
  fireEvent.click(remoteProject);
  view.rerender(<Sidebar state={props} />);
  view.rerender(<Sidebar state={switched} />);
  expect(remoteProject.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByRole("button", { name: "Remote 1" })).toBeNull();
  expect(props.openSession).not.toHaveBeenCalled();
});
it("distinguishes running, waiting and unread, and reflects folder expansion", () => {
  const { rerender } = render(
    <Sidebar state={state([session("running", true)])} />,
  );
  const project = screen.getByRole("button", { name: "Project" });
  expect(project.querySelector(".lucide-folder-open")).not.toBeNull();
  expect(screen.getByRole("img", { name: "执行中" })).toBeTruthy();
  expect(screen.queryByRole("img", { name: "未读" })).toBeNull();
  fireEvent.click(project);
  expect(project.querySelector(".lucide-folder")).not.toBeNull();
  expect(
    within(project).getByRole("img", { name: "项目中有对话执行中" }),
  ).toBeTruthy();
  fireEvent.click(project);
  rerender(<Sidebar state={state([session("waiting", true)])} />);
  expect(screen.getByRole("img", { name: "等待确认" })).toBeTruthy();
  rerender(<Sidebar state={state([session("completed", true)])} />);
  expect(screen.queryByRole("img", { name: "执行中" })).toBeNull();
  expect(screen.getByRole("img", { name: "未读" })).toBeTruthy();
  rerender(<Sidebar state={state([session("completed", false)])} />);
  expect(screen.queryByRole("img", { name: "未读" })).toBeNull();
});
it.each(["project", "pinned", "recent"])(
  "hides read failure badges in %s rows and shows new unread failures",
  async (list) => {
    const failed = session("failed", true);
    if (list === "recent")
      localStorage.setItem(
        "continue.sidebar-sections.v1",
        JSON.stringify({ recent: true }),
      );
    mocks.request.mockImplementation(async (_, request) =>
      request.method === "recent_sessions"
        ? {
            kind: "recent_sessions",
            sessions: [{ session: failed, updated_at: 1 }],
            next: null,
          }
        : { kind: "sessions", sessions: [] },
    );
    const props = (unread: boolean) => ({
      ...state([{ ...failed, unread }]),
      pinned: list === "pinned" ? [{ ...failed, unread, hostId: "local" }] : [],
    });
    const view = render(<Sidebar state={props(true)} />);
    const scope =
      list === "pinned"
        ? within(screen.getByRole("region", { name: "置顶会话" }))
        : list === "recent"
          ? within(screen.getByRole("region", { name: "最近对话" }))
          : screen;
    const row = await scope.findByRole("button", { name: "Task" });
    expect(within(row).getByRole("img", { name: "执行失败" })).toBeTruthy();
    view.rerender(<Sidebar state={props(false)} />);
    await waitFor(() =>
      expect(within(row).queryByRole("img", { name: "执行失败" })).toBeNull(),
    );
    expect(within(row).queryByRole("img", { name: "未读" })).toBeNull();
    view.rerender(<Sidebar state={props(true)} />);
    expect(within(row).getByRole("img", { name: "执行失败" })).toBeTruthy();
  },
);
it.each([
  ["running", "执行中"],
  ["waiting", "等待确认"],
  ["unknown", "状态待确认"],
] as const)("keeps %s status visible even when read", (status, label) => {
  render(<Sidebar state={state([session(status, false)])} />);
  expect(screen.getByRole("img", { name: label })).toBeTruthy();
});
it("opens recent history across projects and hosts without selecting on startup", async () => {
  localStorage.clear();
  const base = state([]);
  const remote = {
    ...session("completed"),
    id: "same",
    title: "Remote history",
    project_id: "remote-project",
  };
  mocks.request.mockImplementation(async (hostId, request) =>
    request.method === "recent_sessions"
      ? {
          kind: "recent_sessions",
          sessions: [
            {
              session:
                hostId === "local"
                  ? {
                      ...session("completed"),
                      id: "same",
                      title: "Local history",
                    }
                  : remote,
              updated_at: hostId === "local" ? 3 : 5,
            },
          ],
          next: null,
        }
      : { kind: "sessions", sessions: [] },
  );
  const props = {
    ...base,
    isHostConnected: () => true,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Remote", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      {
        hostId: "remote",
        id: "remote-project",
        name: "Remote project",
        path: "/remote",
      },
    ],
  };
  render(<Sidebar state={props} />);
  const recent = within(screen.getByRole("region", { name: "最近对话" }));
  await recent.findByRole("button", { name: "Remote history" });
  expect(
    recent
      .getAllByRole("button")
      .filter((button) => button.classList.contains("session-row"))
      .map((button) => button.textContent),
  ).toEqual(["Remote history", "Local history"]);
  expect(props.openSession).not.toHaveBeenCalled();
  fireEvent.click(recent.getByRole("button", { name: "Remote history" }));
  expect(props.openSession).toHaveBeenCalledWith(
    expect.objectContaining({
      id: "same",
      hostId: "remote",
      project_id: "remote-project",
    }),
  );
  expect(
    screen
      .getByRole("button", { name: "Remote project" })
      .getAttribute("aria-expanded"),
  ).toBe("false");
  fireEvent.click(recent.getByRole("button", { name: "最近" }));
  expect(recent.queryByRole("button", { name: "Remote history" })).toBeNull();
  expect(
    JSON.parse(localStorage.getItem("continue.sidebar-sections.v1")!).recent,
  ).toBe(false);
});
it("keeps loaded recent history visible through a failed refresh and retry", async () => {
  localStorage.clear();
  let fail = false;
  mocks.request.mockImplementation(async () => {
    if (fail) throw new Error("Host is offline");
    return {
      kind: "recent_sessions",
      sessions: [{ session: session("completed"), updated_at: 1 }],
      next: { updated_at: 1, id: "s" },
    };
  });
  render(<Sidebar state={state([])} />);
  const recent = within(screen.getByRole("region", { name: "最近对话" }));
  await recent.findByRole("button", { name: "Task" });
  fail = true;
  fireEvent.click(recent.getByRole("button", { name: "加载更早的对话" }));
  await screen.findByRole("button", { name: "状态提示（1）" });
  expect(recent.queryByText(/加载失败/)).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  expect(screen.getByText("Local 的更早记录未能加载")).toBeTruthy();
  expect(recent.getByRole("button", { name: "Task" })).toBeTruthy();
  expect(recent.queryByText("暂无历史对话")).toBeNull();
  fail = false;
  mocks.request.mockResolvedValue({
    kind: "recent_sessions",
    sessions: [{ session: session("completed"), updated_at: 1 }],
    next: null,
  });
  fireEvent.click(screen.getByRole("button", { name: "重试" }));
  await waitFor(() => expect(screen.queryByText("Host is offline")).toBeNull());
});
it("offers a working history action while the sidebar is collapsed", async () => {
  localStorage.clear();
  const props = { ...state([]), toggleSidebar: vi.fn() };
  mocks.request.mockRejectedValue(new Error("History read failed"));
  const view = render(<Sidebar state={props} />);
  fireEvent.click(await screen.findByRole("button", { name: "状态提示（1）" }));
  view.rerender(<Sidebar state={{ ...props, sidebarOpen: false }} />);
  const action = screen.getByRole("button", {
    name: "查看最近",
  }) as HTMLButtonElement;
  expect(action.disabled).toBe(false);
  fireEvent.click(action);
  expect(props.toggleSidebar).toHaveBeenCalledOnce();
  mocks.request.mockResolvedValue({
    kind: "recent_sessions",
    sessions: [],
    next: null,
  });
  view.rerender(<Sidebar state={props} />);
  await waitFor(() =>
    expect(screen.queryByText("Error: History read failed")).toBeNull(),
  );
});
it("waits for remote readiness and reads history immediately after connection succeeds", async () => {
  localStorage.clear();
  const base = state([]);
  let ready = false;
  const props = {
    ...base,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Devbox", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      { hostId: "remote", id: "rp", name: "Remote project", path: "/remote" },
    ],
    hostConnectionStatus: (id: string) =>
      id === "local" || ready
        ? ("connected" as const)
        : ("connecting" as const),
  };
  mocks.request.mockImplementation(async (host, req) => {
    if (req.method !== "recent_sessions")
      return { kind: "sessions", sessions: [] };
    if (host === "remote" && !ready) throw new Error("Host 未连接");
    return {
      kind: "recent_sessions",
      sessions:
        host === "remote"
          ? [
              {
                session: { ...session("completed"), project_id: "rp" },
                updated_at: 1,
              },
            ]
          : [],
      next: null,
    };
  });
  const view = render(<Sidebar state={props} />);
  await act(async () => {});
  expect(mocks.request.mock.calls.some(([host]) => host === "remote")).toBe(
    false,
  );
  const recent = within(screen.getByRole("region", { name: "最近对话" }));
  expect(recent.queryByText(/Devbox.*失败/)).toBeNull();
  expect(recent.queryByText("暂无历史对话")).toBeNull();
  ready = true;
  view.rerender(<Sidebar state={{ ...props }} />);
  const remoteRow = await recent.findByRole("button", { name: "Task" });
  expect(within(remoteRow).queryByRole("img", { name: "远程对话" })).toBeNull();
  expect(recent.queryByText(/失败/)).toBeNull();
  expect(props.openSession).not.toHaveBeenCalled();
});
it("shows remote connection states independently of history results and selection", async () => {
  const base = state([]);
  let connection: "connecting" | "connected" | "failed" = "connecting";
  const props = {
    ...base,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Devbox", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      { hostId: "remote", id: "rp", name: "Remote project", path: "/remote" },
      {
        hostId: "remote",
        id: "rp2",
        name: "Another remote project",
        path: "/remote2",
      },
    ],
    hostConnectionStatus: (id: string) =>
      id === "remote" ? connection : ("connected" as const),
  };
  mocks.request.mockResolvedValue({ kind: "sessions", sessions: [] });
  const view = render(<Sidebar state={props} />);
  expect(
    screen
      .getAllByRole("img", { name: "Devbox 正在连接" })
      .map((dot) => dot.dataset.state),
  ).toEqual(["connecting", "connecting"]);
  expect(
    within(screen.getByRole("button", { name: "Project" })).queryByRole("img", {
      name: /连接/,
    }),
  ).toBeNull();
  connection = "connected";
  view.rerender(<Sidebar state={{ ...props }} />);
  expect(
    screen
      .getAllByRole("img", { name: "Devbox 已连接" })
      .map((dot) => dot.dataset.state),
  ).toEqual(["connected", "connected"]);
  connection = "failed";
  view.rerender(
    <Sidebar state={{ ...props, hostErrors: { remote: "SSH 连接已关闭" } }} />,
  );
  expect(
    screen
      .getAllByRole("img", { name: "Devbox 连接失败" })
      .map((icon) => icon.querySelector("title")!.textContent),
  ).toEqual([
    "远程项目 · Devbox · 连接失败：SSH 连接已关闭",
    "远程项目 · Devbox · 连接失败：SSH 连接已关闭",
  ]);
  connection = "connected";
  view.rerender(<Sidebar state={{ ...props }} />);
  expect(screen.queryByRole("img", { name: "Devbox 连接失败" })).toBeNull();
  expect(screen.getAllByRole("img", { name: "Devbox 已连接" })).toHaveLength(2);
  await act(async () => {});
});
it("explains unavailable legacy history without an ineffective retry while keeping the host connected", async () => {
  localStorage.clear();
  const base = state([]);
  const props = {
    ...base,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Devbox", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      { hostId: "remote", id: "rp", name: "Remote project", path: "/remote" },
    ],
    hostConnectionStatus: () => "connected" as const,
  };
  mocks.request.mockImplementation(async (host, req) => {
    if (req.method !== "recent_sessions")
      return { kind: "sessions", sessions: [] };
    if (host === "remote")
      throw new Error(
        "unknown variant `recent_sessions`, expected one of `hello`, `projects`, `sessions`",
      );
    return { kind: "recent_sessions", sessions: [], next: null };
  });
  const view = render(<Sidebar state={props} />);
  const recent = within(screen.getByRole("region", { name: "最近对话" }));
  await screen.findByRole("button", { name: "状态提示（1）" });
  expect(recent.queryByText(/完整历史暂不可用/)).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  const notice = screen.getByRole("dialog", { name: "状态提示" });
  expect(notice.textContent).toContain("Devbox 的完整历史暂不可用");

  expect(
    within(notice).getByText(/连接正常，仍可从项目列表打开对话/),
  ).toBeTruthy();
  expect(within(notice).getByText(/重新连接后会自动显示/)).toBeTruthy();
  expect(recent.queryByRole("button", { name: /重试/ })).toBeNull();
  expect(recent.queryByText(/Server 需更新/)).toBeNull();
  expect(recent.queryByText(/加载失败/)).toBeNull();
  expect(recent.queryByText("暂无历史对话")).toBeNull();
  expect(screen.getByRole("img", { name: "Devbox 已连接" }).dataset.state).toBe(
    "connected",
  );
  expect(props.openSession).not.toHaveBeenCalled();
  view.rerender(<Sidebar state={{ ...props, sidebarOpen: false }} />);
  expect(screen.getByText("Devbox 的完整历史暂不可用")).toBeTruthy();
});
it("refreshes collapsed background projects even while the current view rerenders", async () => {
  vi.useFakeTimers();
  const other = { hostId: "local", id: "other", name: "Other", path: "/other" };
  let status: Session["status"] = "running";
  mocks.request.mockImplementation(async () => ({
    kind: "sessions",
    sessions: [{ ...session(status, true), project_id: "other" }],
  }));
  const props = () => {
    const s = state([]);
    return { ...s, projects: [...s.projects, other] };
  };
  const view = render(<Sidebar state={props()} />);
  await act(async () => {});
  const project = screen.getByRole("button", { name: "Other" });
  expect(
    within(project).getByRole("img", { name: "项目中有对话执行中" }),
  ).toBeTruthy();
  status = "completed";
  for (let i = 0; i < 10; i++) {
    view.rerender(<Sidebar state={props()} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(500);
    });
  }
  expect(
    within(project).queryByRole("img", { name: "项目中有对话执行中" }),
  ).toBeNull();
  expect(
    within(project).getByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeTruthy();
  expect(mocks.request).toHaveBeenCalledTimes(2);
});

it("aggregates unread completions under collapsed projects with running and waiting priority", () => {
  const completed = session("completed", true);
  const running = { ...session("running"), id: "running" };
  const waiting = { ...session("waiting"), id: "waiting" };
  const view = render(<Sidebar state={state([completed])} />);
  const project = screen.getByRole("button", { name: "Project" });
  expect(
    within(project).queryByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeNull();
  fireEvent.click(project);
  expect(
    within(project).getByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeTruthy();
  view.rerender(<Sidebar state={state([completed, waiting, running])} />);
  expect(
    within(project).getByRole("img", { name: "项目中有对话执行中" }),
  ).toBeTruthy();
  expect(
    within(project).queryByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeNull();
  view.rerender(<Sidebar state={state([completed, waiting])} />);
  expect(
    within(project).getByRole("img", { name: "项目中有对话等待确认" }),
  ).toBeTruthy();
  view.rerender(<Sidebar state={state([completed])} />);
  expect(
    within(project).getByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeTruthy();
  view.rerender(<Sidebar state={state([{ ...completed, unread: false }])} />);
  expect(
    within(project).queryByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeNull();
  view.rerender(
    <Sidebar
      state={state([
        { ...completed, archived: true },
        { ...running, archived: true },
      ])}
    />,
  );
  expect(within(project).queryByRole("img", { name: /项目中有/ })).toBeNull();
});

it.each([
  ["running", "执行中"],
  ["waiting", "等待确认"],
  ["completed", "未读"],
] as const)(
  "keeps pinned %s activity only in the pinned row despite stale project metadata",
  (status, label) => {
    const pinned = { ...session(status, true), pinned_at: 1, hostId: "local" };
    const base = state([{ ...pinned, pinned_at: null }]);
    render(<Sidebar state={{ ...base, sessionId: "", pinned: [pinned] }} />);
    const project = screen.getByRole("button", { name: "Project" });
    expect(project.getAttribute("aria-expanded")).toBe("false");
    expect(within(project).queryByRole("img", { name: /项目中有/ })).toBeNull();
    expect(
      within(screen.getByRole("button", { name: "Task" })).getByRole("img", {
        name: label,
      }),
    ).toBeTruthy();
  },
);

it("updates collapsed project activity when conversations are pinned and unpinned", () => {
  const running = { ...session("running"), id: "running", title: "Running" };
  const waiting = { ...session("waiting"), id: "waiting", title: "Waiting" };
  const completed = session("completed", true);
  const base = { ...state([running, waiting, completed]), sessionId: "" };
  const view = render(<Sidebar state={base} />);
  const project = screen.getByRole("button", { name: "Project" });
  expect(
    within(project).getByRole("img", { name: "项目中有对话执行中" }),
  ).toBeTruthy();
  const pins = [{ ...running, pinned_at: 1, hostId: "local" }];
  view.rerender(<Sidebar state={{ ...base, pinned: pins }} />);
  expect(
    within(project).queryByRole("img", { name: "项目中有对话执行中" }),
  ).toBeNull();
  expect(
    within(project).getByRole("img", { name: "项目中有对话等待确认" }),
  ).toBeTruthy();
  pins.push({ ...waiting, pinned_at: 1, hostId: "local" });
  view.rerender(<Sidebar state={{ ...base, pinned: [...pins] }} />);
  expect(
    within(project).getByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeTruthy();
  view.rerender(
    <Sidebar
      state={{
        ...base,
        pinned: [...pins, { ...completed, pinned_at: 1, hostId: "local" }],
      }}
    />,
  );
  expect(within(project).queryByRole("img", { name: /项目中有/ })).toBeNull();
  view.rerender(<Sidebar state={{ ...base, pinned: [...pins] }} />);
  expect(
    within(project).getByRole("img", { name: "项目中有未读完成回复" }),
  ).toBeTruthy();
  view.rerender(<Sidebar state={base} />);
  expect(
    within(project).getByRole("img", { name: "项目中有对话执行中" }),
  ).toBeTruthy();
});

it("excludes pinned activity without suppressing same-id conversations on other hosts", async () => {
  const completed = {
    ...session("completed", true),
    pinned_at: 1,
    hostId: "local",
  };
  const base = state([]);
  const props = {
    ...base,
    sessionId: "",
    pinned: [completed],
    isHostConnected: () => true,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Remote", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      { id: "p", hostId: "remote", name: "Remote project", path: "/remote" },
    ],
  };
  mocks.request.mockResolvedValue({
    kind: "sessions",
    sessions: [session("running")],
  });
  render(<Sidebar state={props} />);
  const project = screen.getByRole("button", { name: "Project" });
  fireEvent.click(project);
  expect(within(project).queryByRole("img", { name: /项目中有/ })).toBeNull();
  await waitFor(() =>
    expect(
      within(screen.getByRole("button", { name: "Remote project" })).getByRole(
        "img",
        { name: "项目中有对话执行中" },
      ),
    ).toBeTruthy(),
  );
});
it("opens row menus without selecting a conversation and keeps the trigger marked open", () => {
  const s = state([session("running")]);
  render(<Sidebar state={s} />);
  const more = screen.getByRole("button", { name: "Task 的更多操作" });
  fireEvent.click(more);
  expect(s.openSession).not.toHaveBeenCalled();
  expect(more.getAttribute("aria-expanded")).toBe("true");
  expect(more.closest(".session-item")?.getAttribute("data-menu-open")).toBe(
    "true",
  );
  expect(screen.getByRole("menu", { name: "Task 会话操作" })).toBeTruthy();
  fireEvent.keyDown(document, { key: "Escape" });
  expect(more.getAttribute("aria-expanded")).toBe("false");
  const project = screen.getByRole("button", { name: "Project 的更多操作" });
  fireEvent.click(project);
  expect(project.getAttribute("aria-expanded")).toBe("true");
});
it("disables close until the live conversation is open and skips it with the keyboard", async () => {
  const base = state([{ ...session("completed"), agent_session_open: false }]);
  base.sessionAction = vi.fn().mockResolvedValue(undefined);
  const view = render(<Sidebar state={base} />);
  fireEvent.click(screen.getByRole("button", { name: "Task 的更多操作" }));
  const closeButton = () =>
    screen.getByRole("menuitem", { name: "关闭" }) as HTMLButtonElement;
  expect(closeButton().disabled).toBe(true);
  fireEvent.click(closeButton());
  expect(base.sessionAction).not.toHaveBeenCalled();
  fireEvent.keyDown(document, { key: "End" });
  fireEvent.keyDown(document, { key: "ArrowUp" });
  expect(document.activeElement).toBe(
    screen.getByRole("menuitem", { name: "复制…" }),
  );
  const opened = {
    ...base,
    sessions: [{ ...base.sessions[0], agent_session_open: true }],
  };
  view.rerender(<Sidebar state={opened} />);
  expect(closeButton().disabled).toBe(false);
  view.rerender(<Sidebar state={{ ...opened, connected: false }} />);
  expect(closeButton().disabled).toBe(true);
  expect(closeButton().title).toBe("会话状态待确认");
  view.rerender(
    <Sidebar state={{ ...opened, agentSessionState: () => "restoring" }} />,
  );
  expect(closeButton().disabled).toBe(true);
  view.rerender(<Sidebar state={base} />);
  expect(closeButton().disabled).toBe(true);
  view.rerender(<Sidebar state={opened} />);
  await act(async () => fireEvent.click(closeButton()));
  expect(base.sessionAction).toHaveBeenCalledExactlyOnceWith("local", {
    method: "close_agent_session",
    session_id: "s",
  });
});
it("uses the target host's latest state for a pinned conversation menu", async () => {
  const local = { ...session("completed"), agent_session_open: true };
  const remote = { ...local, hostId: "remote", agent_session_open: false };
  const base = {
    ...state([local]),
    pinned: [remote],
    isHostConnected: () => true,
    sessionAction: vi.fn().mockResolvedValue(undefined),
  };
  const view = render(<Sidebar state={base} />);
  fireEvent.click(
    screen.getAllByRole("button", { name: "Task 的更多操作" })[0],
  );
  const closeButton = () =>
    screen.getByRole("menuitem", { name: "关闭" }) as HTMLButtonElement;
  expect(closeButton().disabled).toBe(true);
  view.rerender(
    <Sidebar
      state={{ ...base, pinned: [{ ...remote, agent_session_open: true }] }}
    />,
  );
  expect(closeButton().disabled).toBe(false);
  await act(async () => fireEvent.click(closeButton()));
  expect(base.sessionAction).toHaveBeenCalledExactlyOnceWith("remote", {
    method: "close_agent_session",
    session_id: "s",
  });
});
it("scopes quick pin/archive actions and prevents archiving active tasks", async () => {
  const s = state([session("running")]);
  s.sessionAction = vi.fn().mockResolvedValue(undefined);
  mocks.request.mockResolvedValue({
    kind: "sessions",
    sessions: [session("running")],
  });
  render(<Sidebar state={s} />);
  fireEvent.click(screen.getByRole("button", { name: "归档 Task" }));
  expect(s.sessionAction).not.toHaveBeenCalled();
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "置顶 Task" })),
  );
  expect(s.sessionAction).toHaveBeenCalledWith("local", {
    method: "pin_session",
    session_id: "s",
    pinned: true,
  });
});
it("keeps archived chats and archive navigation out of project sections", () => {
  render(
    <Sidebar state={state([{ ...session("completed"), archived: true }])} />,
  );
  expect(screen.queryByText("Task")).toBeNull();
  expect(screen.queryByText(/已归档/)).toBeNull();
});

it("mutes empty projects and restores their emphasis when a conversation exists", () => {
  const view = render(<Sidebar state={state([])} />);
  const project = screen.getByRole("button", { name: "Project" });
  expect(project.closest(".project-heading")?.classList.contains("empty")).toBe(
    true,
  );
  view.rerender(<Sidebar state={state([session("completed")])} />);
  expect(project.closest(".project-heading")?.classList.contains("empty")).toBe(
    false,
  );
  const pinned = { ...session("completed"), pinned_at: 1, hostId: "local" };
  view.rerender(<Sidebar state={{ ...state([]), pinned: [pinned] }} />);
  expect(project.closest(".project-heading")?.classList.contains("empty")).toBe(
    false,
  );
  expect(screen.queryByText("还没有任务")).toBeNull();
});

it("shows pinned sessions only once and restores them under the project after unpinning", () => {
  const pinned = { ...session("completed"), pinned_at: 1 };
  const base = state([pinned]);
  const view = render(
    <Sidebar state={{ ...base, pinned: [{ ...pinned, hostId: "local" }] }} />,
  );
  expect(screen.getAllByText("Task")).toHaveLength(1);
  expect(
    within(screen.getByRole("region", { name: "置顶会话" })).getByText("Task"),
  ).toBeTruthy();
  expect(screen.queryByText("还没有任务")).toBeNull();
  view.rerender(<Sidebar state={state([session("completed")])} />);
  expect(screen.getAllByText("Task")).toHaveLength(1);
  expect(screen.queryByRole("region", { name: "置顶会话" })).toBeNull();
});

it.each(["local", "remote"])(
  "opening a pinned conversation on %s preserves project expansion even when recent is hidden",
  (targetHost) => {
    const pinned = {
      ...session("completed"),
      id: "pin",
      title: "Pinned task",
      project_id: "other",
      pinned_at: 1,
      hostId: targetHost,
    };
    const base = state([session("completed")]);
    const props = {
      ...base,
      isHostConnected: () => true,
      hosts: [
        ...base.hosts,
        { id: "remote", name: "Remote host", ssh: "remote", server_path: null },
      ],
      projects: [
        ...base.projects,
        { hostId: targetHost, id: "other", name: "Other", path: "/other" },
      ],
      pinned: [pinned],
    };
    mocks.request.mockResolvedValue({ kind: "sessions", sessions: [pinned] });
    const view = render(<Sidebar state={props} />);
    const origin = screen.getByRole("button", { name: "Project" });
    const target = screen.getByRole("button", { name: "Other" });
    expect(origin.getAttribute("aria-expanded")).toBe("true");
    expect(target.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(screen.getByRole("button", { name: "Pinned task" }));
    expect(props.openSession).toHaveBeenCalledWith(pinned);
    view.rerender(
      <Sidebar
        state={{
          ...props,
          hostId: targetHost,
          projectId: "other",
          sessionId: pinned.id,
          sessions: [pinned],
        }}
      />,
    );
    expect(target.getAttribute("aria-expanded")).toBe("false");
    expect(origin.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(target);
    expect(target.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Pinned task" }));
    expect(target.getAttribute("aria-expanded")).toBe("true");
  },
);

it("shows delayed history feedback only beside the selected conversation", () => {
  vi.useFakeTimers();
  const s = state([
    session("completed"),
    { ...session("completed"), id: "other", title: "Other task" },
  ]);
  const view = render(<Sidebar state={s} historyPending />);
  expect(screen.queryByLabelText("正在加载对话")).toBeNull();
  act(() => vi.advanceTimersByTime(300));
  const indicator = screen.getByLabelText("正在加载对话");
  expect(indicator.closest("button")?.textContent).toContain("Task");
  expect(screen.queryByText("正在加载")).toBeNull();
  act(() => vi.advanceTimersByTime(4700));
  expect(screen.queryByText("正在加载")).toBeNull();
  expect(within(indicator).getAllByRole("status")).toHaveLength(1);
  view.rerender(<Sidebar state={s} historyPending={false} />);
  expect(screen.queryByLabelText("正在加载对话")).toBeNull();
});

it.each(["opening", "restoring"] as const)(
  "merges %s and history feedback into one indicator on the right",
  (phase) => {
    vi.useFakeTimers();
    const s = state([session("running")]);
    s.agentSessionState = () => phase;
    render(<Sidebar state={s} historyPending />);
    const row = screen.getByRole("button", { name: "Task" });
    const expectSingleIndicator = () => {
      const indicator = within(row).getByRole("status");
      expect(indicator.closest(".row-status")).not.toBeNull();
      expect(row.querySelector(".session-agent-open")).toBeNull();
      expect(within(row).queryByRole("img", { name: "执行中" })).toBeNull();
      expect(row.textContent).toBe("Task");
    };
    expectSingleIndicator();
    act(() => vi.advanceTimersByTime(5000));
    expectSingleIndicator();
    expect(within(row).getByLabelText("正在加载对话")).toBeTruthy();
  },
);

it("shows live Agent evidence in hover information without a leading icon or an open request", () => {
  vi.useFakeTimers();
  const opened = { ...session("completed"), agent_session_open: true };
  const base = state([opened]);
  const view = render(<Sidebar state={base} />);
  const hover = (row: HTMLElement) => {
    fireEvent.mouseEnter(row);
    act(() => vi.advanceTimersByTime(350));
    return screen.getByRole("tooltip");
  };
  const row = screen.getByRole("button", { name: "Task" });
  expect(row.firstElementChild?.className).toBe("session-label");
  expect(screen.queryByRole("tooltip")).toBeNull();
  const info = hover(row);
  expect(within(info).getByText("Task")).toBeTruthy();
  expect(within(info).getByText("Project")).toBeTruthy();
  expect(within(info).getByText("Local · 已完成")).toBeTruthy();
  expect(within(info).getByText("已打开")).toBeTruthy();
  expect(base.openSession).not.toHaveBeenCalled();
  expect(mocks.request).not.toHaveBeenCalled();
  const pinned = { ...opened, pinned_at: 1, hostId: "local" };
  view.rerender(
    <Sidebar state={{ ...base, sessions: [pinned], pinned: [pinned] }} />,
  );
  const pinnedRow = within(
    screen.getByRole("region", { name: "置顶会话" }),
  ).getByRole("button", { name: "Task" });
  expect(within(hover(pinnedRow)).getByText("已打开")).toBeTruthy();
  view.rerender(
    <Sidebar
      state={state([{ ...session("running"), agent_session_open: false }])}
    />,
  );
  expect(
    within(hover(screen.getByRole("button", { name: "Task" }))).queryByText(
      "已打开",
    ),
  ).toBeNull();
  expect(screen.getByRole("img", { name: "执行中" })).toBeTruthy();
  view.rerender(<Sidebar state={{ ...base, connected: false }} />);
  const disconnected = hover(screen.getByRole("button", { name: "Task" }));
  expect(within(disconnected).queryByText("已打开")).toBeNull();
  expect(within(disconnected).getByText("会话状态待确认")).toBeTruthy();
  view.rerender(<Sidebar state={state([session("completed")])} />);
  expect(within(screen.getByRole("tooltip")).queryByText("已打开")).toBeNull();
});

it("keeps live session evidence scoped to its host and hides it after host disconnect", () => {
  vi.useFakeTimers();
  const remote = {
    ...session("completed"),
    pinned_at: 1,
    agent_session_open: true,
    hostId: "remote",
  };
  const base = state([]);
  const props = {
    ...base,
    hosts: [
      ...base.hosts,
      { id: "remote", name: "Remote", ssh: "remote", server_path: null },
    ],
    projects: [
      ...base.projects,
      { hostId: "remote", id: "p", name: "Remote project", path: "/remote" },
    ],
    pinned: [remote],
    isHostConnected: (id: string) => id === "remote",
  };
  const view = render(<Sidebar state={props} />);
  fireEvent.mouseEnter(screen.getByRole("button", { name: "Task" }));
  act(() => vi.advanceTimersByTime(350));
  expect(within(screen.getByRole("tooltip")).getByText("已打开")).toBeTruthy();
  view.rerender(<Sidebar state={{ ...props, isHostConnected: () => false }} />);
  expect(within(screen.getByRole("tooltip")).queryByText("已打开")).toBeNull();
  expect(
    within(screen.getByRole("tooltip")).getByText("会话状态待确认"),
  ).toBeTruthy();
});

it("includes pinned and unselected conversations once in project hover counts and does not guess after disconnect", () => {
  vi.useFakeTimers();
  const opened = {
    ...session("completed"),
    agent_session_open: true,
    pinned_at: 1,
  };
  const other = {
    ...opened,
    id: "other",
    title: "Other pinned",
    hostId: "local",
  };
  const base = {
    ...state([
      opened,
      { ...session("completed"), id: "closed", agent_session_open: false },
      { ...opened, id: "archived", archived: true },
    ]),
    pinned: [{ ...opened, hostId: "local" }, other],
  };
  const view = render(<Sidebar state={base} />);
  fireEvent.mouseEnter(screen.getByRole("button", { name: "Project" }));
  act(() => vi.advanceTimersByTime(350));
  const info = screen.getByRole("tooltip");
  expect(within(info).getByText("Project")).toBeTruthy();
  expect(within(info).getByText("/repo")).toBeTruthy();
  expect(within(info).getByText("Local")).toBeTruthy();
  expect(within(info).getByText("3 个任务 · 2 个已打开")).toBeTruthy();
  expect(mocks.request).not.toHaveBeenCalled();
  view.rerender(<Sidebar state={{ ...base, connected: false }} />);
  expect(within(info).getByText("3 个任务 · 会话状态待确认")).toBeTruthy();
});

it("places Skills directly below New task as a primary navigation entry", () => {
  const value = {
    ...state([session("completed")]),
    setModal: vi.fn(),
    setSettingsReturnToProject: vi.fn(),
    createSession: vi.fn().mockResolvedValue(undefined),
  };
  const view = render(<Sidebar state={value} />);
  const newTask = screen.getByRole("button", { name: /新任务/ });
  const skills = screen.getByRole("button", { name: "技能" });
  expect(newTask.nextElementSibling).toBe(skills);
  fireEvent.click(skills);
  expect(value.setModal).toHaveBeenCalledWith("skills");
  expect(value.createSession).not.toHaveBeenCalled();
  view.rerender(<Sidebar state={{ ...value, modal: "skills" }} />);
  expect(skills.getAttribute("aria-current")).toBe("page");
  expect(
    screen.getByRole("button", { name: "Task" }).classList.contains("active"),
  ).toBe(false);
});

it("shows conversation-running dots for side chats and background prompt signals for background tasks on conversations and collapsed folders", () => {
  vi.useFakeTimers();
  const sideRunning: Session = {
    ...session("completed"),
    side_chat_status: "running",
  };
  const base = state([sideRunning]);
  base.sessionAction = vi.fn().mockResolvedValue(undefined);
  const view = render(<Sidebar state={base} />);

  const row = screen.getByRole("button", { name: "Task" });
  const runningBadge = within(row).getByRole("img", { name: "执行中" });
  expect(runningBadge.classList.contains("ui-signal-dots")).toBe(true);
  expect(runningBadge.getAttribute("title")).toBe("侧边聊天执行中");

  fireEvent.mouseEnter(row);
  act(() => vi.advanceTimersByTime(350));
  expect(
    within(screen.getByRole("tooltip")).getByText(
      "Local · 已完成 · 侧边聊天执行中",
    ),
  ).toBeTruthy();

  const quickArchive = screen.getByRole("button", {
    name: "归档 Task",
  }) as HTMLButtonElement;
  expect(quickArchive.disabled).toBe(true);
  expect(quickArchive.title).toBe("侧边聊天仍在执行，请等待完成或停止后再归档");

  fireEvent.click(screen.getByRole("button", { name: "Task 的更多操作" }));
  expect(screen.queryByRole("menuitem", { name: "停止任务" })).toBeNull();
  const menuArchive = screen.getByRole("menuitem", {
    name: "归档",
  }) as HTMLButtonElement;
  expect(menuArchive.disabled).toBe(true);
  expect(menuArchive.title).toBe("侧边聊天仍在执行，请等待完成或停止后再归档");
  fireEvent.keyDown(document, { key: "Escape" });

  const projectButton = screen.getByRole("button", { name: "Project" });
  fireEvent.click(projectButton);
  expect(
    within(projectButton).getByRole("img", { name: "项目中有对话执行中" }),
  ).toBeTruthy();

  // Open session with active subagents/background tasks uses the `>_` background signal, while main/side conversations keep `•••`
  view.rerender(
    <Sidebar
      state={state([
        {
          ...session("completed"),
          agent_session_open: true,
          agent_session_busy: true,
        },
      ])}
    />,
  );
  expect(
    within(projectButton).getByRole("img", { name: "项目中有后台任务执行中" }),
  ).toBeTruthy();
  fireEvent.click(projectButton);
  const bgTaskBadge = within(
    screen.getByRole("button", { name: "Task" }),
  ).getByRole("img", { name: "后台执行中" });
  expect(bgTaskBadge.getAttribute("title")).toBe("后台任务执行中");

  view.rerender(<Sidebar state={state([session("running")])} />);
  const mainRunningBadge = within(
    screen.getByRole("button", { name: "Task" }),
  ).getByRole("img", { name: "执行中" });
  expect(mainRunningBadge.classList.contains("ui-signal-dots")).toBe(true);
  fireEvent.click(projectButton);

  view.rerender(
    <Sidebar
      state={state([{ ...session("completed"), side_chat_status: "waiting" }])}
    />,
  );
  expect(
    within(projectButton).getByRole("img", { name: "项目中有对话等待确认" }),
  ).toBeTruthy();
  fireEvent.click(projectButton);
  expect(
    within(screen.getByRole("button", { name: "Task" })).getByRole("img", {
      name: "等待确认",
    }),
  ).toBeTruthy();

  view.rerender(<Sidebar state={state([session("completed")])} />);
  expect(
    within(screen.getByRole("button", { name: "Task" })).queryByRole("img", {
      name: "后台执行中",
    }),
  ).toBeNull();
  expect(
    (screen.getByRole("button", { name: "归档 Task" }) as HTMLButtonElement)
      .disabled,
  ).toBe(false);

  // Selected Codex session with `agent_session_busy: true` and empty `subagents` keeps `>_` visible
  const codexBusy: Session = {
    ...session("completed"),
    agent: "codex",
    agent_session_open: true,
    agent_session_busy: true,
  };
  view.rerender(
    <Sidebar
      state={state([codexBusy])}
      subagents={{
        tasks: [],
        backgroundTasks: [],
        loading: false,
        error: "",
        truncated: false,
      }}
    />,
  );
  expect(
    within(screen.getByRole("button", { name: "Task" })).getByRole("img", {
      name: "后台执行中",
    }),
  ).toBeTruthy();

  // Disconnecting clears side-chat running indicators on both row and collapsed folder
  view.rerender(
    <Sidebar state={{ ...state([sideRunning]), connected: false }} />,
  );
  expect(
    within(screen.getByRole("button", { name: "Task" })).queryByRole("img", {
      name: "后台执行中",
    }),
  ).toBeNull();
  expect(
    (screen.getByRole("button", { name: "归档 Task" }) as HTMLButtonElement)
      .title,
  ).not.toContain("侧边聊天仍在执行");
  fireEvent.click(projectButton);
  expect(
    within(projectButton).queryByRole("img", {
      name: "项目中有后台任务执行中",
    }),
  ).toBeNull();
});

it("reconciles background project sessions on truncated 200-item reset snapshots even with incremental sync", async () => {
  localStorage.setItem(
    "continue.project-expansion.v1",
    JSON.stringify({
      [projectOrderKey({ hostId: "local", id: "p-bg" })]: true,
    }),
  );
  const bgA: Session = {
    ...session("completed"),
    id: "bg-archived-a",
    project_id: "p-bg",
    title: "Background Archived A",
  };
  const bgB: Session = {
    ...session("completed"),
    id: "bg-live-b",
    project_id: "p-bg",
    title: "Background Live B",
  };
  let bgSessions: Session[] = [bgA, bgB];
  let bgSessionsCalls = 0;

  mocks.request.mockImplementation(
    (_host, req: { method: string; project_id?: string }) => {
      if (req.method === "sessions" && req.project_id === "p-bg") {
        bgSessionsCalls += 1;
        return Promise.resolve({ kind: "sessions", sessions: bgSessions });
      }
      if (req.method === "recent_sessions") {
        return Promise.resolve({
          kind: "recent_sessions",
          sessions: [],
          next: null,
        });
      }
      return Promise.resolve({ kind: "sessions", sessions: [] });
    },
  );

  const base: Workbench = {
    ...state([session("completed")]),
    projects: [
      { hostId: "local", id: "p", name: "Active Project", path: "/active" },
      { hostId: "local", id: "p-bg", name: "Background Project", path: "/bg" },
    ],
    supportsIncrementalSync: () => true,
  };
  render(<Sidebar state={base} />);

  await waitFor(() => {
    expect(
      screen.getByRole("button", { name: "Background Archived A" }),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Background Live B" }),
    ).toBeTruthy();
  });
  const initialCalls = bgSessionsCalls;

  // 1. A truncated reset snapshot (200 upserts, none of them bgA) must issue a
  //    background project `sessions` reconcile RPC even when `supportsIncrementalSync`
  //    is true, pruning archived bgA once the RPC resolves.
  bgSessions = [bgB];
  const twoHundredUpserts = [
    { session: bgB, updated_at: 200, last_event_seq: 1 },
    ...Array.from({ length: SESSION_STATES_RESET_LIMIT - 1 }, (_, idx) => ({
      session: {
        ...session("completed"),
        id: `other-${idx}`,
        project_id: "p-other",
        title: `Other ${idx}`,
      },
      updated_at: 199 - idx,
      last_event_seq: 1,
    })),
  ];
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: "local",
          frame: {
            kind: "session_states",
            server_id: "srv-bg",
            state_seq: 10,
            runtime_seq: 1,
            reset: true,
            patches: [],
            upserts: twoHundredUpserts,
          },
        },
      }),
    );
  });

  await waitFor(() => {
    expect(bgSessionsCalls).toBe(initialCalls + 1);
    expect(
      screen.queryByRole("button", { name: "Background Archived A" }),
    ).toBeNull();
    expect(
      screen.getByRole("button", { name: "Background Live B" }),
    ).toBeTruthy();
  });

  // 2. A non-truncated 199-item reset snapshot prunes absent sessions immediately
  //    with 0 extra `sessions` reconcile RPCs.
  const callsBefore199 = bgSessionsCalls;
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: "local",
          frame: {
            kind: "session_states",
            server_id: "srv-bg",
            state_seq: 11,
            runtime_seq: 1,
            reset: true,
            patches: [],
            upserts: twoHundredUpserts.slice(1), // 199 items, omits bgB
          },
        },
      }),
    );
  });
  expect(bgSessionsCalls).toBe(callsBefore199);
  expect(
    screen.queryByRole("button", { name: "Background Live B" }),
  ).toBeNull();
});

it("does not resurrect an archived background session when a stale sessions RPC resolves late", async () => {
  localStorage.setItem(
    "continue.project-expansion.v1",
    JSON.stringify({
      [projectOrderKey({ hostId: "local", id: "p-bg" })]: true,
    }),
  );
  const bgA: Session = {
    ...session("completed"),
    id: "bg-race-a",
    project_id: "p-bg",
    title: "Background Race A",
  };
  const bgB: Session = {
    ...session("completed"),
    id: "bg-race-b",
    project_id: "p-bg",
    title: "Background Race B",
  };
  let resolveBgSessions:
    ((r: { kind: "sessions"; sessions: Session[] }) => void) | undefined;

  mocks.request.mockImplementation(
    (_host, req: { method: string; project_id?: string }) => {
      if (req.method === "sessions" && req.project_id === "p-bg") {
        return new Promise((resolve) => {
          resolveBgSessions = resolve;
        });
      }
      if (req.method === "recent_sessions") {
        return Promise.resolve({
          kind: "recent_sessions",
          sessions: [],
          next: null,
        });
      }
      return Promise.resolve({ kind: "sessions", sessions: [] });
    },
  );

  const base: Workbench = {
    ...state([session("completed")]),
    projects: [
      { hostId: "local", id: "p", name: "Active Project", path: "/active" },
      { hostId: "local", id: "p-bg", name: "Background Project", path: "/bg" },
    ],
    supportsIncrementalSync: () => true,
  };
  render(<Sidebar state={base} />);

  // While initial background `sessions` RPC is in flight, incremental archive delta arrives for A.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: "local",
          frame: {
            kind: "session_states",
            server_id: "srv-bg-race",
            state_seq: 5,
            runtime_seq: 1,
            reset: false,
            patches: [],
            upserts: [
              {
                session: { ...bgA, archived: true },
                updated_at: 5,
                last_event_seq: 1,
              },
            ],
          },
        },
      }),
    );
  });

  // Stale `sessions` RPC resolves containing unarchived A and B; replaying the
  // in-flight archive frame must keep A hidden and show only B.
  await act(async () => {
    resolveBgSessions?.({ kind: "sessions", sessions: [bgA, bgB] });
  });

  await waitFor(() => {
    expect(
      screen.queryByRole("button", { name: "Background Race A" }),
    ).toBeNull();
    expect(
      screen.getByRole("button", { name: "Background Race B" }),
    ).toBeTruthy();
  });
});

it("commits each background project reconcile before releasing its tracker so archiving project A while project B fetches never resurrects A", async () => {
  localStorage.setItem(
    "continue.project-expansion.v1",
    JSON.stringify({
      [projectOrderKey({ hostId: "local", id: "p-bg-a" })]: true,
      [projectOrderKey({ hostId: "local", id: "p-bg-b" })]: true,
    }),
  );
  const bgA1: Session = {
    ...session("completed"),
    id: "bg-a-1",
    project_id: "p-bg-a",
    title: "Project A Archived Target",
  };
  const bgA2: Session = {
    ...session("completed"),
    id: "bg-a-2",
    project_id: "p-bg-a",
    title: "Project A Live",
  };
  const bgB1: Session = {
    ...session("completed"),
    id: "bg-b-1",
    project_id: "p-bg-b",
    title: "Project B Live",
  };

  let bgBCalls = 0;
  let resolveSecondBgB:
    ((r: { kind: "sessions"; sessions: Session[] }) => void) | undefined;

  mocks.request.mockImplementation(
    (_host, req: { method: string; project_id?: string }) => {
      if (req.method === "sessions" && req.project_id === "p-bg-a") {
        return Promise.resolve({ kind: "sessions", sessions: [bgA1, bgA2] });
      }
      if (req.method === "sessions" && req.project_id === "p-bg-b") {
        bgBCalls += 1;
        if (bgBCalls === 2) {
          return new Promise((resolve) => {
            resolveSecondBgB = resolve;
          });
        }
        return Promise.resolve({ kind: "sessions", sessions: [bgB1] });
      }
      if (req.method === "recent_sessions") {
        return Promise.resolve({
          kind: "recent_sessions",
          sessions: [],
          next: null,
        });
      }
      return Promise.resolve({ kind: "sessions", sessions: [] });
    },
  );

  const base: Workbench = {
    ...state([session("completed")]),
    projects: [
      { hostId: "local", id: "p", name: "Active Project", path: "/active" },
      { hostId: "local", id: "p-bg-a", name: "Bg Project A", path: "/bg-a" },
      { hostId: "local", id: "p-bg-b", name: "Bg Project B", path: "/bg-b" },
    ],
    supportsIncrementalSync: () => true,
  };
  render(<Sidebar state={base} />);

  await waitFor(() => {
    expect(
      screen.getByRole("button", { name: "Project A Archived Target" }),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Project B Live" })).toBeTruthy();
  });

  // Trigger a 200-item reset snapshot so both p-bg-a and p-bg-b reconcile.
  const twoHundredUpserts = Array.from(
    { length: SESSION_STATES_RESET_LIMIT },
    (_, idx) => ({
      session: {
        ...session("completed"),
        id: `other-${idx}`,
        project_id: "p-other",
        title: `Other ${idx}`,
      },
      updated_at: 200 - idx,
      last_event_seq: 1,
    }),
  );
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: "local",
          frame: {
            kind: "session_states",
            server_id: "srv-two-bg",
            state_seq: 20,
            runtime_seq: 1,
            reset: true,
            patches: [],
            upserts: twoHundredUpserts,
          },
        },
      }),
    );
  });

  // Wait until p-bg-a's reconcile has finished and p-bg-b's second fetch is pending.
  await waitFor(() => {
    expect(resolveSecondBgB).toBeDefined();
  });

  // Archive bgA1 while p-bg-b's reconcile RPC is still pending.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: "local",
          frame: {
            kind: "session_states",
            server_id: "srv-two-bg",
            state_seq: 21,
            runtime_seq: 1,
            reset: false,
            patches: [],
            upserts: [
              {
                session: { ...bgA1, archived: true },
                updated_at: 21,
                last_event_seq: 1,
              },
            ],
          },
        },
      }),
    );
  });
  expect(
    screen.queryByRole("button", { name: "Project A Archived Target" }),
  ).toBeNull();

  // Now resolve p-bg-b's reconcile RPC; bgA1 MUST stay hidden.
  await act(async () => {
    resolveSecondBgB?.({ kind: "sessions", sessions: [bgB1] });
  });
  expect(
    screen.queryByRole("button", { name: "Project A Archived Target" }),
  ).toBeNull();
  expect(screen.getByRole("button", { name: "Project A Live" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Project B Live" })).toBeTruthy();
});

it("reconciles in-flight manual project expansion fetches with newer HOST_SESSION_STATES_EVENT completions", async () => {
  localStorage.setItem(
    "continue.project-expansion.v1",
    JSON.stringify({ "local:p-bg": false }),
  );
  const bgRunning: Session = {
    ...session("running"),
    id: "bg-expand-s",
    project_id: "p-bg",
    title: "Background Running Task",
    unread: false,
    agent_session_busy: true,
  };
  let bgFetchCalls = 0;
  let resolveExpandFetch!: (value: ProtocolResponse) => void;
  mocks.request.mockImplementation(
    (_host: string, req: ProtocolRequest): Promise<ProtocolResponse> => {
      if (req.method === "sessions" && req.project_id === "p-bg") {
        bgFetchCalls += 1;
        if (bgFetchCalls === 2) {
          return new Promise((resolve) => {
            resolveExpandFetch = resolve;
          });
        }
        return Promise.resolve({ kind: "sessions", sessions: [bgRunning] });
      }
      if (req.method === "recent_sessions") {
        return Promise.resolve({
          kind: "recent_sessions",
          sessions: [],
          next: null,
        });
      }
      return Promise.resolve({ kind: "sessions", sessions: [] });
    },
  );

  const openSession = vi.fn();
  const base: Workbench = {
    ...state([session("completed")]),
    openSession,
    projects: [
      { hostId: "local", id: "p", name: "Active Project", path: "/active" },
      { hostId: "local", id: "p-bg", name: "Bg Project", path: "/bg" },
    ],
    supportsIncrementalSync: () => true,
  };
  render(<Sidebar state={base} />);

  await waitFor(() => {
    expect(bgFetchCalls).toBe(1);
  });

  // Expanding the collapsed background project triggers `loadProjectSessions`.
  fireEvent.click(screen.getByRole("button", { name: "Bg Project" }));
  await waitFor(() => {
    expect(resolveExpandFetch).toBeTypeOf("function");
  });

  // Turn completes via HOST_SESSION_STATES_EVENT before the manual fetch resolves.
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: "local",
          frame: {
            kind: "session_states",
            server_id: "srv-bg-expand",
            state_seq: 2,
            runtime_seq: 2,
            reset: false,
            patches: [],
            upserts: [
              {
                session: {
                  ...bgRunning,
                  status: "completed",
                  unread: true,
                  agent_session_busy: false,
                },
                updated_at: 2,
                last_event_seq: 10,
              },
            ],
          },
        },
      }),
    );
  });

  // Late response carrying the stale pre-completion "running" snapshot must not overwrite completion.
  await act(async () => {
    resolveExpandFetch({ kind: "sessions", sessions: [bgRunning] });
  });

  const archiveButton = screen.getByRole("button", {
    name: "归档 Background Running Task",
  }) as HTMLButtonElement;
  expect(archiveButton.disabled).toBe(false);
  fireEvent.click(
    screen.getAllByRole("button", { name: "Background Running Task" })[0],
  );
  expect(openSession).toHaveBeenCalledWith(
    expect.objectContaining({
      id: "bg-expand-s",
      status: "completed",
      unread: true,
      agent_session_busy: false,
    }),
  );
});

it("transitions side-chat running and background-task signals into unread solid dots on rows and collapsed folders", () => {
  // 1. Side chat running (`•••`) on a settled conversation -> completes (`unread: true`) -> unread solid dot (`●`),
  // including when the parent conversation itself is in `ready` or `stopped` state.
  for (const parentStatus of ["completed", "ready", "stopped"] as const) {
    const sideRunning: Session = {
      ...session(parentStatus, false),
      side_chat_status: "running",
    };
    const view = render(<Sidebar state={state([sideRunning])} />);
    const projectButton = screen.getByRole("button", { name: "Project" });
    const row = screen.getByRole("button", { name: "Task" });
    expect(
      within(row)
        .getByRole("img", { name: "执行中" })
        .classList.contains("ui-signal-dots"),
    ).toBe(true);

    // Collapse folder while side chat is running -> folder shows running dots.
    fireEvent.click(projectButton);
    expect(
      within(projectButton).getByRole("img", { name: "项目中有对话执行中" }),
    ).toBeTruthy();

    // Side chat settles -> collapsed folder transitions to unread dot (`项目中有未读完成回复`).
    const sideSettledUnread: Session = {
      ...session(parentStatus, true),
      side_chat_status: undefined,
    };
    view.rerender(<Sidebar state={state([sideSettledUnread])} />);
    expect(
      within(projectButton).queryByRole("img", { name: "项目中有对话执行中" }),
    ).toBeNull();
    const folderUnread = within(projectButton).getByRole("img", {
      name: "项目中有未读完成回复",
    });
    expect(folderUnread.classList.contains("ui-signal-unread")).toBe(true);

    // Expand folder -> session row displays the unread solid dot (`●`).
    fireEvent.click(projectButton);
    const rowUnread = within(
      screen.getByRole("button", { name: "Task" }),
    ).getByRole("img", { name: "未读" });
    expect(rowUnread.classList.contains("ui-signal-unread")).toBe(true);
    cleanup();
  }

  // 2. Background task / subagent running (`>_`) -> completes (`agent_session_busy: false, unread: true`) -> unread solid dot (`●`).
  const bgRunning: Session = {
    ...session("completed", false),
    agent_session_open: true,
    agent_session_busy: true,
  };
  const view = render(<Sidebar state={state([bgRunning])} />);
  const projectButton = screen.getByRole("button", { name: "Project" });
  expect(
    within(screen.getByRole("button", { name: "Task" })).getByRole("img", {
      name: "后台执行中",
    }),
  ).toBeTruthy();

  fireEvent.click(projectButton);
  expect(
    within(projectButton).getByRole("img", { name: "项目中有后台任务执行中" }),
  ).toBeTruthy();

  const bgSettledUnread: Session = {
    ...session("completed", true),
    agent_session_open: true,
    agent_session_busy: false,
  };
  view.rerender(<Sidebar state={state([bgSettledUnread])} />);
  expect(
    within(projectButton).queryByRole("img", {
      name: "项目中有后台任务执行中",
    }),
  ).toBeNull();
  expect(
    within(projectButton)
      .getByRole("img", { name: "项目中有未读完成回复" })
      .classList.contains("ui-signal-unread"),
  ).toBe(true);

  fireEvent.click(projectButton);
  const settledRow = screen.getByRole("button", { name: "Task" });
  expect(
    within(settledRow).queryByRole("img", { name: "后台执行中" }),
  ).toBeNull();
  expect(
    within(settledRow)
      .getByRole("img", { name: "未读" })
      .classList.contains("ui-signal-unread"),
  ).toBe(true);
});
