// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { AppearanceProvider } from "./AppearanceProvider";
import { SettingsPage } from "./SettingsPage";
import type { Workbench } from "./useWorkbench";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

beforeEach(() => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  invoke.mockImplementation(async (command) => {
    if (command === "connect_host")
      return {
        kind: "hello",
        server_id: "srv",
        custom_agent_environment: true,
        agents: [
          {
            id: "claude",
            name: "Claude Code",
            detail: "2.1.306",
            provider_protocols: ["anthropic_messages"],
          },
        ],
      };
    if (command === "agent_providers" || command === "provider_request")
      return { kind: "providers", providers: [], bindings: [] };
    if (command === "agent_environments") return {};
    return undefined;
  });
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function makeWorkbench(overrides?: Partial<Workbench>): Workbench {
  return {
    settingsTab: "environments",
    setSettingsTab: vi.fn(),
    settingsReturnToProject: false,
    setSettingsReturnToProject: vi.fn(),
    setModal: vi.fn(),
    host: { id: "local", name: "本机", ssh: "", server_path: null },
    hosts: [
      { id: "local", name: "本机", ssh: "", server_path: null },
      { id: "devbox", name: "Devbox", ssh: "devbox", server_path: null },
    ],
    hostErrors: { devbox: "" },
    hostConnectionVersions: {},
    isHostConnected: () => true,
    hostSupportsSkills: () => true,
    hostSupportsSkillFiles: () => true,
    projects: [],
    saveSshHost: vi.fn(),
    removeSshHost: vi.fn(),
    refreshHost: vi.fn(),
    sessionAction: vi.fn(),
    ...overrides,
  } as unknown as Workbench;
}

it("suspends background siblings with inert while open and peels Escape layers across Environment drill-downs (Select -> ENV Subview -> Environment Detail -> Modal)", async () => {
  const state = makeWorkbench();
  const view = render(
    <AppearanceProvider>
      <div data-testid="background-app">
        <button type="button">打开设置触发器</button>
      </div>
      <SettingsPage state={state} active={false} />
    </AppearanceProvider>,
  );

  const trigger = screen.getByRole("button", { name: "打开设置触发器" });
  const bgApp = screen.getByTestId("background-app");
  trigger.focus();
  expect(bgApp.inert).toBeFalsy();

  view.rerender(
    <AppearanceProvider>
      <div data-testid="background-app">
        <button type="button">打开设置触发器</button>
      </div>
      <SettingsPage state={state} active />
    </AppearanceProvider>,
  );

  expect(screen.getByRole("dialog", { name: "设置" })).toBeTruthy();
  expect(bgApp.inert).toBe(true);

  // Level 1 -> Level 2: Enter "本机" Environment detail
  const configLocalBtn = await screen.findByRole("button", {
    name: "配置 本机",
  });
  configLocalBtn.focus();
  fireEvent.click(configLocalBtn);

  // Open inline Default Provider Select inside Level 2
  const providerSelect = await screen.findByRole("combobox", {
    name: "Claude Code 默认提供商",
  });
  fireEvent.click(providerSelect);
  expect(
    screen.getByRole("listbox", { name: "Claude Code 默认提供商" }),
  ).toBeTruthy();

  // 1st Escape: closes open Select popover only
  fireEvent.keyDown(window, { key: "Escape" });
  expect(
    screen.queryByRole("listbox", { name: "Claude Code 默认提供商" }),
  ).toBeNull();
  expect(state.setModal).not.toHaveBeenCalled();

  // Level 2 -> Subview B: Enter Agent ENV editor
  const envBtn = screen.getByRole("button", {
    name: "配置 Claude Code 环境变量",
  });
  envBtn.focus();
  fireEvent.click(envBtn);
  const envTextarea = screen.getByLabelText("Claude Code 环境变量");
  expect(envTextarea).toBeTruthy();

  // 2nd Escape: exits ENV Subview back to Level 2 Environment detail and restores focus to ENV button
  fireEvent.keyDown(envTextarea, { key: "Escape", bubbles: true });
  expect(screen.queryByLabelText("Claude Code 环境变量")).toBeNull();
  const restoredEnvBtn = screen.getByRole("button", {
    name: "配置 Claude Code 环境变量",
  });
  expect(document.activeElement).toBe(restoredEnvBtn);
  expect(state.setModal).not.toHaveBeenCalled();

  // 3rd Escape: exits Level 2 Environment detail back to Level 1 Environment list and restores focus to "配置 本机"
  fireEvent.keyDown(restoredEnvBtn, { key: "Escape", bubbles: true });
  const restoredConfigLocalBtn = screen.getByRole("button", {
    name: "配置 本机",
  });
  expect(document.activeElement).toBe(restoredConfigLocalBtn);
  expect(state.setModal).not.toHaveBeenCalled();

  // 4th Escape on the active element: closes Settings modal
  fireEvent.keyDown(document.activeElement!, {
    key: "Escape",
    bubbles: true,
  });
  expect(state.setModal).toHaveBeenCalledWith(null);

  // Closing releases inert and restores trigger focus
  view.rerender(
    <AppearanceProvider>
      <div data-testid="background-app">
        <button type="button">打开设置触发器</button>
      </div>
      <SettingsPage state={state} active={false} />
    </AppearanceProvider>,
  );
  await waitFor(() => expect(bgApp.inert).toBeFalsy());
  expect(document.activeElement).toBe(trigger);
});

it("navigates unified categories via keyboard arrows, auto-opens Add SSH when settingsReturnToProject is set, and normalizes legacy tab IDs", () => {
  const state = makeWorkbench({
    settingsTab: "ssh",
    settingsReturnToProject: true,
  });
  render(
    <AppearanceProvider>
      <SettingsPage state={state} active />
    </AppearanceProvider>,
  );

  // Verify the 4 grouped headers and all 8 unified category tabs render in order
  const groupLabels = Array.from(
    document.querySelectorAll(".settings-nav-group-label"),
  ).map((node) => node.textContent);
  expect(groupLabels).toEqual(["AI 能力", "通用", "界面", "关于"]);

  const tabLabels = screen
    .getAllByRole("tab")
    .map((node) => node.textContent?.trim());
  expect(tabLabels).toEqual([
    "环境",
    "模型提供商",
    "技能",
    "浏览器",
    "已归档的聊天",
    "外观",
    "快捷键",
    "关于",
  ]);

  // Legacy "ssh" normalized to "environments" and settingsReturnToProject jumped straight to "添加 SSH 环境"
  expect(screen.getByText("添加 SSH 环境")).toBeTruthy();

  const tablist = screen.getByRole("tablist", { name: "设置分类" });
  fireEvent.keyDown(tablist, { key: "ArrowDown" });
  expect(state.setSettingsTab).toHaveBeenCalledWith("providers");

  fireEvent.click(screen.getAllByRole("button", { name: "关闭设置" })[0]);
  expect(state.setModal).toHaveBeenCalledWith("project");
  expect(state.setSettingsReturnToProject).toHaveBeenCalledWith(false);
});

it("filters grouped settings categories by search query (including SSH & Agent keywords), peels Escape on search, and renders Shortcuts and About panes", async () => {
  let currentTab: Workbench["settingsTab"] = "environments";
  const setSettingsTab: Workbench["setSettingsTab"] = vi.fn((next) => {
    currentTab = typeof next === "function" ? next(currentTab) : next;
  });
  const base = makeWorkbench({
    connected: true,
    serverId: "srv-local-1",
    hostConnectionStatus: () => "connected",
    hostSupportsSkillFiles: () => true,
  } as Partial<Workbench>);

  const view = render(
    <AppearanceProvider>
      <SettingsPage
        state={{ ...base, settingsTab: currentTab, setSettingsTab }}
        active
      />
    </AppearanceProvider>,
  );

  const search = screen.getByLabelText("搜索设置") as HTMLInputElement;
  fireEvent.change(search, { target: { value: "ssh" } });
  expect(
    screen.getAllByRole("tab").map((node) => node.textContent?.trim()),
  ).toEqual(["环境"]);

  fireEvent.change(search, { target: { value: "热键" } });
  expect(setSettingsTab).toHaveBeenCalledWith("shortcuts");
  expect(
    screen.getAllByRole("tab").map((node) => node.textContent?.trim()),
  ).toEqual(["快捷键"]);

  view.rerender(
    <AppearanceProvider>
      <SettingsPage
        state={{ ...base, settingsTab: currentTab, setSettingsTab }}
        active
      />
    </AppearanceProvider>,
  );
  expect(screen.getByText("全局与导航")).toBeTruthy();
  expect(screen.getByText("新建任务")).toBeTruthy();

  // First Escape inside non-empty search clears search without closing the Settings modal
  search.focus();
  fireEvent.keyDown(search, { key: "Escape", bubbles: true });
  expect(search.value).toBe("");
  expect(base.setModal).not.toHaveBeenCalled();
  expect(screen.getAllByRole("tab")).toHaveLength(8);

  // Switch to About pane and verify version & server diagnostics render
  view.rerender(
    <AppearanceProvider>
      <SettingsPage
        state={{ ...base, settingsTab: "about", setSettingsTab }}
        active
      />
    </AppearanceProvider>,
  );
  expect(screen.getByText("运行环境")).toBeTruthy();
  expect(screen.getByText("srv-local-1")).toBeTruthy();
  expect(screen.getByText(/co\.latte\.continue/)).toBeTruthy();

  // Unmatched query shows empty hint
  fireEvent.change(search, { target: { value: "nonexistent-setting-xyz" } });
  expect(screen.getByRole("status").textContent).toBe("未找到匹配的设置项");
});
