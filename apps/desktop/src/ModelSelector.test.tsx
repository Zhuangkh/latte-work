// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { createRef } from "react";
import { ModelPicker, type ModelPickerHandle } from "./ModelPicker";
import { ModelSelector, type ModelOption } from "./ModelSelector";
import type { Response } from "./protocol";

const request = vi.hoisted(() => vi.fn());
const agentProviders = vi.hoisted(() => vi.fn());
vi.mock("./api", () => ({ request, agentProviders, message: String }));

beforeAll(() => {
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  vi.useRealTimers();
});

const options = [
  { value: "", label: "default" },
  {
    value: "gpt",
    label: "GPT Test",
    variants: [
      { value: "gpt", label: "Standard", description: "475K context" },
      { value: "backend-large", label: "Max", description: "800K context" },
    ],
  },
  { value: "seed", label: "Seed" },
];

it.each([200000, undefined])(
  "shows the full model name, ID and concise supported context (%s) without selecting on hover",
  (contextWindow) => {
    vi.useFakeTimers();
    const onChange = vi.fn();
    const fullName =
      "A complete model name that is truncated in the compact menu";
    render(
      <ModelSelector
        value="gateway/full-model-id"
        options={[
          { value: "gateway/full-model-id", label: fullName, contextWindow },
        ]}
        onChange={onChange}
        effort={null}
        levels={[]}
        onEffortChange={vi.fn()}
        disabled={false}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Model" }));
    const row = screen.getByRole("menuitemradio", { name: fullName });
    fireEvent.mouseEnter(row);
    expect(screen.queryByRole("tooltip")).toBeNull();
    act(() => vi.advanceTimersByTime(350));
    const hint = screen.getByRole("tooltip");
    expect(hint.textContent).toContain(fullName);
    expect(hint.textContent).toContain("gateway/full-model-id");
    expect(hint.textContent).toContain(
      contextWindow ? "支持的上下文：200K" : "支持的上下文：未提供",
    );
    expect(row.getAttribute("aria-describedby")).toBe(hint.id);
    expect(onChange).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(row);
    fireEvent.mouseLeave(row);
    expect(screen.queryByRole("tooltip")).toBeNull();
    fireEvent.mouseEnter(row);
    fireEvent.keyDown(window, { key: "Escape" });
    act(() => vi.advanceTimersByTime(350));
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(screen.queryByRole("menu")).toBeNull();
  },
);

it("renders bracketed [1m] closed trigger without provider prefix, shows '200K  1M' hover tooltip, and switches 200K / 1M via bottom Segmented bar", () => {
  vi.useFakeTimers();
  const onChange = vi.fn();
  const claudeOptions = [
    {
      value: "claude-opus-4-6",
      label: "claude-opus",
      description: "Claude-opus-4-6",
      contextWindow: 200_000,
      variants: [
        { value: "claude-opus-4-6", label: "默认", contextWindow: 200_000 },
        { value: "claude-opus-4-6[1m]", label: "1M", contextWindow: 1_000_000 },
      ],
    },
    {
      value: "claude-haiku-4-5",
      label: "claude-haiku",
      description: "Claude-haiku-4-5",
      contextWindow: 200_000,
    },
  ];
  const view = render(
    <ModelSelector
      value="claude-opus-4-6[1m]"
      options={claudeOptions}
      onChange={onChange}
      effort="xhigh"
      levels={["low", "medium", "high", "xhigh"]}
      onEffortChange={vi.fn()}
      providerLabel="Anthropic Official"
      allowProviderSwitch={false}
      disabled={false}
    />,
  );

  // Closed model trigger shows clean `claude-opus[1m]` with zero Provider prefix
  const modelTrigger = screen.getByRole("button", { name: "Model" });
  expect(modelTrigger.textContent).toBe("claude-opus[1m]");
  expect(modelTrigger.title).toBe("claude-opus[1m]");

  // Independent fixed-width Effort trigger shows `xhigh`
  const effortTrigger = screen.getByRole("button", {
    name: "Reasoning effort",
  });
  expect(effortTrigger.textContent).toBe("xhigh");

  fireEvent.click(modelTrigger);
  const menu = screen.getByRole("menu", { name: "Model" });
  // Static locked Provider header has no "切换", no "已锁定", and is not a button
  expect(within(menu).getByText("Anthropic Official")).toBeTruthy();
  expect(
    within(menu).queryByRole("button", { name: "切换模型提供商" }),
  ).toBeNull();
  expect(menu.textContent).not.toContain("已锁定");
  expect(menu.textContent).not.toContain("切换");
  expect(menu.textContent).not.toContain("最高");

  // Dual display preserved (`claude-opus` + `Claude-opus-4-6`) with no `>` mode chevron
  const opusRow = within(menu).getByRole("menuitemradio", {
    name: /claude-opus/,
  });
  expect(opusRow.querySelector(".model-option-name")?.textContent).toBe(
    "claude-opus",
  );
  expect(opusRow.querySelector(".model-option-alias")?.textContent).toBe(
    "Claude-opus-4-6",
  );
  expect(opusRow.querySelector(".model-option-chevron")).toBeNull();

  // Hover detail card displays single concise line `支持的上下文：200K  1M`
  fireEvent.mouseEnter(opusRow);
  act(() => vi.advanceTimersByTime(350));
  const tooltip = screen.getByRole("tooltip");
  expect(tooltip.textContent).toContain("claude-opus");
  expect(tooltip.textContent).toContain("claude-opus-4-6");
  expect(tooltip.textContent).toContain("支持的上下文：200K  1M");

  // Bottom Context Window Segmented bar switches between 200K and 1M
  const seg200k = within(menu).getByRole("radio", { name: "200K" });
  const seg1m = within(menu).getByRole("radio", { name: "1M" });
  expect(seg1m.getAttribute("aria-checked")).toBe("true");
  fireEvent.click(seg200k);
  expect(onChange).toHaveBeenCalledWith("claude-opus-4-6");

  // When a 200K-only model is active, the 1M segment is disabled
  view.rerender(
    <ModelSelector
      value="claude-haiku-4-5"
      options={claudeOptions}
      onChange={onChange}
      effort="xhigh"
      levels={["low", "medium", "high", "xhigh"]}
      onEffortChange={vi.fn()}
      providerLabel="Anthropic Official"
      allowProviderSwitch={false}
      disabled={false}
    />,
  );
  expect(
    (within(menu).getByRole("radio", { name: "1M" }) as HTMLButtonElement)
      .disabled,
  ).toBe(true);
});

it("switches Providers in-place inside a fixed-size popover in New Chat without resizing the outer box", () => {
  const onProviderChange = vi.fn();
  render(
    <ModelSelector
      value="relay/opus"
      options={[{ value: "relay/opus", label: "relay/opus" }]}
      onChange={vi.fn()}
      effort={null}
      levels={["low", "high"]}
      onEffortChange={vi.fn()}
      providerLabel="Relay Gateway"
      providerValue="relay"
      providerOptions={[
        { value: "cli", label: "沿用 Agent CLI 配置" },
        { value: "relay", label: "Relay Gateway" },
        { value: "anthropic", label: "Anthropic Official" },
      ]}
      allowProviderSwitch
      onProviderChange={onProviderChange}
      disabled={false}
    />,
  );

  fireEvent.click(screen.getByRole("button", { name: "Model" }));
  const menu = screen.getByRole("menu", { name: "Model" });
  const beforeWidth = menu.style.width;
  const beforeHeight = menu.style.height;
  expect(beforeWidth).toBe("268px");
  expect(beforeHeight).toBe("244px");

  // Click interactive Provider header -> refreshes middle list in-place with zero box resize
  const provTrigger = within(menu).getByRole("button", {
    name: "切换模型提供商",
  });
  expect(provTrigger.textContent).toBe("Relay Gateway");
  fireEvent.click(provTrigger);
  expect(menu.style.width).toBe(beforeWidth);
  expect(menu.style.height).toBe(beforeHeight);

  // Filter providers in-place and pick Anthropic Official
  const search = within(menu).getByLabelText("搜索提供商");
  fireEvent.change(search, { target: { value: "Anthropic" } });
  fireEvent.click(
    within(menu).getByRole("menuitemradio", { name: "Anthropic Official" }),
  );
  expect(onProviderChange).toHaveBeenCalledWith("anthropic");
  // Collapses back to model list in-place at the exact same dimensions
  expect(menu.style.width).toBe(beforeWidth);
  expect(menu.style.height).toBe(beforeHeight);
  expect(within(menu).getByLabelText("搜索模型")).toBeTruthy();
});

it("shows mode-specific context on keyboard focus for non-1M native modes and dismisses on scroll and disabling", () => {
  vi.useFakeTimers();
  const props = {
    value: "backend-large",
    options: [
      {
        value: "gpt",
        label: "Complete GPT name",
        variants: [
          { value: "gpt", label: "Standard", contextWindow: 475000 },
          { value: "backend-large", label: "Max", contextWindow: 800000 },
        ],
      },
    ],
    onChange: vi.fn(),
    effort: null,
    levels: [],
    onEffortChange: vi.fn(),
    disabled: false,
  };
  const view = render(<ModelSelector {...props} />);
  fireEvent.click(screen.getByRole("button", { name: "Model" }));
  act(() => vi.advanceTimersByTime(350));
  expect(screen.getByRole("tooltip").textContent).toContain(
    "支持的上下文：475K  800K",
  );
  fireEvent.keyDown(window, { key: "ArrowRight" });
  act(() => vi.advanceTimersByTime(350));
  const hint = screen.getByRole("tooltip");
  expect(hint.textContent).toContain("Complete GPT name / Max");
  expect(hint.textContent).toContain("backend-large");
  expect(hint.textContent).toContain("支持的上下文：800K");
  fireEvent.scroll(screen.getByRole("menu", { name: "Model mode" }));
  expect(screen.queryByRole("tooltip")).toBeNull();
  fireEvent.mouseEnter(screen.getByRole("menuitemradio", { name: "Max" }));
  act(() => vi.advanceTimersByTime(350));
  expect(screen.getByRole("tooltip")).toBeTruthy();
  view.rerender(<ModelSelector {...props} disabled />);
  expect(screen.queryByRole("tooltip")).toBeNull();
  expect(screen.queryByRole("menu")).toBeNull();
});

it.each(["click", "ArrowRight"])(
  "previews non-1M backend modes on hover without stealing focus, then enters via %s",
  (enter) => {
    render(
      <ModelSelector
        value="seed"
        options={options}
        onChange={vi.fn()}
        effort="high"
        levels={["low", "high"]}
        onEffortChange={vi.fn()}
        disabled={false}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Model" }));
    const group = screen.getByRole("menuitemradio", { name: "GPT Test" });
    const seed = screen.getByRole("menuitemradio", { name: "Seed" });
    fireEvent.mouseEnter(group);
    expect(screen.getByRole("menu", { name: "Model mode" })).toBeTruthy();
    expect(document.activeElement).toBe(group);
    fireEvent.keyDown(window, { key: "ArrowDown" });
    expect(document.activeElement).toBe(seed);
    expect(screen.queryByRole("menu", { name: "Model mode" })).toBeNull();
    fireEvent.mouseEnter(group);
    if (enter === "click") fireEvent.click(group);
    else fireEvent.keyDown(window, { key: enter });
    expect(document.activeElement).toBe(
      screen.getByRole("menuitemradio", { name: "Standard 475K context" }),
    );
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(group);
  },
);

it("opens the independent fixed-width Effort menu with 'auto' + '跟随 Agent' alias and selects effort levels", () => {
  const onEffortChange = vi.fn();
  render(
    <ModelSelector
      value="seed"
      options={options}
      onChange={vi.fn()}
      effort={null}
      levels={["low", "medium", "high", "xhigh", "max"]}
      onEffortChange={onEffortChange}
      disabled={false}
    />,
  );
  const effortTrigger = screen.getByRole("button", {
    name: "Reasoning effort",
  });
  expect(effortTrigger.textContent).toBe("auto");
  fireEvent.click(effortTrigger);
  const effortMenu = screen.getByRole("menu", { name: "Reasoning effort" });
  const autoOption = within(effortMenu).getByRole("menuitemradio", {
    name: "auto 跟随 Agent",
  });
  expect(autoOption.getAttribute("aria-checked")).toBe("true");
  expect(autoOption.querySelector(".model-option-name")?.textContent).toBe(
    "auto",
  );
  expect(autoOption.querySelector(".model-option-alias")?.textContent).toBe(
    "跟随 Agent",
  );
  fireEvent.click(
    within(effortMenu).getByRole("menuitemradio", { name: "xhigh" }),
  );
  expect(onEffortChange).toHaveBeenCalledWith("xhigh");
  expect(screen.queryByRole("menu", { name: "Reasoning effort" })).toBeNull();
});

it("shows the native default model on the closed trigger without changing its empty value", () => {
  render(
    <ModelSelector
      value=""
      options={[{ value: "", label: "default · GPT-6.1 Sol" }]}
      onChange={vi.fn()}
      effort={null}
      levels={[]}
      onEffortChange={vi.fn()}
      disabled={false}
    />,
  );
  const trigger = screen.getByRole("button", { name: "Model" });
  expect(trigger.textContent).toContain("default · GPT-6.1 Sol");
});

it("marks only explicitly confirmed unavailable models and preserves unverified IDs", () => {
  const view = render(
    <ModelSelector
      value="gemini-4-neon-high"
      options={[]}
      onChange={vi.fn()}
      effort={null}
      levels={[]}
      onEffortChange={vi.fn()}
      disabled={false}
    />,
  );
  const trigger = screen.getByRole("button", { name: "Model" });
  expect(trigger.textContent).toContain("gemini-4-neon-high");
  expect(trigger.textContent).not.toContain("模型不可用");
  view.rerender(
    <ModelSelector
      value="legacy-neon"
      options={[
        {
          value: "legacy-neon",
          label: "legacy-neon (unavailable)",
          unavailable: true,
        },
      ]}
      onChange={vi.fn()}
      effort={null}
      levels={[]}
      onEffortChange={vi.fn()}
      disabled={false}
    />,
  );
  expect(trigger.textContent).toContain("模型不可用");
  expect(trigger.textContent).not.toContain("legacy-neon");
  expect(trigger.title).toContain("legacy-neon");
});

it("treats an empty variants list as a direct model choice", () => {
  const change = vi.fn();
  render(
    <ModelSelector
      value="seed"
      options={[{ value: "seed", label: "Seed", variants: [] }]}
      onChange={change}
      effort={null}
      levels={[]}
      onEffortChange={vi.fn()}
      disabled={false}
    />,
  );
  const trigger = screen.getByRole("button", { name: "Model" });
  expect(trigger.title).toBe("Seed");
  fireEvent.click(trigger);
  fireEvent.click(screen.getByRole("menuitemradio", { name: "Seed" }));
  expect(change).toHaveBeenCalledWith("seed");
  expect(screen.queryByRole("menu")).toBeNull();
});

it("opens model modes separately from reasoning and selects the native backend ID", () => {
  const model = vi.fn(),
    effort = vi.fn();
  render(
    <ModelSelector
      value="gpt"
      options={options}
      onChange={model}
      effort="high"
      levels={["low", "high"]}
      onEffortChange={effort}
      disabled={false}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Model" }));
  const group = screen.getByRole("menuitemradio", { name: "GPT Test" });
  expect(document.activeElement).toBe(group);
  fireEvent.keyDown(window, { key: "ArrowRight" });
  const menu = screen.getByRole("menu", { name: "Model mode" });
  expect(
    within(menu)
      .getByRole("menuitemradio", { name: "Standard 475K context" })
      .getAttribute("aria-checked"),
  ).toBe("true");
  fireEvent.keyDown(window, { key: "ArrowDown" });
  fireEvent.keyDown(window, { key: "Enter" });
  expect(model).toHaveBeenCalledWith("backend-large");
  expect(effort).not.toHaveBeenCalled();
  expect(screen.queryByRole("menu")).toBeNull();
});

it("restores Max, returns focus a level at a time, and closes when disabled", () => {
  const props = {
    value: "backend-large",
    options,
    onChange: vi.fn(),
    effort: null,
    levels: ["high" as const],
    onEffortChange: vi.fn(),
    disabled: false,
  };
  const view = render(<ModelSelector {...props} />);
  const trigger = screen.getByRole("button", { name: "Model" });
  expect(trigger.title).toBe("GPT Test / Max");
  fireEvent.click(trigger);
  const group = screen.getByRole("menuitemradio", { name: "GPT Test" });
  expect(group.getAttribute("aria-checked")).toBe("true");
  fireEvent.click(group);
  expect(document.activeElement?.textContent).toBe("Max800K context");
  fireEvent.keyDown(window, { key: "Escape" });
  expect(document.activeElement).toBe(group);
  expect(screen.queryByRole("menu", { name: "Model mode" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Reasoning effort" }));
  expect(screen.getByRole("menu", { name: "Reasoning effort" })).toBeTruthy();
  expect(screen.queryByRole("menu", { name: "Model" })).toBeNull();
  view.rerender(<ModelSelector {...props} disabled />);
  expect(screen.queryByRole("menu")).toBeNull();
  expect((trigger as HTMLButtonElement).disabled).toBe(true);
});

it("refreshes the catalog in the open menu, supports /effort command opening, and recovers from a failed refresh", async () => {
  const catalog = (model: string): Response => ({
    kind: "models",
    models: [model],
    provider: null,
    default_model: model,
    effort_levels: ["medium"],
    model_labels: {},
  });
  const responses: {
    resolve: (value: Response) => void;
    reject: (error: Error) => void;
  }[] = [];
  request.mockReset();
  request.mockImplementation(
    () =>
      new Promise<Response>((resolve, reject) =>
        responses.push({ resolve, reject }),
      ),
  );
  const ref = createRef<ModelPickerHandle>();
  const onChange = vi.fn();
  const onReadyChange = vi.fn();
  render(
    <ModelPicker
      ref={ref}
      hostId="local"
      projectId="project"
      agent="codex"
      connected
      settingsOpen={false}
      value={null}
      onChange={onChange}
      effort={null}
      onEffortChange={vi.fn()}
      onReadyChange={onReadyChange}
      disabled={false}
    />,
  );
  const trigger = screen.getByRole("button", { name: "Model" });
  fireEvent.click(trigger);
  expect(request).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("status").textContent).toBe("正在刷新模型…");
  await act(async () => responses[0].resolve(catalog("gpt-old")));
  expect(screen.getByRole("menuitemradio", { name: "gpt-old" })).toBeTruthy();

  fireEvent.click(trigger);
  fireEvent.click(trigger);
  expect(request).toHaveBeenLastCalledWith("local", {
    method: "models",
    agent: "codex",
    model: null,
    project_id: "project",
  });
  expect(request).toHaveBeenCalledTimes(2);
  expect(screen.queryByRole("menuitemradio", { name: "gpt-old" })).toBeNull();
  expect(onReadyChange).toHaveBeenLastCalledWith(
    expect.objectContaining({ ready: false }),
  );

  await act(async () => responses[1].reject(new Error("network")));
  expect(screen.getByRole("status").textContent).toBe("刷新失败，使用上次列表");
  expect(screen.getByRole("menuitemradio", { name: "default" })).toBe(
    document.activeElement,
  );
  expect(onReadyChange).toHaveBeenLastCalledWith(
    expect.objectContaining({ ready: true }),
  );
  fireEvent.click(screen.getByRole("menuitemradio", { name: "gpt-old" }));
  expect(onChange).toHaveBeenCalledWith("gpt-old");
  expect(document.activeElement).toBe(trigger);
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  expect(request).toHaveBeenCalledTimes(3);
  await act(async () => responses[2].resolve(catalog("gpt-new")));
  const latest = screen.getByRole("menuitemradio", { name: "gpt-new" });
  expect(screen.queryByRole("menuitemradio", { name: "gpt-old" })).toBeNull();
  expect(onReadyChange).toHaveBeenLastCalledWith(
    expect.objectContaining({ ready: true }),
  );
  fireEvent.click(latest);
  expect(onChange).toHaveBeenCalledWith("gpt-new");

  let opening: ReturnType<ModelPickerHandle["openMenu"]> | undefined;
  act(() => {
    opening = ref.current?.openMenu("effort");
  });
  expect(request).toHaveBeenCalledTimes(4);
  expect(screen.queryByRole("menu", { name: "Reasoning effort" })).toBeNull();
  await act(async () => responses[3].resolve(catalog("gpt-new")));
  await expect(opening).resolves.toBeNull();
  expect(request).toHaveBeenCalledTimes(4);
  const effortMenu = screen.getByRole("menu", { name: "Reasoning effort" });
  expect(document.activeElement).toBe(
    within(effortMenu).getByRole("menuitemradio", { name: "auto 跟随 Agent" }),
  );
});

it("lets the user clear an effort override even when the model's levels could not be fetched", () => {
  const onEffortChange = vi.fn();
  render(
    <ModelSelector
      options={[{ value: "haiku", label: "Haiku" }]}
      value="haiku"
      onChange={vi.fn()}
      levels={[]}
      effort="high"
      canResetEffort
      onEffortChange={onEffortChange}
      disabled={false}
    />,
  );
  const effortTrigger = screen.getByRole("button", {
    name: "Reasoning effort",
  });
  fireEvent.click(effortTrigger);
  const menu = screen.getByRole("menu", { name: "Reasoning effort" });
  const followAgent = within(menu).getByRole("menuitemradio", {
    name: "auto 跟随 Agent",
  });
  expect(within(menu).getAllByRole("menuitemradio")).toEqual([followAgent]);
  expect(document.activeElement).toBe(followAgent);
  fireEvent.keyDown(followAgent, { key: "Enter" });
  expect(onEffortChange).toHaveBeenCalledWith(null);
  expect(document.activeElement).toBe(effortTrigger);
});

it("renders checkmarks only on active choices and keeps non-1M variant chevrons at the trailing edge", () => {
  render(
    <ModelSelector
      value="backend-large"
      options={options}
      onChange={vi.fn()}
      effort="high"
      levels={["low", "high"]}
      onEffortChange={vi.fn()}
      disabled={false}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Model" }));
  const seed = screen.getByRole("menuitemradio", { name: "Seed" });
  expect(seed.querySelector(".model-option-check")).toBeNull();
  const group = screen.getByRole("menuitemradio", { name: "GPT Test" });
  const icons = Array.from(group.querySelectorAll("svg"));
  expect(icons).toHaveLength(2);
  expect(icons[0]?.classList.contains("model-option-check")).toBe(true);
  expect(icons[1]?.classList.contains("model-option-chevron")).toBe(true);
});

it("supports pure-keyboard Provider switching and 200K / 1M context window toggling", () => {
  const onChange = vi.fn();
  const onProviderChange = vi.fn();
  const contextOptions: ModelOption[] = [
    {
      value: "claude-opus-4-6",
      label: "Claude Opus 4.6",
      contextWindow: 200_000,
      variants: [
        {
          value: "claude-opus-4-6",
          label: "默认",
          contextWindow: 200_000,
        },
        {
          value: "claude-opus-4-6[1m]",
          label: "1M",
          contextWindow: 1_000_000,
        },
      ],
    },
  ];
  const view = render(
    <ModelSelector
      value="claude-opus-4-6"
      options={contextOptions}
      onChange={onChange}
      effort={null}
      levels={[]}
      onEffortChange={vi.fn()}
      providerLabel="Relay Gateway"
      providerValue="p-relay"
      providerOptions={[
        { value: "cli", label: "沿用 Agent CLI 配置" },
        { value: "p-relay", label: "Relay Gateway" },
        { value: "p-anthropic", label: "Anthropic Official" },
      ]}
      allowProviderSwitch
      onProviderChange={onProviderChange}
      disabled={false}
    />,
  );

  const modelTrigger = screen.getByRole("button", { name: "Model" });
  fireEvent.keyDown(modelTrigger, { key: "ArrowDown" });
  const opusOption = screen.getByRole("menuitemradio", {
    name: "Claude Opus 4.6",
  });
  expect(document.activeElement).toBe(opusOption);

  // 1. Tab reaches the 200K / 1M context radio group, and ArrowRight / ArrowLeft toggles 1M <-> 200K.
  fireEvent.keyDown(window, { key: "Tab" });
  const radio200k = screen.getByRole("radio", { name: "200K" });
  const radio1m = screen.getByRole("radio", { name: "1M" });
  expect(document.activeElement).toBe(radio200k);

  fireEvent.keyDown(window, { key: "ArrowRight" });
  expect(onChange).toHaveBeenLastCalledWith("claude-opus-4-6[1m]");
  expect(document.activeElement).toBe(radio1m);

  view.rerender(
    <ModelSelector
      value="claude-opus-4-6[1m]"
      options={contextOptions}
      onChange={onChange}
      effort={null}
      levels={[]}
      onEffortChange={vi.fn()}
      providerLabel="Relay Gateway"
      providerValue="p-relay"
      providerOptions={[
        { value: "cli", label: "沿用 Agent CLI 配置" },
        { value: "p-relay", label: "Relay Gateway" },
        { value: "p-anthropic", label: "Anthropic Official" },
      ]}
      allowProviderSwitch
      onProviderChange={onProviderChange}
      disabled={false}
    />,
  );
  fireEvent.keyDown(window, { key: "ArrowLeft" });
  expect(onChange).toHaveBeenLastCalledWith("claude-opus-4-6");

  // 2. ArrowUp from context radio returns to model list, and another ArrowUp reaches Provider switcher.
  fireEvent.keyDown(window, { key: "ArrowUp" });
  expect(document.activeElement?.getAttribute("role")).toBe("menuitemradio");
  fireEvent.keyDown(window, { key: "ArrowUp" });
  const providerTrigger = screen.getByRole("button", {
    name: "切换模型提供商",
  });
  expect(document.activeElement).toBe(providerTrigger);

  // 3. Enter opens Provider list in-place, ArrowDown + Enter selects "Anthropic Official" via keyboard.
  fireEvent.keyDown(window, { key: "Enter" });
  expect(document.activeElement).toBe(
    screen.getByRole("menuitemradio", { name: "Relay Gateway" }),
  );
  fireEvent.keyDown(window, { key: "ArrowDown" });
  expect(document.activeElement).toBe(
    screen.getByRole("menuitemradio", { name: "Anthropic Official" }),
  );
  fireEvent.keyDown(window, { key: "Enter" });
  expect(onProviderChange).toHaveBeenCalledWith("p-anthropic");
  expect(
    screen.getByRole("menuitemradio", { name: "Claude Opus 4.6" }),
  ).toBeTruthy();
});
