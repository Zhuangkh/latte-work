// @vitest-environment jsdom
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HostConnectionError } from "./connectionErrors";
import { renderWithStatus as render } from "./test/renderWithStatus";
import { bumpAgentModelConfigVersion } from "./modelConfigVersion";
import { PermissionPicker } from "./PermissionPicker";
const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({ request: mocks.request, message: String }));
beforeEach(() => {
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});
const props = {
  hostId: "local",
  agent: "claude",
  connected: true,
  hidden: false,
  value: null as string | null,
  onChange: vi.fn(),
  disabled: false,
};
const catalog = {
  kind: "agent_permissions",
  modes: [
    {
      id: "native-mode",
      label: "Agent 自定义权限",
      description: "由当前 Agent 提供",
      elevated: false,
    },
    {
      id: "unrestricted",
      label: "完全访问权限",
      description: "跳过常规确认",
      elevated: true,
    },
  ],
};
it("refreshes Antigravity modes for the active project and host environment", async () => {
  mocks.request.mockResolvedValue(catalog);
  const view = render(
    <PermissionPicker {...props} agent="agy" projectId="first" />,
  );
  await act(async () => {});
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "project_agent_permissions",
    agent: "agy",
    project_id: "first",
  });
  view.rerender(<PermissionPicker {...props} agent="agy" projectId="second" />);
  await act(async () => {});
  expect(mocks.request).toHaveBeenLastCalledWith("local", {
    method: "project_agent_permissions",
    agent: "agy",
    project_id: "second",
  });
  const calls = mocks.request.mock.calls.length;
  await act(async () => {
    bumpAgentModelConfigVersion("local", "agy");
  });
  expect(mocks.request).toHaveBeenCalledTimes(calls + 1);
});

it("invalidates relocated Antigravity modes and ignores late replies for the same project ID", async () => {
  const pending: ((result: unknown) => void)[] = [];
  mocks.request.mockImplementation(
    () => new Promise((resolve) => pending.push(resolve)),
  );
  const picker = (path: string, agent = "agy") => (
    <PermissionPicker
      {...props}
      agent={agent}
      projectId="same"
      projectPath={path}
      value="native-mode"
    />
  );
  const view = render(picker("/first"));
  await act(async () => pending[0](catalog));
  expect(screen.getByRole("combobox").textContent).toContain(
    "Agent 自定义权限",
  );
  view.rerender(picker("/second"));
  expect(pending).toHaveLength(2);
  expect(screen.getByRole("combobox").textContent).not.toContain(
    "Agent 自定义权限",
  );
  view.rerender(picker("/third"));
  await act(async () =>
    pending[2]({
      ...catalog,
      modes: [{ ...catalog.modes[0], label: "迁移后权限" }],
    }),
  );
  await act(async () => pending[1](catalog));
  expect(screen.getByRole("combobox").textContent).toContain("迁移后权限");
  expect(props.onChange).not.toHaveBeenCalled();
  view.rerender(picker("/third", "claude"));
  const calls = pending.length;
  view.rerender(picker("/fourth", "claude"));
  expect(pending).toHaveLength(calls);
});

it("renders native choices, supports keyboard selection and sends the original id", async () => {
  mocks.request.mockResolvedValue(catalog);
  const view = render(<PermissionPicker {...props} />);
  await act(async () => {});
  fireEvent.click(screen.getByRole("combobox", { name: "Agent 权限" }));
  expect(screen.queryByText("自动接受编辑")).toBeNull();
  expect(screen.getByText("由当前 Agent 提供")).toBeTruthy();
  fireEvent.keyDown(window, { key: "ArrowDown" });
  fireEvent.keyDown(window, { key: "Enter" });
  expect(props.onChange).toHaveBeenCalledWith("native-mode");
  view.rerender(<PermissionPicker {...props} value="unrestricted" />);
  expect(
    screen.getByRole("combobox").parentElement?.classList.contains("elevated"),
  ).toBe(true);
  fireEvent.click(screen.getByRole("combobox"));
  view.rerender(<PermissionPicker {...props} value="unrestricted" disabled />);
  expect(screen.queryByRole("listbox")).toBeNull();
  expect((screen.getByRole("combobox") as HTMLButtonElement).disabled).toBe(
    true,
  );
});
it("ignores previous-host replies and never silently changes a remembered permission", async () => {
  const resolve: ((value: unknown) => void)[] = [];
  mocks.request.mockImplementation(() => new Promise((r) => resolve.push(r)));
  const view = render(<PermissionPicker {...props} value="unrestricted" />);
  view.rerender(
    <PermissionPicker
      {...props}
      hostId="remote"
      agent="other"
      value="unrestricted"
    />,
  );
  await act(async () => resolve[0](catalog));
  expect((screen.getByRole("combobox") as HTMLButtonElement).disabled).toBe(
    true,
  );
  await act(async () => resolve[1]({ kind: "agent_permissions", modes: [] }));
  expect(props.onChange).not.toHaveBeenCalled();
  expect(screen.getByText("权限模式不可用")).toBeTruthy();
  fireEvent.click(screen.getByRole("combobox"));
  fireEvent.click(screen.getByRole("option", { name: /^跟随 Agent/ }));
  expect(props.onChange).toHaveBeenCalledWith(null);
});
it("offers retry and explicit inheritance after discovery failure", async () => {
  mocks.request
    .mockRejectedValueOnce(new Error("Host 旧版本"))
    .mockResolvedValue(catalog);
  render(<PermissionPicker {...props} />);
  await act(async () => {});
  expect(screen.queryByRole("button", { name: "重新加载权限选项" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  expect(screen.getByText("Error: Host 旧版本")).toBeTruthy();
  const retry = screen.getByRole("button", { name: "重新加载权限选项" });
  fireEvent.click(retry);
  await act(async () => {});
  expect(screen.queryByRole("button", { name: "重新加载权限选项" })).toBeNull();
});

it("does not offer a permission retry when the underlying connection is lost", async () => {
  mocks.request.mockRejectedValue(
    new HostConnectionError("local", "连接已失效"),
  );
  const view = render(<PermissionPicker {...props} value="unrestricted" />);
  await act(async () => {});
  expect(screen.queryByRole("button", { name: "重新加载权限选项" })).toBeNull();
  view.rerender(
    <PermissionPicker {...props} value="unrestricted" connected={false} />,
  );
  expect((screen.getByRole("combobox") as HTMLButtonElement).disabled).toBe(
    true,
  );
  expect(props.onChange).not.toHaveBeenCalled();
});
it("hides an old permission error while disconnected", async () => {
  mocks.request.mockRejectedValue(new Error("权限发现失败"));
  const view = render(<PermissionPicker {...props} />);
  await act(async () => {});
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  expect(screen.getByRole("button", { name: "重新加载权限选项" })).toBeTruthy();
  view.rerender(<PermissionPicker {...props} connected={false} />);
  expect(screen.queryByRole("button", { name: "重新加载权限选项" })).toBeNull();
});
it("offers both read-only and follow-Agent in side chats without marking inherit unavailable", async () => {
  mocks.request
    .mockRejectedValueOnce(new Error("发现失败"))
    .mockResolvedValue(catalog);
  const view = render(<PermissionPicker {...props} sideChat value="inherit" />);
  await act(async () => {});
  expect(
    screen.getByRole("combobox", { name: "侧边聊天权限" }).textContent,
  ).toContain("跟随 Agent");
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  fireEvent.click(screen.getByRole("button", { name: "重新加载权限选项" }));
  await act(async () => {});
  fireEvent.click(screen.getByRole("combobox", { name: "侧边聊天权限" }));
  expect(screen.getByRole("option", { name: /^只读/ })).toBeTruthy();
  expect(screen.getByRole("option", { name: /^跟随 Agent/ })).toBeTruthy();
  expect(screen.queryByText("权限模式不可用")).toBeNull();
  expect(
    screen.getByText("跳过常规确认 侧边聊天与主聊使用同一个工作目录。"),
  ).toBeTruthy();
  fireEvent.click(screen.getByRole("option", { name: /^只读/ }));
  expect(props.onChange).toHaveBeenCalledWith(null);
  view.rerender(<PermissionPicker {...props} sideChat value="stale-mode" />);
  expect(
    screen.getByRole("combobox", { name: "侧边聊天权限" }).textContent,
  ).toContain("权限模式不可用");
  fireEvent.click(screen.getByRole("combobox", { name: "侧边聊天权限" }));
  expect(
    screen.getByText("此选择尚未验证；可切换为只读或跟随 Agent。"),
  ).toBeTruthy();
});
it("omits follow-Agent in side chats when connected to an older Server without inherit support", async () => {
  mocks.request.mockResolvedValue(catalog);
  const view = render(
    <PermissionPicker {...props} sideChat allowInherit={false} value={null} />,
  );
  await act(async () => {});
  fireEvent.click(screen.getByRole("combobox", { name: "侧边聊天权限" }));
  expect(screen.getByRole("option", { name: /^只读/ })).toBeTruthy();
  expect(screen.queryByRole("option", { name: /^跟随 Agent/ })).toBeNull();
  expect(screen.getByRole("option", { name: /^完全访问/ })).toBeTruthy();
  fireEvent.click(screen.getByRole("option", { name: /^只读/ }));
  view.rerender(
    <PermissionPicker
      {...props}
      sideChat
      allowInherit={false}
      value="inherit"
    />,
  );
  expect(
    screen.getByRole("combobox", { name: "侧边聊天权限" }).textContent,
  ).toContain("权限模式不可用");
  fireEvent.click(screen.getByRole("combobox", { name: "侧边聊天权限" }));
  expect(screen.getByText("此选择尚未验证；可切换为只读。")).toBeTruthy();
});
