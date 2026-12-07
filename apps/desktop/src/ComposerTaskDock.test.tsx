// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ComposerTaskDrawer,
  ComposerTaskTriggers,
  useComposerTaskDock,
} from "./ComposerTaskDock";
import type { BackgroundTask, Subagent } from "./protocol";
import type { SubagentsState } from "./useSubagents";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function makeSubagent(overrides: Partial<Subagent> = {}): Subagent {
  return {
    id: "sub-1",
    native_id: "native-sub-1",
    tool_use_id: "tool-sub-1",
    title: "检查工作区结构",
    agent_type: "Explore",
    status: "running",
    summary: null,
    last_tool: "Read",
    started_at: 100_000,
    updated_at: 105_000,
    ...overrides,
  };
}

function makeBackgroundTask(
  overrides: Partial<BackgroundTask> = {},
): BackgroundTask {
  return {
    id: "bg-1",
    native_id: "bg-1",
    tool_use_id: "tool-bg-1",
    title: "运行集成测试",
    command: "cargo test --test e2e",
    status: "running",
    summary: null,
    started_at: 100_000,
    updated_at: 105_000,
    ...overrides,
  };
}

function Harness({
  scope = "local:s1",
  state,
  hidden = false,
  mainRunning = false,
  onOpenSubagents,
  onOpenSubagent,
}: {
  scope?: string;
  state?: SubagentsState;
  hidden?: boolean;
  mainRunning?: boolean;
  onOpenSubagents?: () => void;
  onOpenSubagent?: (task: Subagent) => void;
}) {
  const dock = useComposerTaskDock(scope, state, hidden);
  return (
    <div className="composer-wrap">
      <div className="composer-context">
        <ComposerTaskTriggers dock={dock} mainRunning={mainRunning} />
        <ComposerTaskDrawer
          dock={dock}
          onOpenSubagents={onOpenSubagents}
          onOpenSubagent={onOpenSubagent}
        />
      </div>
      <button type="button" data-testid="outside-button">
        外部区域
      </button>
    </div>
  );
}

describe("ComposerTaskDock", () => {
  it("renders nothing when idle or when tasks are completed, stopped, failed, or unknown", () => {
    const state: SubagentsState = {
      tasks: [
        makeSubagent({ id: "done", status: "completed" }),
        makeSubagent({ id: "unknown", status: "unknown" }),
      ],
      backgroundTasks: [
        makeBackgroundTask({ id: "bg-done", status: "completed" }),
        makeBackgroundTask({ id: "bg-stopped", status: "stopped" }),
        makeBackgroundTask({ id: "bg-unknown", status: "unknown" }),
      ],
      loading: false,
      error: "",
      truncated: false,
    };

    const { container } = render(<Harness state={state} />);
    expect(screen.queryByRole("group", { name: "运行中的任务" })).toBeNull();
    expect(container.querySelector(".composer-task-drawer")).toBeNull();
  });

  it("renders borderless ghost triggers, opens an anchored popover, and ticks elapsed durations", () => {
    vi.useFakeTimers();
    vi.setSystemTime(165_000);

    const openSubagent = vi.fn();
    const openSubagents = vi.fn();
    const sub1 = makeSubagent({
      id: "sub-1",
      title: "检查协议定义",
      agent_type: "Explore",
      last_tool: "Grep",
      started_at: 100_000,
    });
    const sub2 = makeSubagent({
      id: "sub-2",
      title: "核对单元测试",
      status: "paused",
      agent_type: undefined,
      last_tool: "Bash",
      started_at: 150_000,
    });
    const bg1 = makeBackgroundTask({
      id: "bg-1",
      title: "后台回归测试",
      command: "npm test -- --watch",
      started_at: 120_000,
    });

    const state: SubagentsState = {
      tasks: [
        sub1,
        sub2,
        makeSubagent({ id: "sub-done", status: "completed" }),
      ],
      backgroundTasks: [bg1],
      loading: false,
      error: "",
      truncated: false,
    };

    const { container } = render(
      <Harness
        state={state}
        onOpenSubagent={openSubagent}
        onOpenSubagents={openSubagents}
      />,
    );

    const subTrigger = screen.getByRole("button", { name: /子智能体/ });
    const bgTrigger = screen.getByRole("button", { name: /后台任务/ });

    expect(subTrigger.classList.contains("ui-btn--ghost")).toBe(true);
    expect(subTrigger.classList.contains("ui-btn--subtle")).toBe(false);
    expect(bgTrigger.classList.contains("ui-btn--ghost")).toBe(true);
    expect(subTrigger.getAttribute("aria-expanded")).toBe("false");
    expect(bgTrigger.getAttribute("aria-expanded")).toBe("false");
    expect(within(subTrigger).getByText("2")).toBeTruthy();
    expect(within(bgTrigger).getByText("1")).toBeTruthy();
    expect(container.querySelector(".composer-task-drawer")).toBeNull();

    // Expand subagents popover inside .composer-context
    fireEvent.click(subTrigger);
    expect(subTrigger.getAttribute("aria-expanded")).toBe("true");
    const subDrawer = screen.getByRole("region", { name: "运行中的子智能体" });
    expect(subDrawer.closest(".composer-context")).not.toBeNull();
    expect(within(subDrawer).getByText("检查协议定义")).toBeTruthy();
    expect(within(subDrawer).getByText("Explore · Grep")).toBeTruthy();
    expect(within(subDrawer).getByText("1m5s")).toBeTruthy();
    // Paused subagent must not display last_tool per design contract
    expect(within(subDrawer).queryByText(/Bash/)).toBeNull();

    // Clicking a subagent row opens its detail tab and closes the floating popover
    fireEvent.click(
      within(subDrawer).getByRole("button", { name: /检查协议定义/ }),
    );
    expect(openSubagent).toHaveBeenCalledWith(sub1);
    expect(container.querySelector(".composer-task-drawer")).toBeNull();

    // Reopen and click "view all" -> opens workspace Subagents tab and closes popover
    fireEvent.click(subTrigger);
    const reopenedSubDrawer = screen.getByRole("region", {
      name: "运行中的子智能体",
    });
    fireEvent.click(
      within(reopenedSubDrawer).getByRole("button", { name: "查看全部" }),
    );
    expect(openSubagents).toHaveBeenCalledOnce();
    expect(container.querySelector(".composer-task-drawer")).toBeNull();

    // Open background-tasks popover and switch directly between triggers
    fireEvent.click(subTrigger);
    fireEvent.click(bgTrigger);
    expect(subTrigger.getAttribute("aria-expanded")).toBe("false");
    expect(bgTrigger.getAttribute("aria-expanded")).toBe("true");
    const bgDrawer = screen.getByRole("region", { name: "运行中的后台任务" });
    expect(within(bgDrawer).getByText("后台回归测试")).toBeTruthy();
    expect(within(bgDrawer).getByText("npm test -- --watch")).toBeTruthy();
    expect(within(bgDrawer).getByText("45s")).toBeTruthy();

    // Live 1s elapsed timer updates while open
    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    expect(within(bgDrawer).getByText("48s")).toBeTruthy();

    // Escape collapses the popover even when focus stays on the trigger, restoring focus
    subTrigger.focus();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(container.querySelector(".composer-task-drawer")).toBeNull();
    expect(document.activeElement).toBe(bgTrigger);
  });

  it("dismisses on outside pointerdown and clamps horizontal anchor within composer-context", () => {
    const state: SubagentsState = {
      tasks: [makeSubagent({ id: "sub-1", status: "running" })],
      backgroundTasks: [makeBackgroundTask({ id: "bg-1", status: "running" })],
      loading: false,
      error: "",
      truncated: false,
    };

    const { container } = render(<Harness state={state} />);
    const contextEl =
      container.querySelector<HTMLElement>(".composer-context")!;
    const bgTrigger = screen.getByRole("button", { name: /后台任务/ });

    vi.spyOn(contextEl, "getBoundingClientRect").mockReturnValue({
      x: 40,
      y: 300,
      left: 40,
      top: 300,
      right: 440,
      bottom: 328,
      width: 400,
      height: 28,
      toJSON: () => ({}),
    });
    vi.spyOn(bgTrigger, "getBoundingClientRect").mockReturnValue({
      x: 160,
      y: 300,
      left: 160,
      top: 300,
      right: 260,
      bottom: 328,
      width: 100,
      height: 28,
      toJSON: () => ({}),
    });

    fireEvent.click(bgTrigger);
    const drawer = screen.getByRole("region", { name: "运行中的后台任务" });
    Object.defineProperty(drawer, "offsetWidth", {
      configurable: true,
      value: 360,
    });
    act(() => {
      window.dispatchEvent(new Event("resize"));
    });
    // rawLeft = 160 - 40 = 120; maxLeft = 400 - 360 = 40 -> clamped to 40px
    expect(drawer.style.left).toBe("40px");

    // Clicking outside dismisses without stealing focus back to trigger
    const outsideButton = screen.getByTestId("outside-button");
    outsideButton.focus();
    fireEvent.pointerDown(outsideButton);
    expect(container.querySelector(".composer-task-drawer")).toBeNull();
    expect(document.activeElement).toBe(outsideButton);
  });

  it("auto-collapses and hides as soon as active tasks finish or the session changes", () => {
    const activeState: SubagentsState = {
      tasks: [],
      backgroundTasks: [makeBackgroundTask({ id: "bg-1", status: "running" })],
      loading: false,
      error: "",
      truncated: false,
    };
    const finishedState: SubagentsState = {
      tasks: [],
      backgroundTasks: [],
      loading: false,
      error: "",
      truncated: false,
    };

    const view = render(<Harness scope="local:s1" state={activeState} />);
    fireEvent.click(screen.getByRole("button", { name: /后台任务/ }));
    expect(
      screen.getByRole("region", { name: "运行中的后台任务" }),
    ).toBeTruthy();

    // Task finishes -> popover and trigger both disappear
    view.rerender(<Harness scope="local:s1" state={finishedState} />);
    expect(
      screen.queryByRole("region", { name: "运行中的后台任务" }),
    ).toBeNull();
    expect(screen.queryByRole("button", { name: /后台任务/ })).toBeNull();

    // A later background task in the same session starts collapsed again
    view.rerender(<Harness scope="local:s1" state={activeState} />);
    expect(
      screen
        .getByRole("button", { name: /后台任务/ })
        .getAttribute("aria-expanded"),
    ).toBe("false");
    expect(
      screen.queryByRole("region", { name: "运行中的后台任务" }),
    ).toBeNull();

    // Switching sessions also resets expansion
    fireEvent.click(screen.getByRole("button", { name: /后台任务/ }));
    expect(
      screen.getByRole("region", { name: "运行中的后台任务" }),
    ).toBeTruthy();
    view.rerender(<Harness scope="local:s2" state={activeState} />);
    expect(
      screen
        .getByRole("button", { name: /后台任务/ })
        .getAttribute("aria-expanded"),
    ).toBe("false");
  });

  it("ticks running task durations inside leaf rows without re-rendering the host component every second", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(203_000));
    const activeState: SubagentsState = {
      tasks: [],
      backgroundTasks: [
        makeBackgroundTask({
          id: "bg-timer",
          status: "running",
          started_at: 100_000,
        }),
      ],
      loading: false,
      error: "",
      truncated: false,
    };

    let hostRenders = 0;
    function CountingHost({ hidden = false }: { hidden?: boolean }) {
      hostRenders += 1;
      const dock = useComposerTaskDock("local:s-timer", activeState, hidden);
      return (
        <div className="composer-context">
          <ComposerTaskTriggers dock={dock} />
          <ComposerTaskDrawer dock={dock} />
        </div>
      );
    }

    const view = render(<CountingHost />);
    fireEvent.click(screen.getByRole("button", { name: /后台任务/ }));
    expect(screen.getByText("1m43s")).toBeTruthy();

    const rendersAfterOpen = hostRenders;
    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    expect(screen.getByText("1m46s")).toBeTruthy();
    expect(hostRenders).toBe(rendersAfterOpen);

    // Pausing when hidden stops ticking leaf duration rows as well.
    view.rerender(<CountingHost hidden />);
    const rendersWhenHidden = hostRenders;
    act(() => {
      vi.advanceTimersByTime(5_000);
    });
    expect(screen.getByText("1m46s")).toBeTruthy();
    expect(hostRenders).toBe(rendersWhenHidden);

    // Returning from hidden immediately catches up without triggering extra host ticks.
    view.rerender(<CountingHost hidden={false} />);
    expect(screen.getByText("1m51s")).toBeTruthy();
    const rendersAfterResume = hostRenders;
    act(() => {
      vi.advanceTimersByTime(2_000);
    });
    expect(screen.getByText("1m53s")).toBeTruthy();
    expect(hostRenders).toBe(rendersAfterResume);
  });

  it("keeps category trigger icons static while main turn runs and breathes gently when main turn is idle", () => {
    const state: SubagentsState = {
      tasks: [makeSubagent({ id: "sub-1", status: "running" })],
      backgroundTasks: [makeBackgroundTask({ id: "bg-1", status: "running" })],
      loading: false,
      error: "",
      truncated: false,
    };

    const view = render(
      <Harness scope="local:s1" state={state} mainRunning={true} />,
    );
    const subTrigger = screen.getByRole("button", { name: /子智能体/ });
    const bgTrigger = screen.getByRole("button", { name: /后台任务/ });

    expect(
      subTrigger
        .querySelector(".composer-task-trigger-bot")
        ?.getAttribute("data-animated"),
    ).toBeNull();
    expect(
      bgTrigger
        .querySelector("svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBeNull();

    view.rerender(
      <Harness scope="local:s1" state={state} mainRunning={false} />,
    );
    expect(
      subTrigger
        .querySelector(".composer-task-trigger-bot")
        ?.getAttribute("data-animated"),
    ).toBe("true");
    expect(
      bgTrigger
        .querySelector("svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBe("true");
  });
});
