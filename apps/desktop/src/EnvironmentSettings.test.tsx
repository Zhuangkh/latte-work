// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { EnvironmentSettings } from "./EnvironmentSettings";
import type { Workbench } from "./useWorkbench";

const mocks = vi.hoisted(() => ({
  connect: vi.fn(),
  agentProviders: vi.fn(),
  bindAgentProvider: vi.fn(),
  agentEnvironments: vi.fn(),
  saveAgentEnvironment: vi.fn(),
  chooseIdentityFile: vi.fn(),
}));

vi.mock("./api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./api")>();
  return {
    ...actual,
    connect: mocks.connect,
    agentProviders: mocks.agentProviders,
    bindAgentProvider: mocks.bindAgentProvider,
    agentEnvironments: mocks.agentEnvironments,
    saveAgentEnvironment: mocks.saveAgentEnvironment,
    chooseIdentityFile: mocks.chooseIdentityFile,
  };
});

beforeEach(() => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  mocks.connect.mockResolvedValue({
    kind: "hello",
    server_id: "srv-devbox-1",
    custom_agent_environment: true,
    agents: [
      {
        id: "claude",
        name: "Claude Code",
        detail: "2.1.310",
        available: true,
        provider_protocols: ["anthropic_messages"],
      },
      {
        id: "cursor",
        name: "Cursor CLI",
        detail: "1.4.0",
        available: true,
        provider_protocols: [],
      },
    ],
  });
  mocks.agentProviders.mockResolvedValue({
    kind: "providers",
    providers: [
      {
        id: "p-relay",
        name: "Relay Gateway",
        protocol: "anthropic_messages",
        base_url: "https://relay.example.com",
        auth: "auth_token",
        model: "relay/opus",
        models: [],
        has_secret: true,
      },
    ],
    bindings: [],
  });
  mocks.agentEnvironments.mockResolvedValue({
    claude: { HTTPS_PROXY: "http://127.0.0.1:7890" },
  });
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

function makeState(overrides?: Partial<Workbench>): Workbench {
  return {
    settingsReturnToProject: false,
    hosts: [
      { id: "local", name: "本机", ssh: "", server_path: null },
      {
        id: "devbox",
        name: "Devbox",
        ssh: "user@devbox.internal",
        port: 2222,
        server_path: "",
        auth: "none",
        timeout_profile: "slow_disk",
      },
    ],
    hostErrors: { local: "", devbox: "" },
    hostConnectionStatus: () => "connected",
    saveSshHost: vi.fn().mockResolvedValue(undefined),
    removeSshHost: vi.fn().mockResolvedValue(undefined),
    refreshHost: vi.fn(),
    ...overrides,
  } as unknown as Workbench;
}

it("manages local and SSH environments, inline Default Provider selection, and per-Agent ENV in one unified hierarchy", async () => {
  const state = makeState();
  const onBusy = vi.fn();
  render(<EnvironmentSettings state={state} active onBusy={onBusy} />);

  // Level 1 displays both Local and SSH environments
  expect(screen.getByText("本机")).toBeTruthy();
  expect(screen.getByText("Devbox")).toBeTruthy();
  expect(
    screen.getByText(/user@devbox\.internal:2222 · 默认身份验证 · 慢盘/),
  ).toBeTruthy();

  // Drill into Devbox Environment (Level 2)
  fireEvent.click(screen.getByRole("button", { name: "配置 Devbox" }));
  expect(await screen.findByText("Claude Code")).toBeTruthy();
  expect(screen.getByText("Cursor CLI")).toBeTruthy();
  expect(screen.getByText("ENV · 1")).toBeTruthy();
  expect(screen.getByText("仅 CLI")).toBeTruthy();

  // Update Default Provider via inline ghost Select
  mocks.bindAgentProvider.mockResolvedValue({
    kind: "providers",
    providers: [
      {
        id: "p-relay",
        name: "Relay Gateway",
        protocol: "anthropic_messages",
        base_url: "https://relay.example.com",
        auth: "auth_token",
        model: "relay/opus",
        models: [],
        has_secret: true,
      },
    ],
    bindings: [{ agent: "claude", provider_id: "p-relay", target: null }],
  });

  fireEvent.click(
    screen.getByRole("combobox", { name: "Claude Code 默认提供商" }),
  );
  fireEvent.click(screen.getByRole("option", { name: /Relay Gateway/ }));

  await waitFor(() =>
    expect(mocks.bindAgentProvider).toHaveBeenCalledWith(
      "devbox",
      "claude",
      "p-relay",
    ),
  );
  expect(await screen.findByText("默认 · Relay Gateway")).toBeTruthy();

  // Drill into Claude Code ENV editor and save updated environment variables
  mocks.saveAgentEnvironment.mockResolvedValue({
    HTTPS_PROXY: "http://127.0.0.1:7890",
    NO_PROXY: "localhost",
  });
  fireEvent.click(
    screen.getByRole("button", { name: "配置 Claude Code 环境变量" }),
  );
  const textarea = screen.getByLabelText(
    "Claude Code 环境变量",
  ) as HTMLTextAreaElement;
  expect(textarea.value).toBe("HTTPS_PROXY=http://127.0.0.1:7890");
  fireEvent.change(textarea, {
    target: { value: "HTTPS_PROXY=http://127.0.0.1:7890\nNO_PROXY=localhost" },
  });
  fireEvent.click(screen.getByRole("button", { name: "保存" }));

  await waitFor(() =>
    expect(mocks.saveAgentEnvironment).toHaveBeenCalledWith(
      "devbox",
      "claude",
      {
        HTTPS_PROXY: "http://127.0.0.1:7890",
        NO_PROXY: "localhost",
      },
      undefined,
    ),
  );
  expect(await screen.findByText("ENV · 2")).toBeTruthy();

  // Edit SSH connection directly from Level 2 header and return to Devbox detail
  fireEvent.click(screen.getByRole("button", { name: "编辑连接" }));
  const portInput = screen.getByLabelText("SSH 端口（可选）");
  fireEvent.change(portInput, { target: { value: "2200" } });
  fireEvent.click(screen.getByRole("button", { name: "保存并连接" }));

  await waitFor(() =>
    expect(state.saveSshHost).toHaveBeenCalledWith(
      expect.objectContaining({
        id: "devbox",
        port: 2200,
        timeout_profile: "slow_disk",
      }),
      undefined,
    ),
  );
});

it("adds a new SSH environment and confirms SSH removal inline on Level 1", async () => {
  const state = makeState();
  render(<EnvironmentSettings state={state} active onBusy={() => {}} />);

  // Inline delete confirmation on SSH host (Local has no delete button)
  expect(screen.queryByRole("button", { name: "移除 本机" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "移除 Devbox" }));
  expect(screen.getByText("移除后此环境上的项目将从侧边栏隐藏。")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "确认移除" }));
  await waitFor(() =>
    expect(state.removeSshHost).toHaveBeenCalledWith("devbox"),
  );

  // Add new SSH environment
  fireEvent.click(screen.getByRole("button", { name: "添加" }));
  fireEvent.change(screen.getByLabelText("显示名称"), {
    target: { value: "GPU Cluster" },
  });
  fireEvent.change(screen.getByLabelText("主机名"), {
    target: { value: "ubuntu@gpu.internal" },
  });
  fireEvent.click(screen.getByRole("combobox", { name: "远程操作系统" }));
  fireEvent.click(screen.getByRole("option", { name: "Windows" }));
  const binary = String.raw`C:\Tools\latte-continue-server.exe`;
  fireEvent.change(screen.getByLabelText(/远程 Server 路径/), {
    target: { value: binary },
  });
  fireEvent.click(screen.getByRole("button", { name: "保存并连接" }));

  await waitFor(() =>
    expect(state.saveSshHost).toHaveBeenCalledWith(
      expect.objectContaining({
        name: "GPU Cluster",
        ssh: "ubuntu@gpu.internal",
        platform: "windows",
        server_path: binary,
      }),
      undefined,
    ),
  );
});

it("validates Windows environment keys and preserves the SSH platform on edit", async () => {
  const state = makeState();
  state.hosts[1] = { ...state.hosts[1], platform: "windows" };
  render(<EnvironmentSettings state={state} active onBusy={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "配置 Devbox" }));
  fireEvent.click(
    await screen.findByRole("button", { name: "配置 Claude Code 环境变量" }),
  );
  const field = screen.getByLabelText("Claude Code 环境变量");
  fireEvent.change(field, { target: { value: "PATH=one\nPath=two" } });
  expect(
    (screen.getByRole("button", { name: "保存" }) as HTMLButtonElement)
      .disabled,
  ).toBe(true);
  const valid = { HTTPS_PROXY: "http://proxy.test" };
  mocks.saveAgentEnvironment.mockResolvedValue(valid);
  fireEvent.change(field, {
    target: { value: "HTTPS_PROXY=http://proxy.test" },
  });
  fireEvent.click(screen.getByRole("button", { name: "保存" }));
  await waitFor(() =>
    expect(mocks.saveAgentEnvironment).toHaveBeenCalledWith(
      "devbox",
      "claude",
      valid,
      "windows",
    ),
  );
  fireEvent.click(await screen.findByRole("button", { name: "编辑连接" }));
  fireEvent.click(screen.getByRole("button", { name: "保存并连接" }));
  await waitFor(() =>
    expect(state.saveSshHost).toHaveBeenCalledWith(
      expect.objectContaining({ platform: "windows" }),
      undefined,
    ),
  );
});
