// @vitest-environment jsdom
import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { APPEARANCE_EVENT } from "./appearance";
import { renderWithStatus as render } from "./test/renderWithStatus";
import { TerminalPane, handleTerminalKeyEvent } from "./TerminalPane";
import type { Request, Response, TerminalInfo } from "./protocol";
const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  write: vi.fn(),
  input: null as null | ((text: string) => void),
  dispose: vi.fn(),
  onExited: vi.fn(),
  options: {} as Record<string, unknown>,
}));
vi.mock("./api", () => ({
  request: mocks.request,
  message: (e: unknown) => String(e),
}));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    options = mocks.options;
    cols = 80;
    rows = 24;
    loadAddon() {}
    open() {}
    focus() {}
    reset() {}
    dispose = mocks.dispose;
    write = mocks.write;
    onData(fn: (text: string) => void) {
      mocks.input = fn;
    }
    onBinary() {}
    attachCustomKeyEventHandler() {}
  },
}));
vi.mock("@xterm/addon-fit", () => ({
  FitAddon: class {
    fit() {}
  },
}));
const terminal: TerminalInfo = {
  id: "test-terminal",
  project_id: "project",
  title: "sh",
  exited: false,
  exit_code: null,
};
beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  mocks.options = {};
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  mocks.write.mockImplementation((_data, done) => done());
  mocks.request.mockImplementation(
    async (_host: string, request: Request): Promise<Response> =>
      request.method === "read_terminal"
        ? {
            kind: "terminal_output",
            terminal,
            data: [],
            next: 0,
            has_more: false,
            truncated: false,
          }
        : { kind: "ok" },
  );
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
it("keeps emulator and cursor across hidden tabs and serializes pending output", async () => {
  let finish!: () => void;
  mocks.write.mockImplementationOnce((_data, done) => {
    finish = done;
  });
  mocks.request.mockImplementation(
    async (_host: string, request: Request): Promise<Response> =>
      request.method === "read_terminal"
        ? {
            kind: "terminal_output",
            terminal,
            data: request.after === 0 ? [65] : [],
            next: 1,
            has_more: false,
            truncated: false,
          }
        : { kind: "ok" },
  );
  const props = {
    hostId: "host",
    terminal,
    active: true,
    connected: true,
    onExited: mocks.onExited,
  };
  const view = render(<TerminalPane {...props} />);
  await act(async () => {});
  expect(mocks.write).toHaveBeenCalledTimes(1);
  view.rerender(<TerminalPane {...props} active={false} />);
  view.rerender(<TerminalPane {...props} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(160);
  });
  expect(
    mocks.request.mock.calls.filter((c) => c[1].method === "read_terminal"),
  ).toHaveLength(1);
  await act(async () => {
    finish();
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(mocks.request).toHaveBeenLastCalledWith("host", {
    method: "read_terminal",
    terminal_id: "test-terminal",
    after: 1,
  });
  expect(mocks.write).toHaveBeenCalledTimes(1);
  expect(mocks.dispose).not.toHaveBeenCalled();
});
it("does not replay ambiguous input or queued commands on retry", async () => {
  mocks.request.mockImplementation(
    async (_host: string, request: Request): Promise<Response> => {
      if (request.method === "write_terminal")
        throw new Error("transport lost");
      return {
        kind: "terminal_output",
        terminal,
        data: [],
        next: 0,
        has_more: false,
        truncated: false,
      };
    },
  );
  render(
    <TerminalPane
      hostId="host"
      terminal={terminal}
      active
      connected
      onExited={mocks.onExited}
    />,
  );
  await act(async () => {});
  await act(async () => {
    mocks.input?.("command one\r");
    mocks.input?.("command two\r");
  });
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  expect(screen.getByRole("dialog").textContent).toContain("未自动重发");
  expect(
    mocks.request.mock.calls.filter((c) => c[1].method === "write_terminal"),
  ).toHaveLength(1);
  await act(async () => {
    screen.getByText("重新连接").click();
    await vi.advanceTimersByTimeAsync(200);
  });
  expect(
    mocks.request.mock.calls.filter((c) => c[1].method === "write_terminal"),
  ).toHaveLength(1);
});

it("refreshes colors and fonts without recreating a live terminal or replaying input", async () => {
  const view = render(
    <TerminalPane
      hostId="local"
      terminal={terminal}
      active
      connected
      onExited={mocks.onExited}
    />,
  );
  const pane = view.container.querySelector<HTMLElement>(".terminal-screen")!;
  pane.style.setProperty("--color-canvas", "#ffffff");
  pane.style.setProperty("--color-text", "#202020");
  pane.style.setProperty("--font-code", "Menlo, monospace");
  pane.style.setProperty("--weight-code", "500");
  await act(async () => window.dispatchEvent(new Event(APPEARANCE_EVENT)));
  expect(mocks.options.theme).toMatchObject({
    background: "#ffffff",
    foreground: "#202020",
  });
  expect(mocks.options.fontFamily).toBe("Menlo, monospace");
  expect(mocks.options.fontWeight).toBe(500);
  expect(mocks.dispose).not.toHaveBeenCalled();
  expect(
    mocks.request.mock.calls.some(
      ([, request]) => request.method === "write_terminal",
    ),
  ).toBe(false);
});

it("closes a hidden terminal on App Quit and reports a failed close", async () => {
  const { appClose } = await import("./appLifecycle");
  let fail = true;
  mocks.request.mockImplementation(async (_host: string, r: Request) => {
    if (r.method === "close_terminal" && fail) throw new Error("offline");
    return { kind: "ok" };
  });
  render(
    <TerminalPane
      hostId="remote"
      terminal={terminal}
      active={false}
      connected={false}
      onExited={mocks.onExited}
    />,
  );
  await act(async () => {
    await expect(appClose.run()).rejects.toThrow("终端 sh · remote：offline");
  });
  fail = false;
  await act(async () => {
    appClose.resume();
    await appClose.run();
  });
  expect(mocks.request).toHaveBeenCalledWith("remote", {
    method: "close_terminal",
    terminal_id: terminal.id,
  });
  expect(mocks.onExited).not.toHaveBeenCalled();
});

it("reports confirmed shell exit once after draining and parsing all output", async () => {
  let finish!: () => void;
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> => {
      if (r.method !== "read_terminal") return { kind: "ok" };
      return {
        kind: "terminal_output",
        terminal: { ...terminal, exited: true, exit_code: 0 },
        data: [r.after === 0 ? 65 : 66],
        next: r.after === 0 ? 1 : 2,
        has_more: r.after === 0,
        truncated: false,
      };
    },
  );
  mocks.write.mockImplementationOnce((_data, done) => done());
  mocks.write.mockImplementationOnce((_data, done) => {
    finish = done;
  });
  const props = {
    hostId: "remote",
    terminal,
    active: true,
    connected: true,
    onExited: mocks.onExited,
  };
  const view = render(<TerminalPane {...props} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(80);
  });
  expect(mocks.write).toHaveBeenCalledTimes(2);
  expect(mocks.onExited).not.toHaveBeenCalled();
  await act(async () => {
    finish();
  });
  expect(mocks.onExited).toHaveBeenCalledTimes(1);
  expect(screen.queryByText(/Shell 已退出/)).toBeNull();
  expect(mocks.options.disableStdin).toBe(true);
  const laterCallback = vi.fn();
  view.rerender(<TerminalPane {...props} onExited={laterCallback} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(240);
    mocks.input?.("another command\r");
  });
  expect(laterCallback).not.toHaveBeenCalled();
  expect(
    mocks.request.mock.calls.filter(([, r]) => r.method === "read_terminal"),
  ).toHaveLength(2);
  expect(
    mocks.request.mock.calls.some(([, r]) => r.method === "write_terminal"),
  ).toBe(false);
});

it("retires a restored exited terminal even while hidden", async () => {
  const props = {
    hostId: "remote",
    terminal: { ...terminal, exited: true, exit_code: 0 },
    active: false,
    connected: true,
    onExited: mocks.onExited,
  };
  const view = render(<TerminalPane {...props} />);
  await act(async () => {});
  expect(mocks.onExited).toHaveBeenCalledTimes(1);
  view.rerender(<TerminalPane {...props} active />);
  await act(async () => {});
  expect(mocks.onExited).toHaveBeenCalledTimes(1);
});

it("keeps a live terminal after nested-shell logout, read failure, or disconnect", async () => {
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> => {
      if (r.method !== "read_terminal") return { kind: "ok" };
      if (r.after > 0) throw new Error("transport lost");
      return {
        kind: "terminal_output",
        terminal,
        data: Array.from(new TextEncoder().encode("exit\r\nlogout\r\n$ ")),
        next: 20,
        has_more: false,
        truncated: false,
      };
    },
  );
  const props = {
    hostId: "local",
    terminal,
    active: true,
    connected: true,
    onExited: mocks.onExited,
  };
  const view = render(<TerminalPane {...props} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  fireEvent.click(screen.getByRole("button", { name: "状态提示（1）" }));
  expect(screen.getByRole("dialog").textContent).toContain("transport lost");
  view.rerender(<TerminalPane {...props} connected={false} />);
  expect(screen.queryByText("transport lost")).toBeNull();
  expect(screen.getByRole("button", { name: "状态提示" })).toBeTruthy();
  expect(mocks.onExited).not.toHaveBeenCalled();
});

it("emits onTerminalChange only when cwd or foreground_busy changes and routes imperative sendInput through serialized write_terminal", async () => {
  let currentSnapshot: TerminalInfo = { ...terminal, cwd: "/work/root" };
  mocks.request.mockImplementation(
    async (_host: string, r: Request): Promise<Response> => {
      if (r.method === "read_terminal") {
        return {
          kind: "terminal_output",
          terminal: currentSnapshot,
          data: [],
          next: 0,
          has_more: false,
          truncated: false,
        };
      }
      return { kind: "ok" };
    },
  );
  const onChange = vi.fn();
  let handle: {
    sendInput: (text: string) => boolean;
    focus: () => void;
  } | null = null;

  render(
    <TerminalPane
      hostId="local"
      terminal={currentSnapshot}
      active
      connected
      onExited={mocks.onExited}
      onTerminalChange={onChange}
      registerHandle={(h) => {
        handle = h;
      }}
    />,
  );
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(onChange).not.toHaveBeenCalled();

  currentSnapshot = {
    ...terminal,
    cwd: "/work/logs",
    foreground_busy: true,
  };
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(onChange).toHaveBeenCalledTimes(1);
  expect(onChange).toHaveBeenLastCalledWith(currentSnapshot);

  await act(async () => {
    expect(handle?.sendInput("\x05\x15cd -- '/work/root'\r")).toBe(true);
  });
  expect(mocks.request).toHaveBeenCalledWith("local", {
    method: "write_terminal",
    terminal_id: terminal.id,
    data: Array.from(new TextEncoder().encode("\x05\x15cd -- '/work/root'\r")),
  });
});

it("pauses xterm cursor blinking while hidden and resumes when shown without disposing", async () => {
  const props = {
    hostId: "local",
    terminal,
    active: true,
    connected: true,
    onExited: mocks.onExited,
  };
  const view = render(<TerminalPane {...props} />);
  await act(async () => {});
  expect(mocks.options.cursorBlink).toBe(true);
  view.rerender(<TerminalPane {...props} active={false} />);
  await act(async () => {});
  expect(mocks.options.cursorBlink).toBe(false);
  expect(mocks.dispose).not.toHaveBeenCalled();
  view.rerender(<TerminalPane {...props} active />);
  await act(async () => {});
  expect(mocks.options.cursorBlink).toBe(true);
});

it("handles macOS Cmd and Windows Ctrl/Ctrl+Shift copy/paste without breaking Ctrl+C interrupt", async () => {
  const makeEvent = (
    overrides: Partial<{
      type: string;
      key: string;
      metaKey: boolean;
      ctrlKey: boolean;
      shiftKey: boolean;
      altKey: boolean;
    }>,
  ) => ({
    type: "keydown",
    key: "",
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    preventDefault: vi.fn(),
    ...overrides,
  });
  const makeTerm = (selection = "") => {
    let current = selection;
    return {
      hasSelection: () => current.length > 0,
      getSelection: () => current,
      clearSelection: vi.fn(() => {
        current = "";
      }),
      paste: vi.fn(),
    };
  };

  const copy = vi.fn(async () => {});
  const macTerm = makeTerm("selected");
  expect(
    handleTerminalKeyEvent(makeEvent({ key: "c", metaKey: true }), macTerm, {
      platform: "MacIntel",
      copy,
    }),
  ).toBe(false);
  expect(
    handleTerminalKeyEvent(makeEvent({ key: "c", ctrlKey: true }), macTerm, {
      platform: "MacIntel",
      copy,
    }),
  ).toBe(true);
  expect(copy).not.toHaveBeenCalled();

  const selectedTerm = makeTerm("hello");
  const copyEvent = makeEvent({ key: "c", ctrlKey: true });
  expect(
    handleTerminalKeyEvent(copyEvent, selectedTerm, {
      platform: "Win32",
      copy,
    }),
  ).toBe(false);
  expect(copyEvent.preventDefault).toHaveBeenCalled();
  expect(copy).toHaveBeenCalledWith("hello");
  expect(selectedTerm.clearSelection).toHaveBeenCalled();

  const emptyTerm = makeTerm("");
  expect(
    handleTerminalKeyEvent(makeEvent({ key: "c", ctrlKey: true }), emptyTerm, {
      platform: "Win32",
      copy,
    }),
  ).toBe(true);

  const shiftCopy = makeEvent({ key: "C", ctrlKey: true, shiftKey: true });
  expect(
    handleTerminalKeyEvent(shiftCopy, makeTerm("output"), {
      platform: "Win32",
      copy,
    }),
  ).toBe(false);
  expect(copy).toHaveBeenCalledWith("output");

  expect(
    handleTerminalKeyEvent(makeEvent({ key: "v", ctrlKey: true }), emptyTerm, {
      platform: "Win32",
      copy,
    }),
  ).toBe(false);

  const readClipboard = vi.fn(async () => "pasted text");
  const pasteTerm = makeTerm("");
  expect(
    handleTerminalKeyEvent(
      makeEvent({ key: "V", ctrlKey: true, shiftKey: true }),
      pasteTerm,
      { platform: "Win32", copy, readClipboard },
    ),
  ).toBe(false);
  await Promise.resolve();
  expect(pasteTerm.paste).toHaveBeenCalledWith("pasted text");

  expect(
    handleTerminalKeyEvent(
      makeEvent({ key: "c", ctrlKey: true, altKey: true }),
      makeTerm("altgr"),
      { platform: "Win32", copy },
    ),
  ).toBe(true);
});
