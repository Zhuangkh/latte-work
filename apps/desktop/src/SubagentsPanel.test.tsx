// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { formatSubagentDuration, SubagentsPanel } from "./SubagentsPanel";
import { StatusCenter } from "./StatusCenter";
import { request } from "./api";
import {
  clearAllSubagentTranscriptCache,
  clearSubagentSessionCache,
  DEFAULT_MAX_SUBAGENT_CACHE_BYTES,
  subagentTranscriptCache,
} from "./subagentTranscriptCache";
import type { Event, Subagent } from "./protocol";
afterEach(() => {
  cleanup();
  clearAllSubagentTranscriptCache();
});
vi.mock("./api", () => ({
  request: vi.fn(async () => ({
    kind: "subagent_history",
    events: [],
    incomplete: false,
    has_more: false,
    source_has_more: false,
    source: "stream",
    after: null,
  })),
  message: String,
}));
const task = (id: string, status: Subagent["status"]): Subagent => ({
  id,
  native_id: id,
  tool_use_id: null,
  title: id,
  status,
  summary: status === "completed" ? "结果已返回" : null,
  last_tool: "Read",
  started_at: 1,
  updated_at: 2000,
});
it("separates running/completed/unknown and shows a selected native result", () => {
  const state = {
    tasks: [
      task("running child", "running"),
      task("completed child", "completed"),
      task("lost child", "unknown"),
    ],
    loading: false,
    error: "",
    truncated: false,
  };
  const select = vi.fn();
  const view = render(<SubagentsPanel state={state} onOpen={select} />);
  expect(screen.getByRole("region", { name: "已开启" }).textContent).toContain(
    "running child",
  );
  expect(screen.getByRole("region", { name: "完成" }).textContent).toContain(
    "completed child",
  );
  fireEvent.click(screen.getByRole("button", { name: "完成 · 1" }));
  fireEvent.click(screen.getByRole("button", { name: /completed child/ }));
  expect(select).toHaveBeenCalledWith(state.tasks[1]);
  expect(screen.getByRole("region", { name: "已开启" })).toBeTruthy();
  view.rerender(<SubagentsPanel state={state} taskId="completed child" />);
  expect(screen.getByText("结果已返回")).toBeTruthy();
  expect(screen.queryByText("任务标识")).toBeNull();
  expect(
    screen.queryByText("completed child", { selector: "code" }),
  ).toBeNull();
  view.rerender(
    <SubagentsPanel
      state={{ ...state, tasks: [task("other child", "running")] }}
      onOpen={select}
    />,
  );
  expect(screen.queryByText("结果已返回")).toBeNull();
  expect(screen.getByRole("button", { name: /other child/ })).toBeTruthy();
});

it("shows native roles below names and current tools only while running", () => {
  const select = vi.fn();
  const role = "review:code-reviewer";
  const state = {
    tasks: [
      { ...task("Review service", "running"), agent_type: role },
      { ...task("Review frontend", "completed"), agent_type: role },
      { ...task("Paused", "paused"), agent_type: "Explore" },
      task("Legacy", "unknown"),
      { ...task("No role", "failed"), agent_type: "  " },
    ],
    loading: false,
    error: "",
    truncated: false,
  };
  render(<SubagentsPanel state={state} onOpen={select} />);
  fireEvent.click(screen.getByRole("button", { name: "完成 · 1" }));
  const running = screen.getByRole("button", { name: /Review service/ });
  expect(running.querySelector(".subagent-metadata")?.textContent).toBe(
    `${role} · 处理中 · Read`,
  );
  expect(running.querySelector(".subagent-type")?.getAttribute("title")).toBe(
    role,
  );
  for (const [name, metadata] of [
    ["Review frontend", `${role} · 已完成`],
    ["Paused", "Explore · 已暂停"],
    ["Legacy", "状态待确认"],
    ["No role", "执行失败"],
  ]) {
    const row = screen.getByRole("button", { name: new RegExp(name) });
    expect(row.querySelector(".subagent-metadata")?.textContent).toBe(metadata);
  }
  running.focus();
  expect(document.activeElement).toBe(running);
  fireEvent.click(running);
  expect(select).toHaveBeenCalledWith(state.tasks[0]);
});

it("uses the conversation waiting row without a composer or duplicate metadata header", async () => {
  const state = {
    tasks: [{ ...task("child", "running"), last_tool: null }],
    loading: false,
    error: "",
    truncated: false,
  };
  const view = render(
    <SubagentsPanel
      state={state}
      taskId="child"
      hostId="local"
      sessionId="s"
      active
    />,
  );
  await act(async () => {});
  expect(screen.getByRole("status").textContent).toContain("等待响应");
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.queryByText(/最近工具|尚未收到过程输出/)).toBeNull();
  view.rerender(
    <SubagentsPanel
      state={{ ...state, tasks: [task("child", "completed")] }}
      taskId="child"
      hostId="local"
      sessionId="s"
      active
    />,
  );
  await act(async () => {});
  expect(screen.queryByRole("status")).toBeNull();
  expect(screen.getByText("结果已返回")).toBeTruthy();
});
it("preserves review position across automatic reads and offers return-to-latest", async () => {
  const state = {
    tasks: [task("child", "running")],
    loading: false,
    error: "",
    truncated: false,
  };
  const view = render(
    <SubagentsPanel
      state={state}
      taskId="child"
      hostId="local"
      sessionId="s"
      active
    />,
  );
  await act(async () => {});
  const scroll = document.querySelector(
    ".subagent-conversation .conversation-scroll",
  ) as HTMLDivElement;
  Object.defineProperties(scroll, {
    clientHeight: { value: 300, configurable: true },
    scrollHeight: { value: 1500, configurable: true },
    scrollTop: { value: 100, writable: true, configurable: true },
  });
  scroll.scrollTo = vi.fn();
  fireEvent.scroll(scroll);
  expect(screen.getByRole("button", { name: "回到最新" })).toBeTruthy();
  view.rerender(
    <SubagentsPanel
      state={{
        ...state,
        tasks: [{ ...task("child", "running"), updated_at: 3000 }],
      }}
      taskId="child"
      hostId="local"
      sessionId="s"
      active
    />,
  );
  await act(async () => {});
  expect(scroll.scrollTop).toBe(100);
  fireEvent.click(screen.getByRole("button", { name: "回到最新" }));
  expect(scroll.scrollTo).toHaveBeenCalledWith({ top: 1500 });
  expect(screen.queryByRole("button", { name: "回到最新" })).toBeNull();
});

it("defaults completed children to collapsed, keeps active and uncertain tasks visible, and preserves explicit expansion", () => {
  const state = {
    tasks: [
      task("active-review", "running"),
      task("done-review", "completed"),
      task("uncertain-review", "unknown"),
    ],
    loading: false,
    error: "",
    truncated: false,
  };
  const view = render(
    <SubagentsPanel
      state={state}
      hostId="collapse-test"
      sessionId="disclosure-session"
    />,
  );
  const done = screen.getByRole("button", { name: "完成 · 1" });
  expect(done.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByRole("button", { name: /done-review/ })).toBeNull();
  expect(screen.getByRole("button", { name: /active-review/ })).toBeTruthy();
  expect(screen.getByRole("button", { name: /uncertain-review/ })).toBeTruthy();
  fireEvent.click(done);
  expect(screen.getByRole("button", { name: /done-review/ })).toBeTruthy();
  view.rerender(
    <SubagentsPanel
      state={{
        ...state,
        tasks: [...state.tasks, task("done-second", "completed")],
      }}
      hostId="collapse-test"
      sessionId="disclosure-session"
    />,
  );
  expect(
    screen
      .getByRole("button", { name: "完成 · 2" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
  expect(screen.getByRole("button", { name: /done-second/ })).toBeTruthy();
  view.rerender(
    <SubagentsPanel
      state={state}
      hostId="collapse-test"
      sessionId="different-session"
    />,
  );
  expect(
    screen
      .getByRole("button", { name: "完成 · 1" })
      .getAttribute("aria-expanded"),
  ).toBe("false");
});

it("formats subagent elapsed duration into compact higher units without zero-unit clutter", () => {
  expect(formatSubagentDuration(-500)).toBe("0s");
  expect(formatSubagentDuration(0)).toBe("0s");
  expect(formatSubagentDuration(45_900)).toBe("45s");
  expect(formatSubagentDuration(120_000)).toBe("2m");
  expect(formatSubagentDuration(130_000)).toBe("2m10s");
  expect(formatSubagentDuration(3_195_000)).toBe("53m15s");
  expect(formatSubagentDuration(3_600_000)).toBe("1h");
  expect(formatSubagentDuration(3_660_000)).toBe("1h1m");
  expect(formatSubagentDuration(9_256_000)).toBe("2h34m16s");
  expect(formatSubagentDuration(86_400_000)).toBe("1d");

  const state = {
    tasks: [
      {
        ...task("exact-two-min", "completed"),
        started_at: 1_000,
        updated_at: 121_000,
      },
      {
        ...task("two-min-ten-sec", "failed"),
        started_at: 1_000,
        updated_at: 131_000,
      },
      {
        ...task("long-eval", "stopped"),
        started_at: 1_000,
        updated_at: 9_257_000,
      },
    ],
    loading: false,
    error: "",
    truncated: false,
  };
  render(<SubagentsPanel state={state} />);
  fireEvent.click(screen.getByRole("button", { name: "完成 · 1" }));
  expect(
    screen
      .getByRole("button", { name: /exact-two-min/ })
      .querySelector(".subagent-age")?.textContent,
  ).toBe("2m");
  expect(
    screen
      .getByRole("button", { name: /two-min-ten-sec/ })
      .querySelector(".subagent-age")?.textContent,
  ).toBe("2m10s");
  expect(
    screen
      .getByRole("button", { name: /long-eval/ })
      .querySelector(".subagent-age")?.textContent,
  ).toBe("2h34m16s");
});

it("restores subagent reading scroll position across tab close/reopen and clears it when the parent session closes", async () => {
  const state = {
    tasks: [task("child", "running")],
    loading: false,
    error: "",
    truncated: false,
  };
  const first = render(
    <SubagentsPanel
      state={state}
      taskId="child"
      hostId="local"
      sessionId="s-scroll"
      active
    />,
  );
  await act(async () => {});
  const scroll1 = document.querySelector(
    ".subagent-conversation .conversation-scroll",
  ) as HTMLDivElement;
  Object.defineProperties(scroll1, {
    clientHeight: { value: 300, configurable: true },
    scrollHeight: { value: 1500, configurable: true },
    scrollTop: { value: 240, writable: true, configurable: true },
  });
  fireEvent.scroll(scroll1);
  expect(screen.getByRole("button", { name: "回到最新" })).toBeTruthy();
  first.unmount();

  const second = render(
    <SubagentsPanel
      state={state}
      taskId="child"
      hostId="local"
      sessionId="s-scroll"
      active
    />,
  );
  expect(screen.getByRole("button", { name: "回到最新" })).toBeTruthy();
  second.unmount();

  clearSubagentSessionCache("local", "s-scroll");
  render(
    <SubagentsPanel
      state={state}
      taskId="child"
      hostId="local"
      sessionId="s-scroll"
      active
    />,
  );
  expect(screen.queryByRole("button", { name: "回到最新" })).toBeNull();
});

it("keeps a manually dismissed subagent read error dismissed across 650ms live polling cycles", async () => {
  vi.useFakeTimers();
  const mockRequest = vi.mocked(request);
  mockRequest.mockRejectedValue(new Error("read failed"));
  try {
    const state = {
      tasks: [task("running-child", "running")],
      loading: false,
      error: "",
      truncated: false,
    };
    render(
      <>
        <StatusCenter />
        <SubagentsPanel
          state={state}
          taskId="running-child"
          hostId="local"
          sessionId="s-poll"
          active
        />
      </>,
    );
    await act(async () => {});
    expect(screen.getByRole("button", { name: "状态提示（1）" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
    fireEvent.click(
      screen.getByRole("button", {
        name: "清除 running-child 的过程无法读取",
      }),
    );
    expect(screen.getByRole("button", { name: "状态提示" })).toBeTruthy();

    const callsBeforePoll = mockRequest.mock.calls.length;
    for (let cycle = 0; cycle < 3; cycle++) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(700);
      });
      expect(screen.getByRole("button", { name: "状态提示" })).toBeTruthy();
    }
    expect(mockRequest.mock.calls.length).toBeGreaterThan(callsBeforePoll);
  } finally {
    mockRequest.mockImplementation(async () => ({
      kind: "subagent_history",
      events: [],
      incomplete: false,
      has_more: false,
      source_has_more: false,
      source: "stream",
      after: null,
    }));
    vi.useRealTimers();
  }
});

it("renders a calm full-pane empty state without subbar or split rail when zero subagents exist, and keeps the list toggle usable for a single subagent", () => {
  const emptyView = render(
    <SubagentsPanel
      state={{ tasks: [], loading: false, error: "", truncated: false }}
    />,
  );
  expect(screen.getByText("当前对话尚未启动子智能体")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "子智能体列表" })).toBeNull();
  expect(
    screen.queryByRole("complementary", { name: "子智能体列表" }),
  ).toBeNull();

  emptyView.rerender(
    <SubagentsPanel
      state={{
        tasks: [{ ...task("solo-child", "running"), agent_type: "Explore" }],
        loading: false,
        error: "",
        truncated: false,
      }}
    />,
  );
  expect(screen.getByText("1/1")).toBeTruthy();
  const listToggle = screen.getByRole("button", { name: "子智能体列表" });
  expect(listToggle.classList.contains("ui-icon-btn--ghost")).toBe(true);
  expect(listToggle.dataset.active).toBe("true");
  expect(listToggle.getAttribute("aria-expanded")).toBe("true");
  expect(
    screen.getByRole("complementary", { name: "子智能体列表" }),
  ).toBeTruthy();

  fireEvent.click(listToggle);
  expect(listToggle.dataset.active).toBeUndefined();
  expect(listToggle.getAttribute("aria-expanded")).toBe("false");
  expect(
    screen.queryByRole("complementary", { name: "子智能体列表" }),
  ).toBeNull();

  fireEvent.click(listToggle);
  expect(listToggle.getAttribute("aria-expanded")).toBe("true");
  expect(
    screen.getByRole("complementary", { name: "子智能体列表" }),
  ).toBeTruthy();
});

it("collapses the task rail into a slide-over drawer below 560px and closes on selection or Escape", () => {
  const widthSpy = vi
    .spyOn(HTMLElement.prototype, "clientWidth", "get")
    .mockReturnValue(360);
  try {
    const select = vi.fn();
    const state = {
      tasks: [task("first-task", "running"), task("second-task", "running")],
      loading: false,
      error: "",
      truncated: false,
    };
    render(<SubagentsPanel state={state} onOpen={select} />);

    const workspace = document.querySelector(
      ".subagents-workspace",
    ) as HTMLDivElement;
    expect(workspace.dataset.layout).toBe("narrow");

    const listToggle = screen.getByRole("button", { name: "子智能体列表" });
    expect(listToggle.getAttribute("aria-expanded")).toBe("false");
    expect(
      screen.queryByRole("complementary", { name: "子智能体列表" }),
    ).toBeNull();

    // Open drawer in narrow mode and pick second task -> switches in-place & auto-closes drawer
    fireEvent.click(listToggle);
    expect(listToggle.getAttribute("aria-expanded")).toBe("true");
    expect(
      screen.getByRole("complementary", { name: "子智能体列表" }),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /second-task/ }));
    expect(select).toHaveBeenCalledWith(state.tasks[1]);
    expect(screen.getByText("2/2")).toBeTruthy();
    expect(listToggle.getAttribute("aria-expanded")).toBe("false");

    // Reopen drawer and dismiss via Escape
    fireEvent.click(listToggle);
    expect(listToggle.getAttribute("aria-expanded")).toBe("true");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(listToggle.getAttribute("aria-expanded")).toBe("false");
  } finally {
    widthSpy.mockRestore();
  }
});

it("pins the subagent currently being read across list polling updates even when it settles or newer running subagents arrive", () => {
  const initialState = {
    tasks: [
      { ...task("reader-focus", "running"), summary: "focus output" },
      task("older-done", "completed"),
    ],
    loading: false,
    error: "",
    truncated: false,
  };
  const view = render(<SubagentsPanel state={initialState} />);
  expect(document.querySelector(".subagents-subbar-title")?.textContent).toBe(
    "reader-focus",
  );

  // Next poll: `reader-focus` completes AND a new `fresh-runner` appears at index 0 as `running`.
  // The user's active reading target must remain `reader-focus` rather than jumping to `fresh-runner`.
  view.rerender(
    <SubagentsPanel
      state={{
        ...initialState,
        tasks: [
          task("fresh-runner", "running"),
          {
            ...task("reader-focus", "completed"),
            summary: "settled focus output",
          },
          task("older-done", "completed"),
        ],
      }}
    />,
  );
  expect(document.querySelector(".subagents-subbar-title")?.textContent).toBe(
    "reader-focus",
  );
  expect(screen.getByText("settled focus output")).toBeTruthy();
  expect(screen.getByText("2/3")).toBeTruthy();
});

it("restores each subagent's scroll offset when manually switching between subagents in place", async () => {
  const state = {
    tasks: [task("alpha-child", "running"), task("beta-child", "running")],
    loading: false,
    error: "",
    truncated: false,
  };
  render(
    <SubagentsPanel
      state={state}
      hostId="local"
      sessionId="s-inplace-scroll"
      active
    />,
  );
  await act(async () => {});

  const scroll = document.querySelector(
    ".subagent-conversation .conversation-scroll",
  ) as HTMLDivElement;
  Object.defineProperties(scroll, {
    clientHeight: { value: 300, configurable: true },
    scrollHeight: { value: 1500, configurable: true },
    scrollTop: { value: 240, writable: true, configurable: true },
  });

  // 1. User scrolls alpha-child to top=240 (away from tail)
  fireEvent.scroll(scroll);
  expect(screen.getByRole("button", { name: "回到最新" })).toBeTruthy();

  // 2. User switches in-place to beta-child (follows tail -> scrollTop becomes 1500 on the shared DOM node)
  fireEvent.click(screen.getByRole("button", { name: /beta-child/ }));
  await act(async () => {});
  expect(document.querySelector(".subagents-subbar-title")?.textContent).toBe(
    "beta-child",
  );
  expect(scroll.scrollTop).toBe(1500);
  expect(screen.queryByRole("button", { name: "回到最新" })).toBeNull();

  // 3. User manually switches back to alpha-child -> shared DOM node must restore scrollTop=240!
  fireEvent.click(screen.getByRole("button", { name: /alpha-child/ }));
  await act(async () => {});
  expect(document.querySelector(".subagents-subbar-title")?.textContent).toBe(
    "alpha-child",
  );
  expect(scroll.scrollTop).toBe(240);
  expect(screen.getByRole("button", { name: "回到最新" })).toBeTruthy();
});

it("waits for all paginated history pages after transcript cache eviction before settling reading scroll restoration", async () => {
  const mockRequest = vi.mocked(request);
  let gateReloadPages = false;
  const pendingPages: Array<() => void> = [];

  const makeEvents = (startSeq: number, count: number): Event[] =>
    Array.from({ length: count }, (_, idx) => ({
      session_id: "s-evicted-paged",
      seq: startSeq + idx,
      at: 100 + startSeq + idx,
      event: {
        kind: "text",
        text: `segment-${startSeq + idx}`,
      },
    }));

  let simulatedScrollHeight = 1600;
  let internalScrollTop = 0;

  mockRequest.mockImplementation(async (_host, payload) => {
    if (payload.method !== "subagent_history") {
      throw new Error("unexpected method");
    }
    if (payload.task_id === "beta-evictor") {
      simulatedScrollHeight = 1600;
      return {
        kind: "subagent_history",
        events: makeEvents(1, 4),
        incomplete: false,
        has_more: false,
        source_has_more: false,
        source: "stream",
        after: 4,
      };
    }
    const pageIndex = payload.after === null ? 1 : payload.after === 2 ? 2 : 3;
    if (gateReloadPages) {
      await new Promise<void>((resolve) => {
        pendingPages.push(resolve);
      });
    }
    if (pageIndex === 1) {
      simulatedScrollHeight = 360;
      return {
        kind: "subagent_history",
        events: makeEvents(1, 2),
        incomplete: false,
        has_more: true,
        source_has_more: false,
        source: "stream",
        after: 2,
      };
    }
    if (pageIndex === 2) {
      simulatedScrollHeight = 620;
      return {
        kind: "subagent_history",
        events: makeEvents(3, 2),
        incomplete: false,
        has_more: true,
        source_has_more: false,
        source: "stream",
        after: 4,
      };
    }
    simulatedScrollHeight = 1600;
    return {
      kind: "subagent_history",
      events: makeEvents(5, 2),
      incomplete: false,
      has_more: false,
      source_has_more: false,
      source: "stream",
      after: 6,
    };
  });

  try {
    const state = {
      tasks: [
        task("alpha-paged", "completed"),
        task("beta-evictor", "completed"),
      ],
      loading: false,
      error: "",
      truncated: false,
    };
    const view = render(
      <SubagentsPanel
        state={state}
        hostId="local"
        sessionId="s-evicted-paged"
        active
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "完成 · 2" }));
    for (let i = 0; i < 6; i++) {
      await act(async () => {});
    }

    const scroll = document.querySelector(
      ".subagent-conversation .conversation-scroll",
    ) as HTMLDivElement;
    Object.defineProperties(scroll, {
      clientHeight: { value: 300, configurable: true },
      scrollHeight: {
        get: () => simulatedScrollHeight,
        configurable: true,
      },
      scrollTop: {
        get: () => internalScrollTop,
        set: (next: number) => {
          const maxTop = Math.max(0, simulatedScrollHeight - 300);
          internalScrollTop = Math.max(0, Math.min(next, maxTop));
        },
        configurable: true,
      },
    });

    // 1. User reads alpha-paged at 700px (away from tail)
    scroll.scrollTop = 700;
    fireEvent.scroll(scroll);
    expect(
      subagentTranscriptCache.getReadingPosition(
        "local",
        "s-evicted-paged",
        "alpha-paged",
      ),
    ).toEqual({ top: 700, follow: false });

    // 2. Switch to beta-evictor and evict transcript entries while preserving UI reading positions
    fireEvent.click(screen.getByRole("button", { name: /beta-evictor/ }));
    await act(async () => {});
    subagentTranscriptCache.setMaxSizeForTests(1);
    subagentTranscriptCache.setMaxSizeForTests(
      DEFAULT_MAX_SUBAGENT_CACHE_BYTES,
    );
    expect(
      subagentTranscriptCache.get("local", "s-evicted-paged", "alpha-paged"),
    ).toBeUndefined();
    expect(
      subagentTranscriptCache.getReadingPosition(
        "local",
        "s-evicted-paged",
        "alpha-paged",
      ),
    ).toEqual({ top: 700, follow: false });

    // 3. Switch back to evicted alpha-paged and step through pages 1 -> 2 -> 3 with clamping scroll events
    gateReloadPages = true;
    simulatedScrollHeight = 300;
    fireEvent.click(screen.getByRole("button", { name: /alpha-paged/ }));
    await act(async () => {});
    fireEvent.scroll(scroll);
    expect(
      subagentTranscriptCache.getReadingPosition(
        "local",
        "s-evicted-paged",
        "alpha-paged",
      ),
    ).toEqual({ top: 700, follow: false });

    // Page 1 arrives (scrollHeight=360 -> clamps scrollTop to 60, has_more=true)
    expect(pendingPages.length).toBe(1);
    await act(async () => {
      pendingPages.shift()!();
    });
    await act(async () => {});
    expect(scroll.scrollTop).toBe(60);
    // Simulate async browser scroll event after clamping on Page 1
    fireEvent.scroll(scroll);
    expect(
      subagentTranscriptCache.getReadingPosition(
        "local",
        "s-evicted-paged",
        "alpha-paged",
      ),
    ).toEqual({ top: 700, follow: false });

    // Page 2 arrives (scrollHeight=620 -> clamps scrollTop to 320, has_more=true)
    expect(pendingPages.length).toBe(1);
    await act(async () => {
      pendingPages.shift()!();
    });
    await act(async () => {});
    expect(scroll.scrollTop).toBe(320);
    fireEvent.scroll(scroll);
    expect(
      subagentTranscriptCache.getReadingPosition(
        "local",
        "s-evicted-paged",
        "alpha-paged",
      ),
    ).toEqual({ top: 700, follow: false });

    // Page 3 final page arrives (scrollHeight=1600, has_more=false) -> restores exact 700px!
    expect(pendingPages.length).toBe(1);
    await act(async () => {
      pendingPages.shift()!();
    });
    await act(async () => {});
    expect(scroll.scrollTop).toBe(700);
    expect(screen.getByRole("button", { name: "回到最新" })).toBeTruthy();

    // 4. Close & reopen tab (unmount -> evict transcript cache -> fresh mount) across 3 paginated pages
    view.unmount();
    subagentTranscriptCache.setMaxSizeForTests(1);
    subagentTranscriptCache.setMaxSizeForTests(
      DEFAULT_MAX_SUBAGENT_CACHE_BYTES,
    );
    expect(
      subagentTranscriptCache.get("local", "s-evicted-paged", "alpha-paged"),
    ).toBeUndefined();
    simulatedScrollHeight = 300;
    internalScrollTop = 0;

    render(
      <SubagentsPanel
        state={state}
        taskId="alpha-paged"
        hostId="local"
        sessionId="s-evicted-paged"
        active
      />,
    );
    const reopenedScroll = document.querySelector(
      ".subagent-conversation .conversation-scroll",
    ) as HTMLDivElement;
    Object.defineProperties(reopenedScroll, {
      clientHeight: { value: 300, configurable: true },
      scrollHeight: {
        get: () => simulatedScrollHeight,
        configurable: true,
      },
      scrollTop: {
        get: () => internalScrollTop,
        set: (next: number) => {
          const maxTop = Math.max(0, simulatedScrollHeight - 300);
          internalScrollTop = Math.max(0, Math.min(next, maxTop));
        },
        configurable: true,
      },
    });
    await act(async () => {});
    fireEvent.scroll(reopenedScroll);

    for (const expectedClampedTop of [60, 320, 700]) {
      expect(pendingPages.length).toBe(1);
      await act(async () => {
        pendingPages.shift()!();
      });
      await act(async () => {});
      expect(reopenedScroll.scrollTop).toBe(expectedClampedTop);
      fireEvent.scroll(reopenedScroll);
    }
    expect(reopenedScroll.scrollTop).toBe(700);
    expect(
      subagentTranscriptCache.getReadingPosition(
        "local",
        "s-evicted-paged",
        "alpha-paged",
      ),
    ).toEqual({ top: 700, follow: false });
  } finally {
    subagentTranscriptCache.setMaxSizeForTests(
      DEFAULT_MAX_SUBAGENT_CACHE_BYTES,
    );
    mockRequest.mockImplementation(async () => ({
      kind: "subagent_history",
      events: [],
      incomplete: false,
      has_more: false,
      source_has_more: false,
      source: "stream",
      after: null,
    }));
  }
});
