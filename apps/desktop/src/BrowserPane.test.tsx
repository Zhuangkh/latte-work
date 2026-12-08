// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { renderWithStatus as render } from "./test/renderWithStatus";
import {
  BROWSER_IDLE_TTL_MS,
  BrowserPane,
  EXTERNAL_APP_PROMPT_TTL_MS,
  MAX_RETAINED_BROWSERS,
} from "./BrowserPane";
import { SiteIcon } from "./SiteIcon";
import { readWorkspace, updateWorkspace } from "./workspaceState";
import { appClose } from "./appLifecycle";
import { readBrowserHistory, clearBrowserHistory } from "./browserHistory";
const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  preview: vi.fn(),
  release: vi.fn(),
  events: new Map<string, (event: { payload: unknown }) => void>(),
}));
vi.mock("./api", () => ({ native: true, message: (e: unknown) => String(e) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("./browserPreview", () => ({ browserPreview: mocks.preview }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(
    async (name: string, callback: (event: { payload: unknown }) => void) => {
      mocks.events.set(name, callback);
      return () => mocks.events.delete(name);
    },
  ),
}));
const props = {
  workspaceId: "",
  tab: {
    id: "",
    kind: "browser" as const,
    url: "https://example.com",
    title: "Example",
  },
  active: true,
};
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  props.workspaceId = crypto.randomUUID();
  props.tab.id = crypto.randomUUID();
  mocks.invoke.mockResolvedValue(undefined);
  mocks.preview.mockResolvedValue({
    url: "blob:page-preview",
    release: mocks.release,
  });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
    x: 10,
    y: 88,
    width: 320,
    height: 500,
    left: 10,
    top: 88,
    right: 330,
    bottom: 588,
    toJSON() {},
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
it.each([false, true])(
  "fences icon metadata across title changes and navigation (navigated=%s)",
  async (navigated) => {
    let finish!: (value: unknown) => void;
    mocks.invoke.mockImplementation(async (command: string) =>
      command === "browser_site_info"
        ? new Promise((resolve) => {
            finish = resolve;
          })
        : undefined,
    );
    const url = `https://metadata-${navigated}.example/doc`;
    const tab = { ...props.tab, url };
    const view = render(
      <>
        <BrowserPane {...props} tab={tab} />
        <SiteIcon url={url} />
      </>,
    );
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "browser_create",
        expect.anything(),
      ),
    );
    const id = mocks.invoke.mock.calls.find(
      ([command]) => command === "browser_create",
    )![1].id;
    await act(async () =>
      mocks.events.get("browser-location")!({
        payload: { id, url, record: true },
      }),
    );
    await act(async () =>
      mocks.events.get("browser-location")!({
        payload: {
          id,
          url: navigated ? "https://next.example/" : url,
          record: false,
          title: "Updated title",
        },
      }),
    );
    const icon = "data:image/png;base64,aWNvbg==";
    await act(async () =>
      finish({ url, title: "Page", connection: "secure", icon }),
    );
    const image = view.container.querySelector(".site-icon img")!;
    expect(image.getAttribute("src")).toBe(
      navigated ? `${new URL(url).origin}/favicon.ico` : icon,
    );
  },
);
it("submits a bare domain as an HTTPS navigation from the address field", async () => {
  render(<BrowserPane {...props} />);
  const address = screen.getByRole("textbox", { name: "网页地址" });
  await waitFor(() =>
    expect((address as HTMLInputElement).disabled).toBe(false),
  );
  fireEvent.change(address, { target: { value: "www.baidu.com" } });
  fireEvent.submit(address.closest("form")!);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_action",
      expect.objectContaining({
        action: "navigate",
        url: "https://www.baidu.com/",
      }),
    ),
  );
  expect((address as HTMLInputElement).value).toBe("https://www.baidu.com/");
});
it("retains decoded page pixels behind site information and restores the live page after Escape", async () => {
  mocks.invoke.mockImplementation(async (command: string) =>
    command === "browser_site_info"
      ? { url: props.tab.url, title: "Example", connection: "secure" }
      : undefined,
  );
  render(<BrowserPane {...props} />);
  const trigger = screen.getByRole("button", { name: "站点信息" });
  await waitFor(() =>
    expect((trigger as HTMLButtonElement).disabled).toBe(false),
  );
  fireEvent.click(trigger);
  expect(await screen.findByText("连接是安全的")).toBeTruthy();
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_sync",
      expect.objectContaining({ bounds: null }),
    ),
  );
  expect(
    document.querySelector(".browser-page-preview")?.getAttribute("src"),
  ).toBe("blob:page-preview");
  fireEvent.keyDown(window, { key: "Escape" });
  expect(document.activeElement).toBe(trigger);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({
        bounds: expect.objectContaining({ width: 320 }),
      }),
    ),
  );
  await waitFor(() =>
    expect(document.querySelector(".browser-page-preview")).toBeNull(),
  );
  expect(mocks.release).toHaveBeenCalledOnce();
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_action",
    expect.objectContaining({ action: "navigate" }),
  );
});
it("keeps the page painted while the browser menu is open", async () => {
  render(<BrowserPane {...props} />);
  const trigger = screen.getByRole("button", { name: "浏览器菜单" });
  await waitFor(() =>
    expect((trigger as HTMLButtonElement).disabled).toBe(false),
  );
  mocks.invoke.mockImplementation(
    async (command: string, args: { bounds?: unknown }) => {
      if (command === "browser_sync" && args.bounds === null)
        expect(document.querySelector(".browser-page-preview")).not.toBeNull();
    },
  );
  fireEvent.click(trigger);
  await screen.findByRole("menu");
  await waitFor(() =>
    expect(document.querySelector(".browser-page-preview")).not.toBeNull(),
  );
  expect(mocks.preview).toHaveBeenCalledOnce();
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(mocks.release).toHaveBeenCalledOnce());
});
it("drops a late preview after the menu closes without hiding the page", async () => {
  let finish!: (value: unknown) => void;
  mocks.preview.mockReturnValue(
    new Promise((resolve) => {
      finish = resolve;
    }),
  );
  render(<BrowserPane {...props} />);
  const trigger = screen.getByRole("button", { name: "浏览器菜单" });
  await waitFor(() =>
    expect((trigger as HTMLButtonElement).disabled).toBe(false),
  );
  fireEvent.click(trigger);
  await waitFor(() => expect(mocks.preview).toHaveBeenCalledOnce());
  fireEvent.keyDown(window, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
  // Allow the geometry observer to observe the closed menu before capture returns.
  await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  mocks.invoke.mockClear();
  await act(async () => finish({ url: "blob:late", release: mocks.release }));
  expect(mocks.release).toHaveBeenCalledOnce();
  expect(document.querySelector(".browser-page-preview")).toBeNull();
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_sync",
    expect.objectContaining({ bounds: null }),
  );
});
it("keeps the live page and closes browser overlays if capture fails", async () => {
  mocks.preview.mockRejectedValue(new Error("网页画面暂不可用"));
  render(<BrowserPane {...props} />);
  const trigger = screen.getByRole("button", { name: "浏览器菜单" });
  await waitFor(() =>
    expect((trigger as HTMLButtonElement).disabled).toBe(false),
  );
  fireEvent.click(trigger);
  await waitFor(() => expect(mocks.preview).toHaveBeenCalledOnce());
  await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_sync",
    expect.objectContaining({ bounds: null }),
  );
  expect(document.querySelector(".browser-page-preview")).toBeNull();
});
it("does not hide or capture the page for a menu outside its bounds", async () => {
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_sync",
      expect.objectContaining({ bounds: expect.anything() }),
    ),
  );
  const menu = document.createElement("div");
  menu.setAttribute("role", "menu");
  menu.getBoundingClientRect = () => ({
    x: 500,
    y: 88,
    width: 80,
    height: 100,
    left: 500,
    top: 88,
    right: 580,
    bottom: 188,
    toJSON() {},
  });
  document.body.append(menu);
  await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  expect(mocks.preview).not.toHaveBeenCalled();
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_sync",
    expect.objectContaining({ bounds: null }),
  );
  menu.remove();
});
it.each(["hide", "navigate", "unmount"])(
  "releases pending preview pixels after %s",
  async (change) => {
    let finish!: (value: unknown) => void;
    mocks.preview.mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const view = render(<BrowserPane {...props} />);
    const trigger = screen.getByRole("button", { name: "浏览器菜单" });
    await waitFor(() =>
      expect((trigger as HTMLButtonElement).disabled).toBe(false),
    );
    fireEvent.click(trigger);
    await waitFor(() => expect(mocks.preview).toHaveBeenCalledOnce());
    if (change === "unmount") view.unmount();
    else
      view.rerender(
        <BrowserPane
          {...props}
          active={change !== "hide"}
          tab={
            change === "navigate"
              ? { ...props.tab, url: "https://next.example/" }
              : props.tab
          }
        />,
      );
    await act(async () =>
      finish({ url: "blob:stale", release: mocks.release }),
    );
    expect(mocks.release).toHaveBeenCalledOnce();
    expect(document.querySelector(".browser-page-preview")).toBeNull();
  },
);
it("find submissions do not navigate through the address form across the portal", async () => {
  mocks.invoke.mockImplementation(async (command: string) =>
    command === "browser_find" ? true : undefined,
  );
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(
      (screen.getByRole("textbox", { name: "网页地址" }) as HTMLInputElement)
        .disabled,
    ).toBe(false),
  );
  fireEvent.click(screen.getByRole("button", { name: "浏览器菜单" }));
  fireEvent.click(screen.getByRole("menuitem", { name: /在页面中查找/ }));
  const search = screen.getByRole("textbox", { name: "在页面中查找" });
  fireEvent.change(search, { target: { value: "needle" } });
  await act(async () => fireEvent.submit(search.closest("form")!));
  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "下一个匹配" })),
  );
  await act(async () =>
    fireEvent.keyDown(search, { key: "Enter", shiftKey: true }),
  );
  expect(
    mocks.invoke.mock.calls
      .filter(([command]) => command === "browser_find")
      .map(([, args]) => args.backwards),
  ).toEqual([false, false, true]);
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_action",
    expect.objectContaining({ action: "navigate" }),
  );
});
it("creates lazily, hides on tab changes and overlays, and closes hidden surfaces on Quit", async () => {
  const view = render(<BrowserPane {...props} active={false} />);
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_create",
    expect.anything(),
  );
  view.rerender(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_sync",
      expect.objectContaining({
        bounds: expect.objectContaining({ width: 320 }),
      }),
    ),
  );
  const dialog = document.createElement("div");
  dialog.setAttribute("role", "dialog");
  document.body.append(dialog);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({ bounds: null }),
    ),
  );
  dialog.remove();
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({
        bounds: expect.objectContaining({ width: 320 }),
      }),
    ),
  );
  view.rerender(<BrowserPane {...props} active={false} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({ bounds: null }),
    ),
  );
  await act(() => appClose.run());
  expect(mocks.invoke).toHaveBeenLastCalledWith(
    "browser_close",
    expect.anything(),
  );
});
it("closes after a late native creation and refuses active schemes in the address field", async () => {
  let resolve!: () => void;
  const pending = new Promise<void>((done) => {
    resolve = done;
  });
  mocks.invoke.mockImplementation((command: string) =>
    command === "browser_create" ? pending : Promise.resolve(),
  );
  const view = render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  view.unmount();
  await act(async () => resolve());
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_close",
      expect.anything(),
    ),
  );
  mocks.invoke.mockResolvedValue(undefined);
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(
      (screen.getByRole("textbox", { name: "网页地址" }) as HTMLInputElement)
        .disabled,
    ).toBe(false),
  );
  fireEvent.change(screen.getByRole("textbox", { name: "网页地址" }), {
    target: { value: "javascript:alert(1)" },
  });
  fireEvent.submit(
    screen.getByRole("textbox", { name: "网页地址" }).closest("form")!,
  );
  expect(
    mocks.invoke.mock.calls.filter(([command]) => command === "browser_action"),
  ).toHaveLength(0);
});

it("routes popup events to an independent tab without changing the opener URL", async () => {
  updateWorkspace(props.workspaceId, {
    tabs: [props.tab],
    current: props.tab.id,
  });
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([command]) => command === "browser_create",
  )![1].id;
  act(() =>
    mocks.events.get("browser-new-tab")?.({
      payload: { id, url: props.tab.url },
    }),
  );
  expect(readWorkspace(props.workspaceId).tabs).toHaveLength(2);
  expect(readWorkspace(props.workspaceId).tabs[0]).toEqual(props.tab);
  expect(readWorkspace(props.workspaceId).current).not.toBe(props.tab.id);
});
it("does not recreate cleared history from reload or late title events", async () => {
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([name]) => name === "browser_create",
  )![1].id;
  act(() =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: props.tab.url, record: true },
    }),
  );
  expect(readBrowserHistory()).toHaveLength(1);
  clearBrowserHistory();
  act(() =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: props.tab.url, title: "Late title", record: false },
    }),
  );
  expect(readBrowserHistory()).toHaveLength(0);
  act(() =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: props.tab.url, record: false },
    }),
  );
  expect(readBrowserHistory()).toHaveLength(0);
  act(() =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: props.tab.url, record: true },
    }),
  );
  expect(readBrowserHistory()[0].title).toBe("Late title");
});

it("disconnects document.body MutationObserver while inactive and re-observes on re-activation", async () => {
  const bodyObservers = new Set<MutationObserver>();
  const originalObserve = MutationObserver.prototype.observe;
  const originalDisconnect = MutationObserver.prototype.disconnect;
  vi.spyOn(MutationObserver.prototype, "observe").mockImplementation(function (
    this: MutationObserver,
    target: Node,
    options?: MutationObserverInit,
  ) {
    if (
      target === document.body &&
      options?.attributeFilter?.includes("hidden")
    ) {
      bodyObservers.add(this);
    }
    return originalObserve.call(this, target, options);
  });
  vi.spyOn(MutationObserver.prototype, "disconnect").mockImplementation(
    function (this: MutationObserver) {
      bodyObservers.delete(this);
      return originalDisconnect.call(this);
    },
  );
  const view = render(<BrowserPane {...props} active />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_sync",
      expect.objectContaining({
        bounds: expect.objectContaining({ width: 320 }),
      }),
    ),
  );
  expect(bodyObservers.size).toBe(1);

  view.rerender(<BrowserPane {...props} active={false} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({ bounds: null }),
    ),
  );
  expect(bodyObservers.size).toBe(0);

  mocks.invoke.mockClear();
  mocks.preview.mockClear();
  const dialog = document.createElement("div");
  dialog.setAttribute("role", "dialog");
  document.body.append(dialog);
  await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  expect(mocks.preview).not.toHaveBeenCalled();
  expect(mocks.invoke).not.toHaveBeenCalled();
  dialog.remove();

  view.rerender(<BrowserPane {...props} active />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({
        bounds: expect.objectContaining({ width: 320 }),
      }),
    ),
  );
  expect(bodyObservers.size).toBe(1);
});

it("evicts the oldest hidden surface beyond MAX_RETAINED_BROWSERS and restores its latest URL", async () => {
  const count = MAX_RETAINED_BROWSERS + 2;
  const tabs = Array.from({ length: count }, (_, index) => ({
    id: `tab-${index}`,
    kind: "browser" as const,
    url: `https://tab-${index}.example/`,
    title: `Tab ${index}`,
  }));
  const renderPanes = (activeIndex: number, firstUrl = tabs[0].url) => (
    <>
      {tabs.map((tab, index) => (
        <BrowserPane
          key={tab.id}
          workspaceId={props.workspaceId}
          tab={index === 0 ? { ...tab, url: firstUrl } : tab}
          active={index === activeIndex}
        />
      ))}
    </>
  );

  const view = render(renderPanes(0));
  await waitFor(() =>
    expect(
      mocks.invoke.mock.calls.filter(([cmd]) => cmd === "browser_create"),
    ).toHaveLength(1),
  );
  const firstId = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;
  const navigatedUrl = "https://navigated.example/updated";
  act(() =>
    mocks.events.get("browser-location")?.({
      payload: { id: firstId, url: navigatedUrl, record: true },
    }),
  );
  view.rerender(renderPanes(0, navigatedUrl));

  for (let index = 1; index < count - 1; index++) {
    view.rerender(renderPanes(index, navigatedUrl));
    await waitFor(() =>
      expect(
        mocks.invoke.mock.calls.filter(([cmd]) => cmd === "browser_create"),
      ).toHaveLength(index + 1),
    );
  }
  expect(
    mocks.invoke.mock.calls.filter(([cmd]) => cmd === "browser_close"),
  ).toHaveLength(0);

  view.rerender(renderPanes(count - 1, navigatedUrl));
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith("browser_close", { id: firstId }),
  );

  mocks.invoke.mockClear();
  view.rerender(renderPanes(0, navigatedUrl));
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.objectContaining({ id: firstId, url: navigatedUrl }),
    ),
  );
});

it("hibernates a hidden surface after BROWSER_IDLE_TTL_MS and restores it on re-selection", async () => {
  vi.useFakeTimers();
  try {
    const view = render(<BrowserPane {...props} active />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20);
    });
    const created = mocks.invoke.mock.calls.find(
      ([cmd]) => cmd === "browser_create",
    );
    expect(created).toBeTruthy();
    const id = created![1].id as string;

    view.rerender(<BrowserPane {...props} active={false} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(BROWSER_IDLE_TTL_MS - 1_000);
    });
    expect(mocks.invoke).not.toHaveBeenCalledWith("browser_close", { id });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });
    expect(mocks.invoke).toHaveBeenCalledWith("browser_close", { id });

    mocks.invoke.mockClear();
    view.rerender(<BrowserPane {...props} active />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20);
    });
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.objectContaining({ id, url: props.tab.url }),
    );
  } finally {
    cleanup();
    vi.useRealTimers();
  }
});

it("prompts for external app deep links every time, preserves the page, and launches via single-use token", async () => {
  const ssoUrl = "https://passport.feishu.cn/accounts/page/login";
  render(<BrowserPane {...props} tab={{ ...props.tab, url: ssoUrl }} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "11111111-1111-4111-8111-111111111111",
        url: "lark://passport/sso?ticket=abc",
        scheme: "lark",
        appName: "飞书",
        site: "passport.feishu.cn",
        scope: "https://passport.feishu.cn",
      },
    }),
  );

  expect(
    await screen.findByRole("dialog", { name: "打开“飞书”？" }),
  ).toBeTruthy();
  expect(
    screen.getByText("passport.feishu.cn 请求打开外部应用“飞书”。"),
  ).toBeTruthy();
  expect(screen.getByText("lark://passport/sso?ticket=abc")).toBeTruthy();

  // Native child WebView is hidden behind the preview while the confirmation modal is open.
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_sync",
      expect.objectContaining({ id, bounds: null }),
    ),
  );

  await act(async () =>
    fireEvent.click(screen.getByRole("button", { name: "打开“飞书”" })),
  );
  expect(mocks.invoke).toHaveBeenCalledWith("browser_open_external_app", {
    id,
    token: "11111111-1111-4111-8111-111111111111",
  });
  await waitFor(() =>
    expect(screen.queryByRole("dialog", { name: "打开“飞书”？" })).toBeNull(),
  );
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({
        id,
        bounds: expect.objectContaining({ width: 320 }),
      }),
    ),
  );

  // Subsequent clicks prompt again and can be cancelled cleanly.
  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "33333333-3333-4333-8333-333333333333",
        url: "lark://passport/sso?ticket=retry",
        scheme: "lark",
        appName: "飞书",
        site: "passport.feishu.cn",
      },
    }),
  );
  expect(
    await screen.findByRole("dialog", { name: "打开“飞书”？" }),
  ).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "取消" }));
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "33333333-3333-4333-8333-333333333333",
  });
  await waitFor(() =>
    expect(screen.queryByRole("dialog", { name: "打开“飞书”？" })).toBeNull(),
  );
});

it("hides the entire native page in side-by-side split layout even when the centered dialog does not overlap the browser column", async () => {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
    function (this: HTMLElement) {
      if (this.classList.contains("browser-surface")) {
        return {
          x: 780,
          y: 88,
          width: 500,
          height: 600,
          left: 780,
          top: 88,
          right: 1280,
          bottom: 688,
          toJSON() {},
        };
      }
      if (this.getAttribute("role") === "dialog") {
        // Centered 380px modal in a 1280px split window (x = 450..830 or 260..640): zero overlap with right pane.
        return {
          x: 260,
          y: 220,
          width: 380,
          height: 220,
          left: 260,
          top: 220,
          right: 640,
          bottom: 440,
          toJSON() {},
        };
      }
      return {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
        toJSON() {},
      };
    },
  );

  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_sync",
      expect.objectContaining({
        bounds: expect.objectContaining({ x: 780, width: 500 }),
      }),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "66666666-6666-4666-8666-666666666666",
        url: "lark://passport/sso?ticket=split",
        scheme: "lark",
        appName: "飞书",
        site: "example.com",
      },
    }),
  );
  expect(
    await screen.findByRole("dialog", { name: "打开“飞书”？" }),
  ).toBeTruthy();
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith("browser_sync", {
      id,
      bounds: null,
    }),
  );
  expect(
    document.querySelector(".browser-page-preview")?.getAttribute("src"),
  ).toBe("blob:page-preview");

  fireEvent.click(screen.getByRole("button", { name: "取消" }));
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "browser_sync",
      expect.objectContaining({
        id,
        bounds: expect.objectContaining({ x: 780, width: 500 }),
      }),
    ),
  );
});

it("closes expired external-app prompts and adopts fresh retry grants after grant expiry", async () => {
  vi.useFakeTimers();
  try {
    render(<BrowserPane {...props} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20);
    });
    const id = mocks.invoke.mock.calls.find(
      ([cmd]) => cmd === "browser_create",
    )![1].id as string;

    // 1. If a newer grant arrives after backend expiry before the UI timer fires,
    // replace the stale dialog instead of dismissing the fresh retry token.
    await act(async () =>
      mocks.events.get("browser-external-app")?.({
        payload: {
          id,
          token: "77777777-7777-4777-8777-777777777777",
          url: "lark://passport/sso?ticket=expired",
          scheme: "lark",
          appName: "飞书",
          site: "example.com",
        },
      }),
    );
    expect(screen.getByRole("dialog", { name: "打开“飞书”？" })).toBeTruthy();

    await act(async () =>
      mocks.events.get("browser-external-app")?.({
        payload: {
          id,
          token: "88888888-8888-4888-8888-888888888888",
          url: "lark://passport/sso?ticket=fresh-retry",
          scheme: "lark",
          appName: "飞书",
          site: "example.com",
        },
      }),
    );
    expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
      id,
      token: "77777777-7777-4777-8777-777777777777",
    });
    expect(mocks.invoke).not.toHaveBeenCalledWith(
      "browser_dismiss_external_app",
      {
        id,
        token: "88888888-8888-4888-8888-888888888888",
      },
    );
    expect(
      screen.getByText("lark://passport/sso?ticket=fresh-retry"),
    ).toBeTruthy();

    // 2. Advancing past EXTERNAL_APP_PROMPT_TTL_MS automatically closes the expired dialog.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(EXTERNAL_APP_PROMPT_TTL_MS + 50);
    });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
      id,
      token: "88888888-8888-4888-8888-888888888888",
    });

    // 3. A subsequent retry opens and launches cleanly.
    await act(async () =>
      mocks.events.get("browser-external-app")?.({
        payload: {
          id,
          token: "99999999-9999-4999-8999-999999999999",
          url: "lark://passport/sso?ticket=after-ttl",
          scheme: "lark",
          appName: "飞书",
          site: "example.com",
        },
      }),
    );
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "打开“飞书”" })),
    );
    expect(mocks.invoke).toHaveBeenCalledWith("browser_open_external_app", {
      id,
      token: "99999999-9999-4999-8999-999999999999",
    });
  } finally {
    cleanup();
    vi.useRealTimers();
  }
});

it("closes an open external-app confirmation dialog when the page navigates to about:blank", async () => {
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        url: "lark://passport/sso?ticket=blank-test",
        scheme: "lark",
        appName: "飞书",
        site: "example.com",
      },
    }),
  );
  expect(
    await screen.findByRole("dialog", { name: "打开“飞书”？" }),
  ).toBeTruthy();

  await act(async () =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: "about:blank", record: true },
    }),
  );
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
  });
});

it("auto-dismisses background external-app prompts when inactive and keeps modal visible on preview failure", async () => {
  mocks.preview.mockRejectedValue(new Error("网页画面暂不可用"));
  const view = render(<BrowserPane {...props} active />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "44444444-4444-4444-8444-444444444444",
        url: "lark://applink.feishu.cn/client/op/open",
        scheme: "lark",
        appName: null,
        site: null,
      },
    }),
  );
  expect(
    await screen.findByRole("dialog", { name: "打开外部应用？" }),
  ).toBeTruthy();
  // Even when preview capture fails, the child WebView is hidden so the modal stays clickable.
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith("browser_sync", {
      id,
      bounds: null,
    }),
  );

  // Switching away from the tab dismisses the pending prompt and unlocks its grant.
  view.rerender(<BrowserPane {...props} active={false} />);
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "44444444-4444-4444-8444-444444444444",
  });

  // Hidden tabs never pop modal prompts over unrelated active tabs.
  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "55555555-5555-4555-8555-555555555555",
        url: "lark://applink.feishu.cn/client/op/open",
        scheme: "lark",
        appName: "飞书",
        site: "applink.feishu.cn",
      },
    }),
  );
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "55555555-5555-4555-8555-555555555555",
  });
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("remounts confirm controls and resets focus to Cancel when a replacement grant arrives", async () => {
  render(<BrowserPane {...props} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        url: "lark://passport/sso?ticket=first-grant",
        scheme: "lark",
        appName: "飞书",
        site: "passport.feishu.cn",
        scope: "https://passport.feishu.cn",
      },
    }),
  );
  const oldConfirmButton = await screen.findByRole("button", {
    name: "打开“飞书”",
  });
  act(() => oldConfirmButton.focus());
  expect(document.activeElement).toBe(oldConfirmButton);

  // Replacement grant arrives (e.g. after backend TTL expiry or retry): old confirm DOM node
  // must unmount, keyboard focus must reset to Cancel, and stale clicks on oldConfirmButton must no-op.
  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        url: "lark://passport/sso?ticket=second-grant",
        scheme: "lark",
        appName: "飞书",
        site: "embed.other.example",
        scope: "https://embed.other.example",
      },
    }),
  );
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
  });
  expect(oldConfirmButton.isConnected).toBe(false);

  const newConfirmButton = screen.getByRole("button", { name: "打开“飞书”" });
  const newCancelButton = screen.getByRole("button", { name: "取消" });
  expect(newConfirmButton).not.toBe(oldConfirmButton);
  expect(document.activeElement).toBe(newCancelButton);

  await act(async () => fireEvent.click(oldConfirmButton));
  expect(mocks.invoke).not.toHaveBeenCalledWith(
    "browser_open_external_app",
    expect.anything(),
  );

  await act(async () => fireEvent.click(newConfirmButton));
  expect(mocks.invoke).toHaveBeenCalledWith("browser_open_external_app", {
    id,
    token: "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
  });
});

it("keeps cross-origin iframe prompts open across same-origin top-level updates and closes on top-level navigation", async () => {
  const hostUrl = "https://console.example.com/workspace";
  render(<BrowserPane {...props} tab={{ ...props.tab, url: hostUrl }} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  act(() =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: hostUrl, title: "Workspace", record: true },
    }),
  );

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
        url: "lark://passport/sso?ticket=iframe-sso",
        scheme: "lark",
        appName: "飞书",
        site: "sso.widget.example",
        scope: "https://sso.widget.example",
      },
    }),
  );
  expect(
    await screen.findByText("sso.widget.example 请求打开外部应用“飞书”。"),
  ).toBeTruthy();

  // Top-level title updates or same-origin SPA polling must not dismiss the iframe's prompt.
  act(() =>
    mocks.events.get("browser-location")?.({
      payload: {
        id,
        url: "https://console.example.com/workspace?poll=1",
        title: "Waiting for SSO",
        record: false,
      },
    }),
  );
  expect(screen.getByRole("dialog", { name: "打开“飞书”？" })).toBeTruthy();

  // Navigating the top-level document away—even to the iframe's own origin—closes and dismisses the prompt.
  await act(async () =>
    mocks.events.get("browser-location")?.({
      payload: {
        id,
        url: "https://sso.widget.example/landing",
        record: true,
      },
    }),
  );
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
  });
});

it("renders generic attribution when request source is unverified and closes on uncommitted page navigation", async () => {
  render(<BrowserPane {...props} tab={{ ...props.tab, url: "" }} />);
  await waitFor(() =>
    expect(mocks.invoke).toHaveBeenCalledWith(
      "browser_create",
      expect.anything(),
    ),
  );
  const id = mocks.invoke.mock.calls.find(
    ([cmd]) => cmd === "browser_create",
  )![1].id as string;

  await act(async () =>
    mocks.events.get("browser-external-app")?.({
      payload: {
        id,
        token: "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee",
        url: "lark://passport/sso?ticket=unverified",
        scheme: "lark",
        appName: "飞书",
        site: null,
        scope: "about:blank",
      },
    }),
  );
  expect(
    await screen.findByText("此网页 请求打开外部应用“飞书”。"),
  ).toBeTruthy();

  await act(async () =>
    mocks.events.get("browser-location")?.({
      payload: { id, url: "https://other.example/landing", record: true },
    }),
  );
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(mocks.invoke).toHaveBeenCalledWith("browser_dismiss_external_app", {
    id,
    token: "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee",
  });
});
