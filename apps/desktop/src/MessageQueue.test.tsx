// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  within,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { renderWithStatus as render } from "./test/renderWithStatus";
import { MessageQueue } from "./MessageQueue";
import { referencePrompt } from "./referenceMessage";
import type { QueuedMessage } from "./protocol";
const mocks = vi.hoisted(() => ({ request: vi.fn() }));
vi.mock("./api", () => ({ request: mocks.request, message: String }));
const props = {
  hostId: "ssh",
  sessionId: "s",
  active: true,
  connected: true,
  revision: "0",
  running: true,
};
let entry: QueuedMessage;
beforeEach(() => {
  vi.stubGlobal("PointerEvent", MouseEvent);
  entry = {
    request_id: "q",
    text: referencePrompt("Original message", [
      { name: "input.pdf", path: "/host/input.pdf", directory: false },
    ]),
    model: null,
    effort: null,
    permission_mode: null,
    revision: 3,
    created_at: 1,
  };
  mocks.request.mockReset().mockResolvedValue({
    kind: "message_queue",
    entries: [entry],
    paused: true,
    reason: "后台已重启",
  });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
it.each(["cancel", "take"])(
  "retires a captured provisional prediction only after confirmed %s, even after navigation",
  async (action) => {
    const retire = vi.fn();
    const capture = vi.fn(() => retire);
    const newerCapture = vi.fn(() => vi.fn());
    let finish!: (response: unknown) => void;
    const view = render(
      <MessageQueue
        {...props}
        onEdit={vi.fn()}
        captureQueuedPredictionRetirement={capture}
      />,
    );
    await screen.findByText("Original message");
    mocks.request.mockImplementation(async (_, command) =>
      command.method === "cancel_queued_message" ||
      command.method === "take_queued_message"
        ? new Promise((resolve) => {
            finish = resolve;
          })
        : { kind: "message_queue", entries: [], paused: false, reason: null },
    );
    if (action === "cancel")
      fireEvent.click(
        screen.getByRole("button", { name: "删除排队消息：Original message" }),
      );
    else {
      fireEvent.click(
        screen.getByRole("button", {
          name: "排队消息更多操作：Original message",
        }),
      );
      fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
    }
    expect(capture).toHaveBeenCalledWith("q");
    expect(retire).not.toHaveBeenCalled();
    view.rerender(
      <MessageQueue
        {...props}
        hostId="other"
        connected={false}
        captureQueuedPredictionRetirement={newerCapture}
      />,
    );
    await act(async () =>
      finish(
        action === "cancel"
          ? { kind: "message_queue", entries: [], paused: false, reason: null }
          : { kind: "queued_message_taken", entry },
      ),
    );
    expect(retire).toHaveBeenCalledOnce();
    expect(newerCapture).not.toHaveBeenCalled();
  },
);
it.each([
  "cancel-failure",
  "take-failure",
  "take-id",
  "take-revision",
  "cancel-wrong-kind",
  "cancel-still-pending",
])("never retires provisional prediction for %s", async (outcome) => {
  const retire = vi.fn();
  render(
    <MessageQueue
      {...props}
      onEdit={vi.fn()}
      captureQueuedPredictionRetirement={() => retire}
    />,
  );
  await screen.findByText("Original message");
  mocks.request.mockImplementation(async (_, command) => {
    if (command.method === "message_queue")
      return {
        kind: "message_queue",
        entries: [],
        paused: false,
        reason: null,
      };
    if (outcome.endsWith("failure")) throw new Error("Not confirmed");
    if (outcome.startsWith("take"))
      return {
        kind: "queued_message_taken",
        entry: {
          ...entry,
          request_id: outcome === "take-id" ? "other" : entry.request_id,
          revision: outcome === "take-revision" ? 4 : entry.revision,
        },
      };
    if (outcome === "cancel-wrong-kind") return { kind: "ok" };
    return {
      kind: "message_queue",
      entries: [entry],
      paused: false,
      reason: null,
    };
  });
  if (outcome.startsWith("cancel"))
    fireEvent.click(
      screen.getByRole("button", { name: "删除排队消息：Original message" }),
    );
  else {
    fireEvent.click(
      screen.getByRole("button", {
        name: "排队消息更多操作：Original message",
      }),
    );
    fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
  }
  await act(async () => {});
  expect(retire).not.toHaveBeenCalled();
});
it("does not infer queue retirement from an ordinary list omitting a request", async () => {
  const capture = vi.fn(() => vi.fn());
  mocks.request.mockResolvedValue({
    kind: "message_queue",
    entries: [],
    paused: false,
    reason: null,
  });
  render(
    <MessageQueue {...props} captureQueuedPredictionRetirement={capture} />,
  );
  await act(async () => {});
  expect(capture).not.toHaveBeenCalled();
});
it("takes an edited message out of the queue before restoring it to the composer", async () => {
  const onEdit = vi.fn();
  render(<MessageQueue {...props} onEdit={onEdit} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "排队消息更多操作：Original message",
    }),
  );
  mocks.request.mockImplementation(async (_, command) =>
    command.method === "take_queued_message"
      ? { kind: "queued_message_taken", entry }
      : { kind: "message_queue", entries: [], paused: true, reason: null },
  );
  fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
  await waitFor(() => expect(onEdit).toHaveBeenCalledWith(entry));
  expect(mocks.request).toHaveBeenCalledWith("ssh", {
    method: "take_queued_message",
    session_id: "s",
    request_id: "q",
    revision: 3,
  });
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(
    mocks.request.mock.calls.every(
      ([, r]) =>
        !["send", "send_queued", "edit_queued_message"].includes(r.method),
    ),
  ).toBe(true);
});
it("offers an explicit idempotent edit recovery after an ambiguous take response", async () => {
  const onEdit = vi.fn();
  render(<MessageQueue {...props} onEdit={onEdit} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "排队消息更多操作：Original message",
    }),
  );
  mocks.request.mockImplementation(async (_, command) => {
    if (command.method === "take_queued_message") throw new Error("响应丢失");
    return { kind: "message_queue", entries: [], paused: true, reason: null };
  });
  fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
  await waitFor(() =>
    expect(screen.queryByText("Original message")).toBeNull(),
  );
  expect(onEdit).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: /状态提示/ }));
  const recover = await screen.findByRole("button", { name: "恢复编辑内容" });
  mocks.request.mockResolvedValueOnce({ kind: "queued_message_taken", entry });
  fireEvent.click(recover);
  await waitFor(() => expect(onEdit).toHaveBeenCalledTimes(1));
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "take_queued_message",
    ),
  ).toHaveLength(2);
});
it("keeps the row after an ambiguous removal and requires explicit refresh", async () => {
  render(<MessageQueue {...props} />);
  const button = await screen.findByRole("button", {
    name: "删除排队消息：Original message",
  });
  mocks.request.mockRejectedValueOnce(new Error("响应丢失，请核对队列"));
  fireEvent.click(button);
  fireEvent.click(await screen.findByRole("button", { name: /状态提示/ }));
  expect(await screen.findByText("Error: 响应丢失，请核对队列")).toBeTruthy();
  expect(screen.getByText("Original message")).toBeTruthy();
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "cancel_queued_message",
    ),
  ).toHaveLength(1);
});
it("resumes only after the user clicks and never re-sends the queued text", async () => {
  render(<MessageQueue {...props} />);
  await screen.findByText("后台已重启");
  expect(
    mocks.request.mock.calls.every(([, r]) => r.method === "message_queue"),
  ).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "继续排队" }));
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith("ssh", {
      method: "resume_message_queue",
      session_id: "s",
      provider: null,
    }),
  );
});
it("stops polling hidden panes and fences a late response after changing hosts", async () => {
  let finish!: (value: unknown) => void;
  mocks.request.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  const view = render(<MessageQueue {...props} />);
  view.rerender(<MessageQueue {...props} hostId="other" connected={false} />);
  await act(async () =>
    finish({
      kind: "message_queue",
      entries: [entry],
      paused: false,
      reason: null,
    }),
  );
  expect(screen.queryByRole("region", { name: "待发送消息" })).toBeNull();
  expect(mocks.request).toHaveBeenCalledTimes(1);
});

function multiple() {
  return [
    entry,
    { ...entry, request_id: "b", text: "Second" },
    { ...entry, request_id: "c", text: "Third" },
  ];
}
it("persists drag ordering through the server with a full expected snapshot", async () => {
  const entries = multiple();
  let pending = entries;
  mocks.request.mockImplementation(async (_, request) => {
    if (request.method === "reorder_message_queue")
      pending = request.order.map((id: string) =>
        entries.find((item) => item.request_id === id)!,
      );
    return {
      kind: "message_queue",
      entries: pending,
      paused: false,
      reason: null,
    };
  });
  render(<MessageQueue {...props} />);
  const grip = await screen.findByRole("button", {
    name: "排序排队消息：Third",
  });
  const rows = screen.getAllByRole("listitem");
  vi.spyOn(screen.getByRole("list"), "getBoundingClientRect").mockReturnValue({
    left: 0,
    right: 300,
    top: 0,
    bottom: 120,
  } as DOMRect);
  rows.forEach((row, index) =>
    vi.spyOn(row, "getBoundingClientRect").mockReturnValue({
      top: index * 40,
      bottom: (index + 1) * 40,
      height: 40,
    } as DOMRect),
  );
  fireEvent.pointerDown(grip, { button: 0, clientX: 10, clientY: 100 });
  fireEvent.pointerMove(grip, { clientX: 10, clientY: 5 });
  expect(rows[0].className).toContain("message-queue-drop-before");
  fireEvent.pointerUp(grip, { clientX: 10, clientY: 5 });
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith("ssh", {
      method: "reorder_message_queue",
      session_id: "s",
      expected: ["q", "b", "c"],
      order: ["c", "q", "b"],
    }),
  );
  await waitFor(() =>
    expect(
      within(screen.getByRole("list")).getAllByRole("listitem")[0].textContent,
    ).toContain("Third"),
  );
  expect(
    within(screen.getByRole("region", { name: "待发送消息" })).getByRole(
      "status",
    ).textContent,
  ).toBe("待发送顺序已保存");
});
it("supports keyboard reorder and ignores outside drops and edge arrow keys", async () => {
  mocks.request.mockResolvedValue({
    kind: "message_queue",
    entries: multiple(),
    paused: false,
    reason: null,
  });
  render(<MessageQueue {...props} />);
  const first = await screen.findByRole("button", {
    name: "排序排队消息：Original message",
  });
  fireEvent.keyDown(first, { key: "ArrowUp" });
  fireEvent.drop(screen.getByText("Third").closest("li")!);
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "reorder_message_queue",
    ),
  ).toHaveLength(0);
  fireEvent.keyDown(first, { key: "ArrowDown" });
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith("ssh", {
      method: "reorder_message_queue",
      session_id: "s",
      expected: ["q", "b", "c"],
      order: ["b", "q", "c"],
    }),
  );
});
it("does not replay a failed reorder and refreshes a concurrently dispatched row", async () => {
  mocks.request.mockResolvedValue({
    kind: "message_queue",
    entries: multiple(),
    paused: false,
    reason: null,
  });
  render(<MessageQueue {...props} />);
  const first = await screen.findByRole("button", {
    name: "排序排队消息：Original message",
  });
  mocks.request.mockImplementation(async (_, request) => {
    if (request.method === "reorder_message_queue")
      throw new Error("队列已变化");
    return {
      kind: "message_queue",
      entries: multiple().slice(1),
      paused: false,
      reason: null,
    };
  });
  fireEvent.keyDown(first, { key: "ArrowDown" });
  await waitFor(() =>
    expect(screen.queryByText("Original message")).toBeNull(),
  );
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "reorder_message_queue",
    ),
  ).toHaveLength(1);
  expect(
    within(screen.getByRole("region", { name: "待发送消息" })).getByRole(
      "status",
    ).textContent,
  ).toBe("");
});

it("cancels pointer moves outside the list or on Escape without persisting", async () => {
  mocks.request.mockResolvedValue({
    kind: "message_queue",
    entries: multiple(),
    paused: false,
    reason: null,
  });
  render(<MessageQueue {...props} />);
  const grip = await screen.findByRole("button", {
    name: "排序排队消息：Third",
  });
  fireEvent.pointerDown(grip, { button: 0, clientX: 10, clientY: 100 });
  fireEvent.pointerMove(grip, { clientX: -10, clientY: -10 });
  fireEvent.pointerUp(grip);
  fireEvent.pointerDown(grip, { button: 0 });
  fireEvent.keyDown(grip, { key: "Escape" });
  fireEvent.pointerUp(grip);
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "reorder_message_queue",
    ),
  ).toHaveLength(0);
});
it("restores keyboard focus after the server confirms each consecutive move", async () => {
  let pending = multiple();
  mocks.request.mockImplementation(async (_, request) => {
    if (request.method === "reorder_message_queue")
      pending = request.order.map((id: string) =>
        pending.find((item) => item.request_id === id)!,
      );
    return {
      kind: "message_queue",
      entries: pending,
      paused: false,
      reason: null,
    };
  });
  render(<MessageQueue {...props} />);
  let grip = await screen.findByRole("button", {
    name: "排序排队消息：Original message",
  });
  fireEvent.keyDown(grip, { key: "ArrowDown" });
  await waitFor(() => {
    expect(
      within(screen.getByRole("list")).getAllByRole("listitem")[1].textContent,
    ).toContain("Original message");
    expect(document.activeElement).toBe(grip);
  });
  grip = screen.getByRole("button", { name: "排序排队消息：Original message" });
  fireEvent.keyDown(grip, { key: "ArrowDown" });
  await waitFor(() => {
    expect(
      within(screen.getByRole("list")).getAllByRole("listitem")[2].textContent,
    ).toContain("Original message");
    expect(document.activeElement).toBe(grip);
  });
  expect(mocks.request).toHaveBeenCalledWith("ssh", {
    method: "reorder_message_queue",
    session_id: "s",
    expected: ["b", "q", "c"],
    order: ["b", "c", "q"],
  });
});

it("uses a send arrow without guide text, alongside delete and the edit menu", async () => {
  render(<MessageQueue {...props} onEdit={vi.fn()} />);
  const send = await screen.findByRole("button", {
    name: "发送排队消息：Original message",
  });
  expect(send.textContent).toBe("");
  expect(screen.queryByText("引导")).toBeNull();
  expect(
    screen.getByRole("button", { name: "删除排队消息：Original message" }),
  ).toBeTruthy();
  expect(
    screen.queryByRole("button", { name: "编辑排队消息：Original message" }),
  ).toBeNull();
});

it("sends without interrupt by default and requests interrupt only from the explicit menu action", async () => {
  render(<MessageQueue {...props} onEdit={vi.fn()} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "发送排队消息：Original message",
    }),
  );
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith("ssh", {
      method: "dispatch_queued_message",
      interrupt: false,
      session_id: "s",
      request_id: "q",
      revision: 3,
      provider: null,
    }),
  );
  const menu = screen.getByRole("button", {
    name: "排队消息更多操作：Original message",
  });
  await waitFor(() => expect((menu as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(menu);
  fireEvent.click(screen.getByRole("menuitem", { name: "停止当前并发送" }));
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith("ssh", {
      method: "dispatch_queued_message",
      interrupt: true,
      session_id: "s",
      request_id: "q",
      revision: 3,
      provider: null,
    }),
  );
});
it("shows pending delivery across phase changes, prevents duplicate clicks, and reports rejection beside the queue", async () => {
  let fail!: (error: Error) => void;
  mocks.request.mockImplementation(async (_, request) =>
    request.method === "dispatch_queued_message"
      ? new Promise((_, reject) => {
          fail = reject;
        })
      : {
          kind: "message_queue",
          entries: [entry],
          paused: false,
          reason: null,
        },
  );
  const view = render(<MessageQueue {...props} />);
  const send = await screen.findByRole("button", {
    name: "发送排队消息：Original message",
  });
  fireEvent.click(send);
  expect(screen.getByText("正在交给 Agent…")).toBeTruthy();
  expect(send.getAttribute("aria-busy")).toBe("true");
  expect((send as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(send);
  view.rerender(<MessageQueue {...props} revision="thinking" />);
  expect(screen.getByText("正在交给 Agent…")).toBeTruthy();
  await act(async () => fail(new Error("Traex 正在准备，消息保留在队列")));
  expect(screen.getByRole("alert").textContent).toContain("未发送");
  expect(screen.getByRole("alert").textContent).toContain("消息保留在队列");
  expect((send as HTMLButtonElement).disabled).toBe(false);
  expect(
    mocks.request.mock.calls.filter(
      ([, r]) => r.method === "dispatch_queued_message",
    ),
  ).toHaveLength(1);
});
it("does not carry a late dispatch failure into another conversation", async () => {
  let fail!: (error: Error) => void;
  mocks.request.mockImplementation(async (_, request) =>
    request.method === "dispatch_queued_message"
      ? new Promise((_, reject) => {
          fail = reject;
        })
      : {
          kind: "message_queue",
          entries: [entry],
          paused: false,
          reason: null,
        },
  );
  const view = render(<MessageQueue {...props} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "发送排队消息：Original message",
    }),
  );
  view.rerender(<MessageQueue {...props} sessionId="other" />);
  await act(async () => fail(new Error("old dispatch failure")));
  expect(screen.queryByText(/old dispatch failure|正在交给 Agent/)).toBeNull();
});
it("clears the handoff confirmation when native rejection returns a new queue revision", async () => {
  let rejected = false;
  mocks.request.mockImplementation(async (_, request) => {
    if (request.method === "dispatch_queued_message") {
      rejected = true;
      return {
        kind: "message_queue",
        entries: [],
        paused: false,
        reason: null,
      };
    }
    return {
      kind: "message_queue",
      entries: [{ ...entry, revision: rejected ? 4 : 3 }],
      paused: rejected,
      reason: rejected ? "原生发送被拒绝，已退回队列" : null,
    };
  });
  render(<MessageQueue {...props} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "发送排队消息：Original message",
    }),
  );
  await screen.findByText("原生发送被拒绝，已退回队列");
  await waitFor(() =>
    expect(
      (
        screen.getByRole("button", {
          name: "发送排队消息：Original message",
        }) as HTMLButtonElement
      ).disabled,
    ).toBe(false),
  );
  expect(screen.queryByText("已交给 Agent，等待处理")).toBeNull();
});
it("navigates the extra actions with arrow keys and restores the menu trigger on Escape", async () => {
  render(<MessageQueue {...props} onEdit={vi.fn()} />);
  const trigger = await screen.findByRole("button", {
    name: "排队消息更多操作：Original message",
  });
  fireEvent.click(trigger);
  expect(document.activeElement).toBe(
    screen.getByRole("menuitem", { name: "编辑消息" }),
  );
  fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
  expect(document.activeElement).toBe(
    screen.getByRole("menuitem", { name: "停止当前并发送" }),
  );
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  expect(screen.queryByRole("menu")).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

it("recovers an ambiguous take after reconnect without replaying any prompt", async () => {
  const onEdit = vi.fn();
  let reject!: (cause: Error) => void;
  mocks.request.mockImplementation(async (_, command) =>
    command.method === "take_queued_message"
      ? new Promise((_, fail) => {
          reject = fail;
        })
      : {
          kind: "message_queue",
          entries: [entry],
          paused: false,
          reason: null,
        },
  );
  const view = render(<MessageQueue {...props} onEdit={onEdit} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "排队消息更多操作：Original message",
    }),
  );
  fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
  view.rerender(<MessageQueue {...props} onEdit={onEdit} connected={false} />);
  await act(async () => reject(new Error("HOST_CONNECTION_LOST")));
  mocks.request.mockImplementation(async (_, command) =>
    command.method === "take_queued_message"
      ? { kind: "queued_message_taken", entry }
      : { kind: "message_queue", entries: [], paused: false, reason: null },
  );
  view.rerender(<MessageQueue {...props} onEdit={onEdit} />);
  fireEvent.click(await screen.findByRole("button", { name: /状态提示/ }));
  fireEvent.click(await screen.findByRole("button", { name: "恢复编辑内容" }));
  await waitFor(() => expect(onEdit).toHaveBeenCalledWith(entry));
  expect(
    mocks.request.mock.calls.every(
      ([, r]) => !["send", "send_queued"].includes(r.method),
    ),
  ).toBe(true);
});
it("restores a confirmed late take to its captured session after the queue unmounts", async () => {
  const onEdit = vi.fn();
  let finish!: (value: unknown) => void;
  mocks.request.mockImplementation(async (_, command) =>
    command.method === "take_queued_message"
      ? new Promise((resolve) => {
          finish = resolve;
        })
      : {
          kind: "message_queue",
          entries: [entry],
          paused: false,
          reason: null,
        },
  );
  const view = render(<MessageQueue {...props} onEdit={onEdit} />);
  fireEvent.click(
    await screen.findByRole("button", {
      name: "排队消息更多操作：Original message",
    }),
  );
  fireEvent.click(screen.getByRole("menuitem", { name: "编辑消息" }));
  view.unmount();
  await act(async () => finish({ kind: "queued_message_taken", entry }));
  expect(onEdit).toHaveBeenCalledWith(entry);
});

it("rebases a drag onto the latest queue when the original head starts executing", async () => {
  let entries = multiple();
  mocks.request.mockImplementation(async () => ({
    kind: "message_queue",
    entries,
    paused: false,
    reason: null,
  }));
  const view = render(<MessageQueue {...props} />);
  const grip = await screen.findByRole("button", {
    name: "排序排队消息：Third",
  });
  const rows = screen.getAllByRole("listitem");
  vi.spyOn(screen.getByRole("list"), "getBoundingClientRect").mockReturnValue({
    left: 0,
    right: 300,
    top: 0,
    bottom: 120,
  } as DOMRect);
  rows.forEach((row, index) =>
    vi.spyOn(row, "getBoundingClientRect").mockReturnValue({
      top: index * 40,
      bottom: (index + 1) * 40,
      height: 40,
    } as DOMRect),
  );
  fireEvent.pointerDown(grip, { button: 0, clientX: 10, clientY: 100 });
  fireEvent.pointerMove(grip, { clientX: 10, clientY: 45 });
  entries = entries.slice(1);
  view.rerender(<MessageQueue {...props} revision="head-dispatched" />);
  await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(2));
  fireEvent.pointerUp(grip);
  await waitFor(() =>
    expect(mocks.request).toHaveBeenCalledWith("ssh", {
      method: "reorder_message_queue",
      session_id: "s",
      expected: ["b", "c"],
      order: ["c", "b"],
    }),
  );
});
it("closes the portal on Tab without leaving focus on a removed menu item", async () => {
  render(<MessageQueue {...props} onEdit={vi.fn()} />);
  const trigger = await screen.findByRole("button", {
    name: "排队消息更多操作：Original message",
  });
  fireEvent.click(trigger);
  expect(document.activeElement).toBe(
    screen.getByRole("menuitem", { name: "编辑消息" }),
  );
  fireEvent.keyDown(document, { key: "Tab" });
  expect(screen.queryByRole("menu")).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

it("collapses and expands multi-item queues while previewing the next queued prompt", async () => {
  mocks.request.mockResolvedValue({
    kind: "message_queue",
    entries: multiple(),
    paused: false,
    reason: null,
  });
  render(<MessageQueue {...props} />);
  await screen.findByText("待发送 · 3");
  const collapse = screen.getByRole("button", { name: "收起待发送队列" });
  fireEvent.click(collapse);
  expect(screen.queryByRole("list")).toBeNull();
  expect(screen.getByText("Original message")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "展开待发送队列" }));
  expect(screen.getAllByRole("listitem")).toHaveLength(3);
});

it("keeps stop-and-send compact on one row without a synthetic paused header", async () => {
  let finish!: (response: unknown) => void;
  let sending = false;
  mocks.request.mockImplementation(async (_, command) => {
    if (command.method === "dispatch_queued_message") {
      sending = true;
      return new Promise((resolve) => {
        finish = resolve;
      });
    }
    return {
      kind: "message_queue",
      entries: [entry],
      // Even if an older server reports the legacy transient sending pause,
      // the queue must not pop open a paused header or disabled resume button.
      paused: sending,
      reason: sending ? "正在发送消息" : null,
    };
  });
  const view = render(<MessageQueue {...props} onEdit={vi.fn()} />);
  const trigger = await screen.findByRole("button", {
    name: "排队消息更多操作：Original message",
  });
  fireEvent.click(trigger);
  fireEvent.click(screen.getByRole("menuitem", { name: "停止当前并发送" }));
  // Force a poll while dispatch is still pending to simulate a live refresh.
  view.rerender(<MessageQueue {...props} onEdit={vi.fn()} revision="1" />);
  await waitFor(() =>
    expect(screen.getByText("正在停止当前任务并发送…")).toBeTruthy(),
  );
  const region = screen.getByRole("region", { name: "待发送消息" });
  expect(region.querySelector(".message-queue-heading")).toBeNull();
  expect(screen.queryByRole("button", { name: "继续排队" })).toBeNull();
  expect(screen.queryByText("正在发送消息")).toBeNull();
  expect(region.querySelector(".message-queue-feedback")).toBeNull();
  const row = within(region).getByRole("listitem");
  expect(within(row).getByText("正在停止当前任务并发送…")).toBeTruthy();
  await act(async () =>
    finish({ kind: "message_queue", entries: [], paused: false, reason: null }),
  );
});

it("never claims an ambiguous dispatch timeout was unsent and clears once conversation confirms delivery", async () => {
  let rejectDispatch!: (cause: Error) => void;
  let entries: QueuedMessage[] = [entry];
  mocks.request.mockImplementation(async (_, command) => {
    if (command.method === "dispatch_queued_message") {
      return new Promise((_, reject) => {
        rejectDispatch = reject;
      });
    }
    return {
      kind: "message_queue",
      entries,
      paused: false,
      reason: null,
    };
  });
  const view = render(
    <MessageQueue {...props} onEdit={vi.fn()} dispatchedReceipts={new Map()} />,
  );
  const trigger = await screen.findByRole("button", {
    name: "排队消息更多操作：Original message",
  });
  fireEvent.click(trigger);
  fireEvent.click(screen.getByRole("menuitem", { name: "停止当前并发送" }));
  entries = [];
  await act(async () =>
    rejectDispatch(new Error("队列操作结果待确认，请刷新后核对")),
  );
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("队列操作结果待确认，请刷新后核对");
  expect(alert.textContent).not.toContain("未发送");

  // Once the conversation timeline contains a newer User event for this
  // request_id, both the stale alert and status issue must clear.
  view.rerender(
    <MessageQueue
      {...props}
      onEdit={vi.fn()}
      dispatchedReceipts={new Map([["q", { userSeq: 20 }]])}
    />,
  );
  await waitFor(() =>
    expect(screen.queryByRole("region", { name: "待发送消息" })).toBeNull(),
  );
  fireEvent.click(await screen.findByRole("button", { name: "状态提示" }));
  expect(screen.queryByText(/队列操作结果待确认/)).toBeNull();
});

it.each([false, true])(
  "does not clear a retry timeout alert using a stale receipt from an earlier rejected attempt (interrupt=%s)",
  async (interrupt) => {
    let rejectDispatch!: (cause: Error) => void;
    let entries: QueuedMessage[] = [{ ...entry, revision: 4 }];
    mocks.request.mockImplementation(async (_, command) => {
      if (command.method === "dispatch_queued_message") {
        return new Promise((_, reject) => {
          rejectDispatch = reject;
        });
      }
      return {
        kind: "message_queue",
        entries,
        paused: true,
        reason: "消息未被 Agent 接收，已退回队列：steering rejected",
      };
    });
    const staleReceipts = new Map([["q", { forwardedSeq: 10 }]]);
    const view = render(
      <MessageQueue
        {...props}
        onEdit={vi.fn()}
        dispatchedReceipts={staleReceipts}
      />,
    );
    if (interrupt) {
      fireEvent.click(
        await screen.findByRole("button", {
          name: "排队消息更多操作：Original message",
        }),
      );
      fireEvent.click(screen.getByRole("menuitem", { name: "停止当前并发送" }));
    } else {
      fireEvent.click(
        await screen.findByRole("button", {
          name: "发送排队消息：Original message",
        }),
      );
    }
    await act(async () =>
      rejectDispatch(new Error("队列操作结果待确认，请刷新后核对")),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("队列操作结果待确认，请刷新后核对");
    expect(screen.getByText("Original message")).toBeTruthy();

    if (interrupt) {
      // Even a late queued_message_sent cannot clear a stop-and-send timeout.
      view.rerender(
        <MessageQueue
          {...props}
          onEdit={vi.fn()}
          dispatchedReceipts={new Map([["q", { forwardedSeq: 12 }]])}
        />,
      );
      expect(screen.getByRole("alert").textContent).toContain(
        "队列操作结果待确认，请刷新后核对",
      );
    }

    // Only a strictly newer matching receipt clears the timeout alert.
    entries = [];
    view.rerender(
      <MessageQueue
        {...props}
        onEdit={vi.fn()}
        dispatchedReceipts={
          new Map([
            [
              "q",
              interrupt
                ? { forwardedSeq: 10, userSeq: 15 }
                : { forwardedSeq: 15 },
            ],
          ])
        }
      />,
    );
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    fireEvent.click(await screen.findByRole("button", { name: "状态提示" }));
    expect(screen.queryByText(/队列操作结果待确认/)).toBeNull();
  },
);

it.each([
  { label: "with session latestEventSeq", latestEventSeq: 50 },
  { label: "without latestEventSeq", latestEventSeq: undefined },
])(
  "does not clear a retry timeout alert when earlier history backfills a stale receipt ($label)",
  async ({ latestEventSeq }) => {
    let rejectDispatch!: (cause: Error) => void;
    let entries: QueuedMessage[] = [{ ...entry, revision: 4 }];
    mocks.request.mockImplementation(async (_, command) => {
      if (command.method === "dispatch_queued_message") {
        return new Promise((_, reject) => {
          rejectDispatch = reject;
        });
      }
      return {
        kind: "message_queue",
        entries,
        paused: true,
        reason: "消息未被 Agent 接收，已退回队列：steering rejected",
      };
    });
    const view = render(
      <MessageQueue
        {...props}
        onEdit={vi.fn()}
        dispatchedReceipts={new Map()}
        latestEventSeq={latestEventSeq}
      />,
    );
    fireEvent.click(
      await screen.findByRole("button", {
        name: "发送排队消息：Original message",
      }),
    );
    await act(async () =>
      rejectDispatch(new Error("队列操作结果待确认，请刷新后核对")),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("队列操作结果待确认，请刷新后核对");

    const pollsBeforeBackfill = mocks.request.mock.calls.filter(
      ([, cmd]) => cmd.method === "message_queue",
    ).length;

    // Backfill an older history page containing seq=10 from an earlier attempt
    // while revision=4 is still pending in the queue.
    view.rerender(
      <MessageQueue
        {...props}
        onEdit={vi.fn()}
        dispatchedReceipts={new Map([["q", { forwardedSeq: 10 }]])}
        latestEventSeq={latestEventSeq}
      />,
    );
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByRole("alert").textContent).toContain(
      "队列操作结果待确认，请刷新后核对",
    );
    expect(screen.getByText("Original message")).toBeTruthy();
    const pollsAfterBackfill = mocks.request.mock.calls.filter(
      ([, cmd]) => cmd.method === "message_queue",
    ).length;
    if (latestEventSeq !== undefined) {
      // Session watermark rejects seq=10 immediately without extra polling.
      expect(pollsAfterBackfill).toBe(pollsBeforeBackfill);
      // Even if the entry leaves the queue later, seq=10 still cannot match >50.
      entries = [];
      view.rerender(
        <MessageQueue
          {...props}
          onEdit={vi.fn()}
          revision="later-poll"
          dispatchedReceipts={new Map([["q", { forwardedSeq: 10 }]])}
          latestEventSeq={latestEventSeq}
        />,
      );
      await waitFor(() =>
        expect(screen.queryByText("Original message")).toBeNull(),
      );
      expect(screen.getByRole("alert").textContent).toContain(
        "队列操作结果待确认，请刷新后核对",
      );
    } else {
      // Without a session watermark, verify queue state once without looping.
      expect(pollsAfterBackfill).toBeLessThanOrEqual(pollsBeforeBackfill + 1);
    }

    // Status popover still reports the timeout issue.
    const statusButton = screen.getByRole("button", { name: "状态提示（1）" });
    fireEvent.click(statusButton);
    expect(screen.getAllByText(/队列操作结果待确认/).length).toBeGreaterThan(1);
    fireEvent.click(statusButton);

    // A genuinely newer receipt after the queue leaves revision=4 clears both.
    const confirmedSeq = (latestEventSeq ?? 10) + 5;
    entries = [{ ...entry, revision: 5 }];
    view.rerender(
      <MessageQueue
        {...props}
        onEdit={vi.fn()}
        dispatchedReceipts={new Map([["q", { forwardedSeq: confirmedSeq }]])}
        latestEventSeq={latestEventSeq !== undefined ? confirmedSeq : undefined}
      />,
    );
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    fireEvent.click(await screen.findByRole("button", { name: "状态提示" }));
    expect(screen.queryByText(/队列操作结果待确认/)).toBeNull();
  },
);
