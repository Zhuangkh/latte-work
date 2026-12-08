// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AppearanceProvider } from "./AppearanceProvider";
import { AppearanceSettings } from "./AppearanceSettings";
import { Conversation } from "./Conversation";
import { DraftStore } from "./drafts";
import type { Event, Session } from "./protocol";
import { renderWithStatus } from "./test/renderWithStatus";
import {
  AMBIENT_MOTION_KEY,
  readAmbientMotion,
  resolveAdaptiveEffect,
  saveAmbientMotion,
  setAmbientMotionEnabled,
  setAmbientMotionStyle,
  WELCOME_EFFECT_KEY,
  WELCOME_EFFECT_STYLE_OPTIONS,
  WELCOME_EFFECT_VISUAL_OPTIONS,
} from "./welcomeSnowStore";

const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({ request: mocks.request, message: String }));
vi.mock("./useAgentPreferences", () => ({
  useAgentPreferences: () => ({
    model: null,
    effort: null,
    permissionMode: null,
    error: "",
    chooseModel: vi.fn(),
    replaceUnsupportedModel: vi.fn(),
    chooseEffort: vi.fn(),
    clearUnsupportedEffort: vi.fn(),
    choosePermissionMode: vi.fn(),
  }),
}));
vi.mock("./ModelPicker", async () => {
  const { useEffect } = await import("react");
  const { modelSelectionScope } = await import("./modelSelectionScope");
  return {
    ModelPicker: (props: {
      hostId: string;
      projectId?: string;
      projectPath?: string;
      agent: string;
      value: null;
      effort: null;
      onReadyChange: (value: { scope: string; ready: boolean }) => void;
    }) => {
      useEffect(
        () =>
          props.onReadyChange({
            scope: modelSelectionScope(
              props.hostId,
              props.projectId,
              props.agent,
              props.value,
              props.effort,
              props.projectPath,
            ),
            ready: true,
          }),
        [
          props.hostId,
          props.projectId,
          props.projectPath,
          props.agent,
          props.value,
          props.effort,
          props.onReadyChange,
        ],
      );
      return null;
    },
  };
});
vi.mock("./PermissionPicker", () => ({ PermissionPicker: () => null }));
vi.mock("./TaskProjectPicker", () => ({ TaskProjectPicker: () => null }));

function makeSession(overrides: Partial<Session> = {}): Session {
  return {
    id: "s1",
    project_id: "p",
    title: "测试会话",
    agent: "claude",
    native_id: null,
    model: null,
    effort: null,
    permission_mode: null,
    status: "completed",
    created_at: 1,
    custom_title: false,
    title_requested: false,
    pinned_at: null,
    unread: false,
    archived: false,
    ...overrides,
  };
}

function conversationProps() {
  return {
    drafts: new DraftStore(),
    hostId: "local",
    projectId: "p",
    projectName: "Evals",
    projects: [],
    hosts: [],
    settingsOpen: false,
    events: [] as Event[],
    connected: true,
    available: true,
    selectTaskProject: vi.fn(),
    openProject: vi.fn(),
    send: vi.fn().mockResolvedValue(true),
    cancel: vi.fn(),
    approve: vi.fn(),
  };
}

function createCanvasCtxStub() {
  return {
    setTransform: vi.fn(),
    clearRect: vi.fn(),
    save: vi.fn(),
    restore: vi.fn(),
    translate: vi.fn(),
    rotate: vi.fn(),
    scale: vi.fn(),
    beginPath: vi.fn(),
    closePath: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    bezierCurveTo: vi.fn(),
    arc: vi.fn(),
    ellipse: vi.fn(),
    fill: vi.fn(),
    fillRect: vi.fn(),
    stroke: vi.fn(),
    createRadialGradient: () => ({ addColorStop: vi.fn() }),
    createLinearGradient: () => ({ addColorStop: vi.fn() }),
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 1,
    lineCap: "butt",
    globalCompositeOperation: "source-over",
  };
}

let reducedMotion = false;
let motionListeners: Array<() => void> = [];

beforeEach(() => {
  localStorage.clear();
  mocks.request.mockClear();
  mocks.request.mockResolvedValue({
    kind: "message_queue",
    entries: [],
    paused: false,
    reason: null,
  });
  HTMLElement.prototype.scrollTo = vi.fn();
  HTMLElement.prototype.scrollIntoView = vi.fn();
  reducedMotion = false;
  motionListeners = [];
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("prefers-reduced-motion") ? reducedMotion : true,
    addEventListener: (_: string, cb: () => void) => {
      if (query.includes("prefers-reduced-motion")) motionListeners.push(cb);
    },
    removeEventListener: (_: string, cb: () => void) => {
      motionListeners = motionListeners.filter((item) => item !== cb);
    },
  }));
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  delete document.documentElement.dataset.theme;
});

it("resolves adaptive ambient styles across light/dark polarity and time-of-day windows", () => {
  expect(resolveAdaptiveEffect("light", 9)).toBe("sakura-drift");
  expect(resolveAdaptiveEffect("light", 15)).toBe("floating-motes");
  expect(resolveAdaptiveEffect("light", 22)).toBe("gentle-rain");
  expect(resolveAdaptiveEffect("dark", 21)).toBe("starlight-drift");
  expect(resolveAdaptiveEffect("dark", 3)).toBe("aurora-veil");
  expect(resolveAdaptiveEffect("dark", 11)).toBe("rime-snow");
});

it("syncs the master ambient motion switch and style dropdown without losing chosen style on quick-hide", async () => {
  expect(readAmbientMotion()).toEqual({ enabled: true, style: "auto" });
  expect(WELCOME_EFFECT_STYLE_OPTIONS).toHaveLength(7);

  const base = conversationProps();
  const view = renderWithStatus(
    <AppearanceProvider>
      <Conversation {...base} />
      <AppearanceSettings />
    </AppearanceProvider>,
  );

  const conversationEl = view.container.querySelector(".conversation")!;
  const spotlight = view.container.querySelector(".welcome-ambient-spotlight")!;
  const stage = view.container.querySelector(".welcome-snow-stage")!;
  const crest = view.container.querySelector(".composer-snow-crest")!;
  const frost = view.container.querySelector(".composer-frost-clip")!;
  const sheen = view.container.querySelector(".composer-effect-sheen")!;
  const masterSwitch = screen.getByRole("switch", { name: "界面动效" });
  const styleTrigger = screen.getByRole("combobox", { name: "动效风格" });

  expect(conversationEl.getAttribute("data-ambient-motion")).toBe("on");
  expect(masterSwitch.getAttribute("aria-checked")).toBe("true");
  expect(styleTrigger.textContent).toContain("自适应");
  expect((styleTrigger as HTMLButtonElement).disabled).toBe(false);
  expect(spotlight.getAttribute("data-active")).toBe("true");
  expect(stage.getAttribute("data-active")).toBe("true");
  expect(screen.queryByText("仅预览外观")).toBeNull();
  expect(screen.queryByText(/未安装的字体会自动使用备用字体/)).toBeNull();

  // Select "细雨落檐" explicitly
  fireEvent.click(styleTrigger);
  fireEvent.click(screen.getByRole("option", { name: "细雨落檐" }));
  expect(readAmbientMotion()).toEqual({ enabled: true, style: "gentle-rain" });
  expect(styleTrigger.textContent).toContain("细雨落檐");
  expect(stage.getAttribute("data-effect")).toBe("gentle-rain");
  expect(sheen.getAttribute("data-active")).toBe("true");
  expect(crest.getAttribute("data-active")).toBe("false");

  // Quick-hide pill turns off the master switch while REMEMBERING "gentle-rain"
  fireEvent.click(screen.getByRole("button", { name: "隐藏动效" }));
  expect(readAmbientMotion()).toEqual({ enabled: false, style: "gentle-rain" });
  expect(conversationEl.getAttribute("data-ambient-motion")).toBe("off");
  expect(masterSwitch.getAttribute("aria-checked")).toBe("false");
  expect((styleTrigger as HTMLButtonElement).disabled).toBe(true);
  expect(styleTrigger.textContent).toContain("细雨落檐");
  expect(screen.queryByRole("button", { name: "隐藏动效" })).toBeNull();
  expect(stage.getAttribute("data-active")).toBe("false");
  expect(sheen.getAttribute("data-active")).toBe("false");

  // Re-enabling the master switch restores "gentle-rain" immediately
  fireEvent.click(masterSwitch);
  expect(readAmbientMotion()).toEqual({ enabled: true, style: "gentle-rain" });
  expect(conversationEl.getAttribute("data-ambient-motion")).toBe("on");
  expect(stage.getAttribute("data-active")).toBe("true");
  expect(stage.getAttribute("data-effect")).toBe("gentle-rain");
  expect(sheen.getAttribute("data-active")).toBe("true");

  // Switching to "雾凇飘雪" activates snow crest + frost and hides when '+' attachment menu opens
  fireEvent.click(styleTrigger);
  fireEvent.click(screen.getByRole("option", { name: "雾凇飘雪" }));
  expect(crest.getAttribute("data-active")).toBe("true");
  expect(frost.getAttribute("data-active")).toBe("true");
  expect(sheen.getAttribute("data-active")).toBe("false");
  fireEvent.click(screen.getByRole("button", { name: "添加文件" }));
  expect(crest.getAttribute("data-active")).toBe("false");
  expect(frost.getAttribute("data-active")).toBe("false");
  fireEvent.click(screen.getByRole("button", { name: "添加文件" }));
  expect(crest.getAttribute("data-active")).toBe("true");

  const contrastSlider = screen.getByRole("slider", { name: "对比度" });
  expect(
    contrastSlider.parentElement?.style.getPropertyValue("--slider-progress"),
  ).toBe("50.00%");
  fireEvent.change(contrastSlider, { target: { value: "80" } });
  expect(
    contrastSlider.parentElement?.style.getPropertyValue("--slider-progress"),
  ).toBe("80.00%");

  // Entering an active running conversation retires welcome snow and activates the running top-edge stream
  const startedEvents: Event[] = [
    {
      seq: 1,
      at: 1,
      session_id: "s1",
      event: { kind: "user", text: "梳理项目结构", request_id: "r1" },
    },
  ];
  view.rerender(
    <AppearanceProvider>
      <Conversation
        {...base}
        session={makeSession({
          id: "s1",
          title: "梳理项目结构",
          status: "running",
        })}
        events={startedEvents}
      />
      <AppearanceSettings />
    </AppearanceProvider>,
  );
  const runningStream = view.container.querySelector(
    ".composer-running-stream",
  )!;
  expect(screen.queryByRole("button", { name: "隐藏动效" })).toBeNull();
  expect(spotlight.getAttribute("data-active")).toBe("false");
  expect(stage.getAttribute("data-active")).toBe("false");
  // While following at the bottom (!away), WorkingStatus owns the sole heartbeat
  await act(async () => {
    await new Promise<void>((resolve) =>
      requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
    );
  });
  expect(runningStream.getAttribute("data-active")).toBe("false");

  // Scrolling upward away from the live tail enables the subtle top-edge stream
  const scroller = view.container.querySelector(
    ".conversation-scroll",
  ) as HTMLDivElement;
  Object.defineProperty(scroller, "scrollHeight", {
    configurable: true,
    value: 1200,
  });
  Object.defineProperty(scroller, "clientHeight", {
    configurable: true,
    value: 400,
  });
  Object.defineProperty(scroller, "scrollTop", {
    configurable: true,
    value: 100,
  });
  fireEvent.scroll(scroller);
  expect(runningStream.getAttribute("data-active")).toBe("true");

  // Turning off master switch disables the running stream, focus ambient, and root status motion globally
  fireEvent.click(masterSwitch);
  expect(conversationEl.getAttribute("data-ambient-motion")).toBe("off");
  expect(document.documentElement.getAttribute("data-ambient-motion")).toBe(
    "off",
  );
  expect(runningStream.getAttribute("data-active")).toBe("false");
});

it("tracks WorkingStatus viewport visibility on 50px upward scrolls and short-conversation turn jumps without dual or missing signals", async () => {
  const base = conversationProps();
  const twoTurnEvents: Event[] = [
    {
      seq: 1,
      at: 1,
      session_id: "s-vis",
      event: { kind: "user", text: "第一轮提问", request_id: "r1" },
    },
    {
      seq: 2,
      at: 2,
      session_id: "s-vis",
      event: { kind: "text", text: "第一轮回答" },
    },
    {
      seq: 3,
      at: 3,
      session_id: "s-vis",
      event: { kind: "user", text: "第二轮提问", request_id: "r2" },
    },
  ];
  const runningSession = makeSession({
    id: "s-vis",
    title: "可见性联动",
    status: "running",
  });
  const view = renderWithStatus(
    <AppearanceProvider>
      <Conversation {...base} session={runningSession} events={twoTurnEvents} />
    </AppearanceProvider>,
  );
  await act(async () => {
    await new Promise<void>((resolve) =>
      requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
    );
  });

  const scroller = view.container.querySelector(
    ".conversation-scroll",
  ) as HTMLDivElement;
  scroller.scrollTo = vi.fn();
  const runningStream = view.container.querySelector(
    ".composer-running-stream",
  )!;
  const workingDots = view.container.querySelector(
    ".working .working-dots",
  ) as HTMLElement;

  // 1. Short 2-turn conversation without overflow: clicking the last turn mark in TurnNavigator
  // must NOT light up composer-running-stream while WorkingStatus dots remain visible.
  Object.defineProperty(scroller, "scrollHeight", {
    configurable: true,
    value: 320,
  });
  Object.defineProperty(scroller, "clientHeight", {
    configurable: true,
    value: 600,
  });
  Object.defineProperty(scroller, "scrollTop", {
    configurable: true,
    writable: true,
    value: 0,
  });
  scroller.getBoundingClientRect = () =>
    ({
      top: 0,
      bottom: 600,
      left: 0,
      right: 800,
      width: 800,
      height: 600,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    }) as DOMRect;
  let dotsTop = 280;
  let dotsBottom = 296;
  workingDots.getBoundingClientRect = () =>
    ({
      top: dotsTop,
      bottom: dotsBottom,
      left: 20,
      right: 37,
      width: 17,
      height: 16,
      x: 20,
      y: dotsTop,
      toJSON: () => ({}),
    }) as DOMRect;

  const turnNav = view.container.querySelector(".turn-navigator-list");
  const navButtons = turnNav?.querySelectorAll("button");
  expect(navButtons?.length).toBe(2);
  fireEvent.click(navButtons![1]);
  await act(async () => {
    await new Promise<void>((resolve) =>
      requestAnimationFrame(() => resolve()),
    );
  });
  expect(runningStream.getAttribute("data-active")).toBe("false");
  expect(screen.queryByRole("button", { name: "回到最新" })).toBeNull();

  // 2. Long conversation scrolled up by 50px (less than FOLLOW_THRESHOLD = 90) so WorkingStatus
  // dots move just below scroller's bottom edge -> composer-running-stream lights up immediately.
  Object.defineProperty(scroller, "scrollHeight", {
    configurable: true,
    value: 1600,
  });
  Object.defineProperty(scroller, "scrollTop", {
    configurable: true,
    writable: true,
    value: 950,
  });
  dotsTop = 626;
  dotsBottom = 642;
  fireEvent.scroll(scroller);
  expect(runningStream.getAttribute("data-active")).toBe("true");

  // Scrolling back down so WorkingStatus dots re-enter viewport turns composer-running-stream off.
  scroller.scrollTop = 1000;
  dotsTop = 576;
  dotsBottom = 592;
  fireEvent.scroll(scroller);
  expect(runningStream.getAttribute("data-active")).toBe("false");
});

it("triggers a short completion glint only after long-running tasks (>= 15s) when ambient motion is enabled", () => {
  vi.useFakeTimers();
  try {
    const base = conversationProps();
    const events: Event[] = [
      {
        seq: 1,
        at: 1,
        session_id: "s-long",
        event: { kind: "user", text: "重构模块", request_id: "rl" },
      },
    ];
    const runningSession = makeSession({
      id: "s-long",
      status: "running",
    });
    const view = renderWithStatus(
      <Conversation {...base} session={runningSession} events={events} />,
    );
    expect(
      view.container.querySelector(".conversation-completion-glint"),
    ).toBeNull();

    // Advance 16 seconds while running, then transition to completed -> triggers glint
    act(() => {
      vi.advanceTimersByTime(16_000);
    });
    view.rerender(
      <Conversation
        {...base}
        session={makeSession({ id: "s-long", status: "completed" })}
        events={events}
      />,
    );
    expect(
      view.container.querySelector(".conversation-completion-glint"),
    ).toBeTruthy();

    // Auto-clears after 950ms
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(
      view.container.querySelector(".conversation-completion-glint"),
    ).toBeNull();

    // Switching away to another session and back preserves the running timer (does not reset to 0)
    const sessionA = makeSession({ id: "s-switch-a", status: "running" });
    const sessionB = makeSession({ id: "s-switch-b", status: "completed" });
    view.rerender(
      <Conversation {...base} session={sessionA} events={events} />,
    );
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    // Switch away to completed Session B for 6s -> must NOT trigger glint on B
    view.rerender(
      <Conversation {...base} session={sessionB} events={events} />,
    );
    expect(
      view.container.querySelector(".conversation-completion-glint"),
    ).toBeNull();
    act(() => {
      vi.advanceTimersByTime(6_000);
    });
    // Return to still-running Session A, wait 1s, then complete (17s total >= 15s) -> triggers glint
    view.rerender(
      <Conversation {...base} session={sessionA} events={events} />,
    );
    act(() => {
      vi.advanceTimersByTime(1_000);
    });
    view.rerender(
      <Conversation
        {...base}
        session={makeSession({ id: "s-switch-a", status: "completed" })}
        events={events}
      />,
    );
    expect(
      view.container.querySelector(".conversation-completion-glint"),
    ).toBeTruthy();

    // Short run (< 15s) must NOT trigger completion glint
    view.rerender(
      <Conversation
        {...base}
        session={makeSession({ id: "s-short", status: "running" })}
        events={events}
      />,
    );
    act(() => {
      vi.advanceTimersByTime(4_000);
    });
    view.rerender(
      <Conversation
        {...base}
        session={makeSession({ id: "s-short", status: "completed" })}
        events={events}
      />,
    );
    expect(
      view.container.querySelector(".conversation-completion-glint"),
    ).toBeNull();
  } finally {
    cleanup();
    vi.useRealTimers();
  }
});

it("renders frames cleanly across all 6 built-in canvas effects in both dark and light themes", () => {
  let nextRaf = 1;
  const rafCallbacks = new Map<number, FrameRequestCallback>();
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    const id = nextRaf++;
    rafCallbacks.set(id, cb);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    rafCallbacks.delete(id);
  });

  const ctxStub = createCanvasCtxStub();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
    ctxStub as unknown as RenderingContext,
  );
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
    x: 0,
    y: 0,
    top: 0,
    left: 0,
    right: 800,
    bottom: 600,
    width: 800,
    height: 600,
    toJSON: () => ({}),
  });

  const base = conversationProps();
  const view = renderWithStatus(<Conversation {...base} />);

  let timestamp = performance.now() + 60;
  for (const polarity of ["dark", "light"] as const) {
    document.documentElement.dataset.theme = polarity;
    window.dispatchEvent(new Event("latte-work:appearance"));
    for (const item of WELCOME_EFFECT_VISUAL_OPTIONS) {
      act(() => {
        setAmbientMotionStyle(item.value);
      });
      expect(
        view.container
          .querySelector(".welcome-snow-stage")!
          .getAttribute("data-effect"),
      ).toBe(item.value);

      ctxStub.clearRect.mockClear();
      for (let step = 0; step < 3; step++) {
        timestamp += 40;
        const pending = Array.from(rafCallbacks.entries());
        rafCallbacks.clear();
        act(() => {
          pending.forEach(([, cb]) => cb(timestamp));
        });
      }
      expect(ctxStub.clearRect).toHaveBeenCalled();
      expect(rafCallbacks.size).toBe(1);
    }
  }
});

it("never flashes the spotlight gradient when switching between existing conversations before events render", () => {
  const base = conversationProps();
  const sessionA = makeSession({ id: "s-a", title: "已有对话 A" });
  const sessionB = makeSession({ id: "s-b", title: "已有对话 B" });
  const eventsA: Event[] = [
    {
      seq: 1,
      at: 1,
      session_id: "s-a",
      event: { kind: "user", text: "第一轮问题", request_id: "ra" },
    },
  ];
  const eventsB: Event[] = [
    {
      seq: 1,
      at: 2,
      session_id: "s-b",
      event: { kind: "user", text: "另一段对话内容", request_id: "rb" },
    },
  ];

  const view = renderWithStatus(
    <Conversation {...base} session={sessionA} events={eventsA} />,
  );
  const spotlight = view.container.querySelector(".welcome-ambient-spotlight")!;
  const stage = view.container.querySelector(".welcome-snow-stage")!;
  expect(spotlight.getAttribute("data-active")).toBe("false");

  view.rerender(
    <Conversation
      {...base}
      session={sessionB}
      historyLoading={true}
      events={[]}
    />,
  );
  expect(spotlight.getAttribute("data-active")).toBe("false");
  expect(spotlight.getAttribute("data-instant")).toBe("true");
  expect(stage.getAttribute("data-active")).toBe("false");
  expect(stage.getAttribute("data-instant")).toBe("true");

  view.rerender(
    <Conversation
      {...base}
      session={sessionB}
      historyLoading={false}
      events={[]}
    />,
  );
  expect(spotlight.getAttribute("data-active")).toBe("false");
  expect(spotlight.getAttribute("data-instant")).toBe("true");

  view.rerender(
    <Conversation
      {...base}
      session={sessionB}
      historyLoading={false}
      events={eventsB}
    />,
  );
  expect(spotlight.getAttribute("data-active")).toBe("false");
});

it("suppresses welcome effect during historical session backfill and halts requestAnimationFrame when paused, hidden, or reduced-motion", async () => {
  vi.useFakeTimers();
  try {
    let nextRaf = 1;
    const rafCallbacks = new Map<number, FrameRequestCallback>();
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      const id = nextRaf++;
      rafCallbacks.set(id, cb);
      return id;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      rafCallbacks.delete(id);
    });

    const ctxStub = createCanvasCtxStub();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
      ctxStub as unknown as RenderingContext,
    );
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: 0,
      top: 0,
      left: 0,
      right: 800,
      bottom: 600,
      width: 800,
      height: 600,
      toJSON: () => ({}),
    });

    const base = conversationProps();
    const loadingSession = makeSession({
      id: "hist-1",
      title: "历史会话",
    });
    const view = renderWithStatus(
      <Conversation
        {...base}
        session={loadingSession}
        historyLoading={true}
        events={[]}
      />,
    );
    const canvas = view.container.querySelector(
      ".welcome-snow-canvas",
    ) as HTMLCanvasElement;
    expect(
      view.container
        .querySelector(".welcome-snow-stage")!
        .getAttribute("data-active"),
    ).toBe("false");
    expect(rafCallbacks.size).toBe(0);
    // Inactive/historical conversations must NOT allocate a full-size canvas backing store
    expect(canvas.width).toBe(0);
    expect(canvas.height).toBe(0);

    view.rerender(<Conversation {...base} />);
    for (let step = 0; step < 3; step++) {
      const pending = Array.from(rafCallbacks.entries());
      rafCallbacks.clear();
      act(() => {
        pending.forEach(([, cb]) => cb(step * 40));
      });
    }
    expect(ctxStub.clearRect).toHaveBeenCalled();
    expect(canvas.width).toBeGreaterThan(0);
    expect(rafCallbacks.size).toBe(1);

    view.rerender(<Conversation {...base} settingsOpen={true} />);
    expect(rafCallbacks.size).toBe(0);

    view.rerender(<Conversation {...base} settingsOpen={false} />);
    expect(rafCallbacks.size).toBe(1);

    act(() => {
      reducedMotion = true;
      motionListeners.forEach((cb) => cb());
    });
    expect(rafCallbacks.size).toBe(0);

    act(() => {
      reducedMotion = false;
      motionListeners.forEach((cb) => cb());
    });
    expect(rafCallbacks.size).toBe(1);

    view.rerender(
      <Conversation {...base} session={loadingSession} historyLoading={true} />,
    );
    expect(
      view.container
        .querySelector(".welcome-ambient-spotlight")!
        .getAttribute("data-active"),
    ).toBe("false");
    expect(
      view.container
        .querySelector(".welcome-ambient-spotlight")!
        .getAttribute("data-instant"),
    ).toBe("true");
    expect(rafCallbacks.size).toBe(0);
    expect(canvas.width).toBe(0);
    expect(canvas.height).toBe(0);

    let resolveSend!: (ok: boolean) => void;
    const sendPromise = new Promise<boolean>((resolve) => {
      resolveSend = resolve;
    });
    const sendMock = vi.fn(() => sendPromise);
    base.drafts.update("new-task", { text: "你好" });
    view.rerender(<Conversation {...base} send={sendMock} />);
    for (let step = 0; step < 3; step++) {
      const pending = Array.from(rafCallbacks.entries());
      rafCallbacks.clear();
      act(() => {
        pending.forEach(([, cb]) => cb(120 + step * 40));
      });
    }
    expect(rafCallbacks.size).toBe(1);

    fireEvent.keyDown(screen.getByRole("textbox", { name: "任务输入" }), {
      key: "Enter",
    });
    expect(sendMock).toHaveBeenCalledTimes(1);
    expect(
      view.container
        .querySelector(".welcome-ambient-spotlight")!
        .getAttribute("data-instant"),
    ).toBe("false");
    expect(rafCallbacks.size).toBe(1);

    const createdSession = makeSession({ id: "s2", status: "running" });
    view.rerender(
      <Conversation
        {...base}
        send={sendMock}
        session={createdSession}
        events={[
          {
            seq: 1,
            at: 1,
            session_id: "s2",
            event: { kind: "user", text: "你好", request_id: "r2" },
          },
        ]}
      />,
    );
    await act(async () => {
      resolveSend(true);
      await sendPromise;
    });
    for (let step = 0; step < 2; step++) {
      const pending = Array.from(rafCallbacks.entries());
      rafCallbacks.clear();
      act(() => {
        pending.forEach(([, cb]) => cb(300 + step * 40));
      });
    }
    expect(
      view.container
        .querySelector(".welcome-ambient-spotlight")!
        .getAttribute("data-instant"),
    ).toBe("false");
    expect(rafCallbacks.size).toBe(1);
    act(() => {
      vi.advanceTimersByTime(600);
    });
    expect(rafCallbacks.size).toBe(0);
    expect(canvas.width).toBe(0);
    expect(canvas.height).toBe(0);
  } finally {
    cleanup();
    vi.useRealTimers();
  }
});

it("resumes welcome animation immediately when OS prefers-reduced-motion turns off after mounting at 0x0", () => {
  reducedMotion = true;
  let nextRaf = 1;
  const rafCallbacks = new Map<number, FrameRequestCallback>();
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    const id = nextRaf++;
    rafCallbacks.set(id, cb);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    rafCallbacks.delete(id);
  });

  const ctxStub = createCanvasCtxStub();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
    ctxStub as unknown as RenderingContext,
  );
  // While reduced-motion is active, CSS `display: none` makes the canvas report 0x0 on mount
  let visibleLayout = false;
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
    () =>
      visibleLayout
        ? {
            x: 0,
            y: 0,
            top: 0,
            left: 0,
            right: 800,
            bottom: 600,
            width: 800,
            height: 600,
            toJSON: () => ({}),
          }
        : {
            x: 0,
            y: 0,
            top: 0,
            left: 0,
            right: 0,
            bottom: 0,
            width: 0,
            height: 0,
            toJSON: () => ({}),
          },
  );

  const view = renderWithStatus(<Conversation {...conversationProps()} />);
  const canvas = view.container.querySelector(
    ".welcome-snow-canvas",
  ) as HTMLCanvasElement;
  // Flush Conversation's mount-time scroll-init RAF; WelcomeSnowStage must NOT schedule any RAF while reduced-motion is true
  for (let step = 0; step < 3; step++) {
    const pending = Array.from(rafCallbacks.entries());
    rafCallbacks.clear();
    act(() => {
      pending.forEach(([, cb]) => cb(step * 40));
    });
  }
  expect(rafCallbacks.size).toBe(0);
  expect(canvas.width).toBe(0);
  expect(ctxStub.clearRect).not.toHaveBeenCalled();

  // User turns off OS Reduce Motion -> layout becomes visible and motion query fires
  visibleLayout = true;
  act(() => {
    reducedMotion = false;
    motionListeners.forEach((cb) => cb());
  });
  expect(canvas.width).toBeGreaterThan(0);
  expect(rafCallbacks.size).toBe(1);
});

it("migrates legacy v1/boolean storage and keeps in-session switch/style responsive even when localStorage already holds an older value and is full", () => {
  localStorage.setItem(WELCOME_EFFECT_KEY, "gentle-rain");
  expect(readAmbientMotion()).toEqual({ enabled: true, style: "gentle-rain" });
  localStorage.setItem(WELCOME_EFFECT_KEY, "none");
  expect(readAmbientMotion()).toEqual({ enabled: false, style: "auto" });
  localStorage.clear();
  localStorage.setItem("latte-work.welcome-snow.v1", "false");
  expect(readAmbientMotion()).toEqual({ enabled: false, style: "auto" });
  localStorage.clear();

  // Pre-seed a previously persisted v2 value BEFORE storage hits quota
  localStorage.setItem(
    AMBIENT_MOTION_KEY,
    JSON.stringify({ enabled: true, style: "rime-snow" }),
  );
  const setItemSpy = vi
    .spyOn(Storage.prototype, "setItem")
    .mockImplementation(() => {
      throw new Error("quota");
    });
  try {
    const view = render(
      <AppearanceProvider>
        <AppearanceSettings />
      </AppearanceProvider>,
    );
    const masterSwitch = screen.getByRole("switch", { name: "界面动效" });
    expect(masterSwitch.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(masterSwitch);
    // Must stay OFF in-session rather than snapping back to the stale persisted "true"
    expect(masterSwitch.getAttribute("aria-checked")).toBe("false");
    expect(readAmbientMotion()).toEqual({ enabled: false, style: "rime-snow" });
    expect(view.container.textContent).toContain("无法保存到本机");

    expect(setAmbientMotionStyle("aurora-veil")).toContain("无法保存到本机");
    expect(setAmbientMotionEnabled(true)).toContain("无法保存到本机");
    expect(readAmbientMotion()).toEqual({
      enabled: true,
      style: "aurora-veil",
    });
  } finally {
    setItemSpy.mockRestore();
    saveAmbientMotion({ enabled: true, style: "auto" });
    localStorage.clear();
  }
});
