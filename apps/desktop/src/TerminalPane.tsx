import { useAppClose } from "./appLifecycle";
import { terminalTheme } from "./terminalTheme";
import { useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { APPEARANCE_EVENT } from "./appearance";
import { request, message } from "./api";
import { decodeWireBytes } from "./binary";
import { copyText } from "./clipboard";
import type { TerminalInfo } from "./protocol";
import { useStatusIssues } from "./statusNotices";

export interface TerminalPaneHandle {
  sendInput: (text: string) => boolean;
  focus: () => void;
}

export function handleTerminalKeyEvent(
  e: Pick<
    KeyboardEvent,
    | "type"
    | "key"
    | "metaKey"
    | "ctrlKey"
    | "shiftKey"
    | "altKey"
    | "preventDefault"
  >,
  term: Pick<
    Terminal,
    "hasSelection" | "getSelection" | "clearSelection" | "paste"
  >,
  {
    platform = navigator.platform,
    copy = copyText,
    readClipboard = () =>
      navigator.clipboard?.readText?.() ?? Promise.resolve(""),
  }: {
    platform?: string;
    copy?: (text: string) => Promise<void>;
    readClipboard?: () => Promise<string>;
  } = {},
): boolean {
  const key = e.key.toLowerCase();
  if (e.metaKey && !e.ctrlKey && !e.altKey && ["c", "v", "a"].includes(key)) {
    return false;
  }
  if (!/^Win/i.test(platform) || !e.ctrlKey || e.metaKey || e.altKey) {
    return true;
  }
  if (key === "c") {
    if (e.shiftKey) {
      if (e.type === "keydown") {
        e.preventDefault();
        const selected = term.getSelection();
        if (selected) void copy(selected).catch(() => {});
      }
      return false;
    }
    if (term.hasSelection()) {
      if (e.type === "keydown") {
        e.preventDefault();
        const selected = term.getSelection();
        term.clearSelection();
        if (selected) void copy(selected).catch(() => {});
      }
      return false;
    }
    return true;
  }
  if (key === "v") {
    if (e.shiftKey) {
      if (e.type === "keydown") {
        e.preventDefault();
        void readClipboard()
          .then((text) => {
            if (text) term.paste(text);
          })
          .catch(() => {});
      }
      return false;
    }
    // Let WebView2 fire its native paste event into xterm's textarea.
    return false;
  }
  return true;
}

export function TerminalPane({
  hostId,
  terminal,
  active: visible,
  connected,
  onExited,
  onTerminalChange,
  registerHandle,
}: {
  hostId: string;
  terminal: TerminalInfo;
  active: boolean;
  connected: boolean;
  onExited: () => void;
  onTerminalChange?: (terminal: TerminalInfo) => void;
  registerHandle?: (handle: TerminalPaneHandle | null) => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const instance = useRef<{ term: Terminal; fit: FitAddon } | null>(null);
  const cursor = useRef(0);
  const polling = useRef(false);
  const exited = useRef(false);
  const exitReported = useRef(false);
  const writable = useRef(false);
  const pending = useRef(0);
  const chain = useRef(Promise.resolve());
  const sendBytesRef = useRef<((data: Uint8Array) => boolean) | null>(null);
  const wakePollRef = useRef<(() => void) | null>(null);
  const onTerminalChangeRef = useRef(onTerminalChange);
  onTerminalChangeRef.current = onTerminalChange;
  const lastServerSnapshotRef = useRef<{ cwd?: string; busy?: boolean }>({
    cwd: terminal.cwd,
    busy: terminal.foreground_busy,
  });
  const [error, setError] = useState("");
  const [revision, retry] = useState(0);
  const [ready, setReady] = useState(false);
  const [finished, setFinished] = useState(false);
  const [lost, setLost] = useState(false);
  const [closing, setClosing] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const active = visible && !closing;
  useStatusIssues([
    {
      id: `terminal:${hostId}:${terminal.id}`,
      title: `${terminal.title} 暂不可用`,
      error: active && connected ? error : "",
      pending: active && connected && retrying,
      action: {
        label: "重新连接",
        run: () => {
          setRetrying(true);
          setError("");
          retry((value) => value + 1);
        },
      },
    },
    {
      id: `terminal-output:${hostId}:${terminal.id}`,
      title: `${terminal.title} 的较早输出已超出缓存`,
      level: "info",
      error: active && lost ? "只显示最近的输出，终端仍可继续使用。" : "",
    },
  ]);
  useAppClose(
    `终端 ${terminal.title} · ${hostId}`,
    async () => {
      setClosing(true);
      writable.current = false;
      await chain.current.catch(() => undefined);
      await request(hostId, {
        method: "close_terminal",
        terminal_id: terminal.id,
      });
      exited.current = true;
      setFinished(true);
    },
    () => setClosing(false),
  );
  writable.current =
    !closing && connected && !error && ready && !finished && !terminal.exited;

  useEffect(() => {
    if ((!finished && !terminal.exited) || closing || exitReported.current)
      return;
    exitReported.current = true;
    onExited();
  }, [finished, terminal.exited, closing, onExited]);

  useEffect(
    () => () => {
      sendBytesRef.current = null;
      instance.current?.term.dispose();
      instance.current = null;
    },
    [],
  );
  useEffect(() => {
    if (!registerHandle) return;
    registerHandle({
      sendInput: (text: string) => {
        const ok =
          sendBytesRef.current?.(new TextEncoder().encode(text)) ?? false;
        if (ok) instance.current?.term.focus();
        return ok;
      },
      focus: () => instance.current?.term.focus(),
    });
    return () => registerHandle(null);
  }, [registerHandle]);
  useEffect(() => {
    if (!active || !container.current) return;
    if (!instance.current) {
      const styles = getComputedStyle(container.current);
      const term = new Terminal({
        cursorBlink: true,
        fontSize: 13,
        fontFamily: styles.getPropertyValue("--font-code").trim(),
        fontWeight: Number(
          styles.getPropertyValue("--weight-code").trim() || 400,
        ),
        scrollback: 5000,
        allowProposedApi: false,
        minimumContrastRatio: 4.5,
        theme: terminalTheme(styles),
      });
      const fit = new FitAddon();
      term.loadAddon(fit);
      term.open(container.current);
      instance.current = { term, fit };
      // Each input is sent exactly once; transport failures never replay commands.
      const input = (data: Uint8Array): boolean => {
        if (!writable.current) return false;
        if (pending.current + data.length > 64 * 1024) {
          setError("输入过多，尚未发送的内容已丢弃。请检查终端后继续。");
          writable.current = false;
          return false;
        }
        pending.current += data.length;
        chain.current = chain.current.then(async () => {
          try {
            if (!writable.current) return;
            for (let i = 0; i < data.length; i += 16 * 1024) {
              await request(hostId, {
                method: "write_terminal",
                terminal_id: terminal.id,
                data: Array.from(data.slice(i, i + 16 * 1024)),
              });
            }
            wakePollRef.current?.();
          } catch (e) {
            writable.current = false;
            setError(`输入可能部分送达，未自动重发。${message(e)}`);
          } finally {
            pending.current -= data.length;
          }
        });
        return true;
      };
      sendBytesRef.current = input;
      term.onData((data) => void input(new TextEncoder().encode(data)));
      term.onBinary(
        (data) => void input(Uint8Array.from(data, (c) => c.charCodeAt(0))),
      );
      // Let native copy/paste work on macOS (Cmd) and Windows (Ctrl/Ctrl+Shift)
      // while preserving Ctrl+C interrupt when nothing is selected.
      term.attachCustomKeyEventHandler((e) => handleTerminalKeyEvent(e, term));
      cursor.current = 0;
      setReady(true);
    }
    const { term, fit } = instance.current;
    let timer: ReturnType<typeof setTimeout>;
    let disposed = false;
    let resizing = false;
    let last = "";
    const resize = async () => {
      if (
        disposed ||
        !container.current?.clientWidth ||
        !container.current?.clientHeight
      )
        return;
      if (resizing) {
        timer = setTimeout(() => void resize(), 80);
        return;
      }
      fit.fit();
      const dimensions = `${term.cols}:${term.rows}`;
      if (
        !connected ||
        exited.current ||
        terminal.exited ||
        dimensions === last
      )
        return;
      resizing = true;
      try {
        await request(hostId, {
          method: "resize_terminal",
          terminal_id: terminal.id,
          cols: Math.min(500, Math.max(2, term.cols)),
          rows: Math.min(300, Math.max(1, term.rows)),
        });
        last = dimensions;
      } catch (e) {
        if (!disposed) setError(message(e));
      } finally {
        resizing = false;
      }
      if (!disposed && dimensions !== `${term.cols}:${term.rows}`)
        void resize();
    };
    const appearanceChanged = () => {
      if (!container.current) return;
      const styles = getComputedStyle(container.current);
      term.options.theme = terminalTheme(styles);
      term.options.fontFamily = styles.getPropertyValue("--font-code").trim();
      term.options.fontWeight = Number(
        styles.getPropertyValue("--weight-code").trim() || 400,
      );
      void resize();
    };
    appearanceChanged();
    window.addEventListener(APPEARANCE_EVENT, appearanceChanged);
    const observer = new ResizeObserver(() => {
      clearTimeout(timer);
      timer = setTimeout(() => void resize(), 80);
    });
    observer.observe(container.current);
    void resize();
    term.focus();
    return () => {
      disposed = true;
      observer.disconnect();
      window.removeEventListener(APPEARANCE_EVENT, appearanceChanged);
      clearTimeout(timer);
    };
  }, [active, connected, hostId, terminal.id, terminal.exited]);

  useEffect(() => {
    if (instance.current) {
      instance.current.term.options.disableStdin = !writable.current;
      // Pause xterm's blink interval while the terminal tab is hidden so
      // inactive workspaces stop waking WebKit's compositor/timer loop.
      instance.current.term.options.cursorBlink = active;
    }
  }, [active, connected, error, ready, finished, terminal.exited]);
  useEffect(() => {
    if (!active || !connected || !ready || exited.current) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    let idleDelayMs = 80;
    const poll = async () => {
      if (polling.current) {
        timer = setTimeout(() => void poll(), 80);
        return;
      }
      polling.current = true;
      try {
        const response = await request(hostId, {
          method: "read_terminal",
          terminal_id: terminal.id,
          after: cursor.current,
        });
        if (disposed) return;
        if (response.kind !== "terminal_output")
          throw new Error("终端响应格式不匹配");
        if (response.truncated) {
          instance.current?.term.reset();
          setLost(true);
        }
        const term = instance.current?.term;
        const outputBytes = decodeWireBytes(
          response.data,
          response.data_base64,
        );
        if (term && outputBytes.length) {
          idleDelayMs = 80;
          await new Promise<void>((resolve) =>
            term.write(outputBytes, resolve),
          );
        } else if (!response.has_more) {
          idleDelayMs = Math.min(480, Math.round(idleDelayMs * 1.5));
        }
        // Finish this batch even if the tab was hidden while xterm parsed it.
        cursor.current = response.next;
        const nextBusy = response.terminal.foreground_busy;
        if (
          response.terminal.cwd !== lastServerSnapshotRef.current.cwd ||
          nextBusy !== lastServerSnapshotRef.current.busy
        ) {
          lastServerSnapshotRef.current = {
            cwd: response.terminal.cwd,
            busy: nextBusy,
          };
          onTerminalChangeRef.current?.(response.terminal);
        }
        if (response.terminal.exited && !response.has_more) {
          exited.current = true;
          setFinished(true);
        } else if (!disposed) {
          const delay = response.has_more
            ? 0
            : document.visibilityState === "hidden"
              ? Math.max(idleDelayMs, 600)
              : idleDelayMs;
          timer = setTimeout(() => void poll(), delay);
        }
      } catch (e) {
        if (!disposed) setError(message(e));
      } finally {
        polling.current = false;
        if (!disposed) setRetrying(false);
      }
    };
    wakePollRef.current = () => {
      idleDelayMs = 80;
      if (!polling.current && !disposed) {
        clearTimeout(timer);
        timer = setTimeout(() => void poll(), 12);
      }
    };
    void poll();
    return () => {
      disposed = true;
      wakePollRef.current = null;
      clearTimeout(timer);
    };
  }, [active, connected, ready, hostId, terminal.id, revision]);
  return (
    <div className="terminal-pane">
      <div
        className="terminal-screen"
        ref={container}
        aria-label="交互式终端"
      />
    </div>
  );
}
