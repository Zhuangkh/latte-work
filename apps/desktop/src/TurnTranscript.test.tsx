// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Event, EventKind, Status } from "./protocol";
import {
  TurnTranscript,
  turnTranscript,
  formatCompactDuration,
  formatElapsed,
} from "./TurnTranscript";
import { MessageContent } from "./MessageContent";
import { buildSessionPathIndex } from "./sessionPathResolver";
import { UserMessage } from "./UserMessage";
import { copyText } from "./clipboard";
vi.mock("./clipboard", () => ({
  copyText: vi.fn().mockResolvedValue(undefined),
}));
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});
const user = (text: string): EventKind => ({
  kind: "user",
  text,
  request_id: text,
});
const text = (text: string): EventKind => ({ kind: "text", text });
const state = (status: Status): EventKind => ({
  kind: "state",
  status,
  message: null,
});
const tool: EventKind = { kind: "tool", id: "t", name: "Read", input: {} };
const result: EventKind = {
  kind: "tool_result",
  id: "t",
  content: "ok",
  is_error: false,
};
const events = (...values: EventKind[]): Event[] =>
  values.map((event, seq) => ({ seq, session_id: "s", at: seq, event }));
it("labels and preserves unphased earlier reports in one expandable process", () => {
  const rows = events(
    user("review"),
    tool,
    result,
    text("完整评审报告：发现与依据"),
    { ...tool, id: "memory", name: "Write" },
    { ...result, id: "memory" },
    text("评审已完成，记忆已同步"),
    state("completed"),
  );
  const content = (rows: Event[]) => (
    <TurnTranscript events={rows}>
      {(item) => (
        <p>
          {item.type === "assistant"
            ? item.text
            : item.type === "tool"
              ? item.name
              : "record"}
        </p>
      )}
    </TurnTranscript>
  );
  const view = render(content(rows));
  const receipt = screen.getByText("评审已完成，记忆已同步");
  expect(screen.queryByText("完整评审报告：发现与依据")).toBeNull();
  expect(screen.queryByText(/段较早回复/)).toBeNull();
  const parts = view.container.querySelectorAll("details");
  expect(parts).toHaveLength(1);
  expect(
    parts[0].compareDocumentPosition(receipt) &
      Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  parts[0].open = true;
  fireEvent(parts[0], new window.Event("toggle"));
  const report = screen.getByText("完整评审报告：发现与依据");
  expect(report.closest("details")).toBe(parts[0]);
  expect(parts[0].textContent).toContain("Read完整评审报告：发现与依据Write");
  const extra = events(
    { ...tool, id: "late", name: "Read" },
    { ...result, id: "late" },
    text("补充验证完成"),
    state("completed"),
  ).map((event, i) => ({ ...event, seq: rows.length + i }));
  view.rerender(content([...rows, ...extra]));
  expect(screen.getByText("完整评审报告：发现与依据")).toBe(report);
  expect(parts[0].isConnected && parts[0].open).toBe(true);
  expect(view.container.querySelectorAll("details")).toHaveLength(1);
  expect(screen.queryByText(/段较早回复/)).toBeNull();
  expect(screen.getByText("补充验证完成").closest("details")).toBeNull();
});
it("keeps and copies the complete terminal reply across metadata instead of only its last paragraph", async () => {
  const rows = events(
    user("review"),
    text("我会开始检查"),
    tool,
    result,
    text("完整报告与发现"),
    { kind: "notice", text: "后台记录已更新" },
    text("交付补充说明"),
    state("completed"),
  );
  const turn = turnTranscript(rows)[0];
  expect(turn.finalText).toBe("完整报告与发现\n\n交付补充说明");
  expect(turn.processCount).toBe(1);
  render(
    <TurnTranscript events={rows}>
      {(item) => <p>{item.type === "assistant" ? item.text : "记录"}</p>}
    </TurnTranscript>,
  );
  expect(screen.queryByText("我会开始检查")).toBeNull();
  expect(screen.getByText("完整报告与发现").closest("details")).toBeNull();
  expect(screen.getByText("交付补充说明").closest("details")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "复制回复" }));
  await screen.findByRole("button", { name: "已复制" });
  expect(copyText).toHaveBeenCalledWith("完整报告与发现\n\n交付补充说明");
});
it("keeps completed replies visible across autonomous follow-up runs instead of folding them into tools", () => {
  const rows: Event[] = [
    { seq: 0, session_id: "s", at: 1_000, event: user("review") },
    { seq: 1, session_id: "s", at: 2_000, event: text("准备分派检查") },
    { seq: 2, session_id: "s", at: 3_000, event: tool },
    { seq: 3, session_id: "s", at: 4_000, event: result },
    { seq: 4, session_id: "s", at: 5_000, event: text("首轮完整结论") },
    { seq: 5, session_id: "s", at: 6_000, event: state("completed") },
    { seq: 6, session_id: "s", at: 600_000, event: state("running") },
    { seq: 7, session_id: "s", at: 601_000, event: { ...tool, id: "next" } },
    { seq: 8, session_id: "s", at: 602_000, event: { ...result, id: "next" } },
    { seq: 9, session_id: "s", at: 605_000, event: text("定时任务进度汇报") },
    { seq: 10, session_id: "s", at: 610_000, event: state("completed") },
    { seq: 11, session_id: "s", at: 900_000, event: state("running") },
    { seq: 12, session_id: "s", at: 901_000, event: { ...tool, id: "bg" } },
    { seq: 13, session_id: "s", at: 902_000, event: { ...result, id: "bg" } },
    { seq: 14, session_id: "s", at: 905_000, event: text("后台实验结果") },
    { seq: 15, session_id: "s", at: 906_000, event: state("completed") },
  ];
  const turns = turnTranscript(rows);
  expect(turns).toHaveLength(3);
  expect(turns.map((turn) => turn.key)).toEqual(
    buildSessionPathIndex(rows, "/repo").turnOrder,
  );
  expect(turns[0].finalText).toBe("首轮完整结论");
  expect(turns[0].durationCompact).toBe("5s");
  expect(turns[1].user).toBeUndefined();
  expect(turns[1].finalText).toBe("定时任务进度汇报");
  expect(turns[1].durationCompact).toBe("10s");
  expect(turns[2].user).toBeUndefined();
  expect(turns[2].finalText).toBe("后台实验结果");
  expect(turns[2].durationCompact).toBe("6s");

  const view = render(
    <TurnTranscript events={rows}>
      {(item) => <p>{item.type === "assistant" ? item.text : "工具记录"}</p>}
    </TurnTranscript>,
  );
  const details = view.container.querySelectorAll("details");
  expect(details).toHaveLength(3);
  expect([...details].every((d) => !d.open)).toBe(true);
  expect(screen.queryByText("准备分派检查")).toBeNull();
  expect(screen.getByText("首轮完整结论").closest("details")).toBeNull();
  expect(screen.getByText("定时任务进度汇报").closest("details")).toBeNull();
  expect(screen.getByText("后台实验结果").closest("details")).toBeNull();
  details[0].open = true;
  fireEvent(details[0], new window.Event("toggle"));
  expect(screen.getByText("准备分派检查").closest("details")).toBe(details[0]);
});
it("preserves an earlier turn's expansion and reply while a later autonomous run executes and completes", () => {
  const initial = events(
    user("q"),
    text("progress"),
    tool,
    result,
    text("done"),
    state("completed"),
  );
  const content = (rows: Event[]) => (
    <TurnTranscript events={rows}>
      {(item) => <p>{item.type === "assistant" ? item.text : "record"}</p>}
    </TurnTranscript>
  );
  const view = render(content(initial));
  const first = view.container.querySelector("details")!;
  first.open = true;
  fireEvent(first, new window.Event("toggle"));
  const extra = events(
    state("running"),
    { ...tool, id: "next" },
    { ...result, id: "next" },
    text("new final"),
  ).map((event, i) => ({ ...event, seq: initial.length + i }));
  view.rerender(content([...initial, ...extra]));
  expect(view.container.querySelectorAll("details")).toHaveLength(1);
  expect(first.isConnected && first.open).toBe(true);
  expect(screen.getByText("progress").closest("details")).toBe(first);
  expect(screen.getByText("done").closest("details")).toBeNull();
  expect(screen.getByText("new final").closest("details")).toBeNull();
  view.rerender(
    content([
      ...initial,
      ...extra,
      { ...initial.at(-1)!, seq: initial.length + extra.length },
    ]),
  );
  const parts = view.container.querySelectorAll("details");
  expect(parts).toHaveLength(2);
  expect(parts[0]).toBe(first);
  expect(parts[0].open).toBe(true);
  expect(parts[1].open).toBe(false);
  expect(screen.getByText("done").closest("details")).toBeNull();
  expect(screen.getByText("new final").closest("details")).toBeNull();
});
it("preserves a stopped turn when an autonomous run starts afterward and invalidates cache on history prepend", () => {
  const autonomousRun = events(
    state("running"),
    { ...tool, id: "cron" },
    { ...result, id: "cron" },
    text("cron update"),
    state("completed"),
  ).map((event, i) => ({ ...event, seq: 10 + i, at: 10_000 + i * 1_000 }));
  const laterTurn = events(
    user("later"),
    text("later reply"),
    state("completed"),
  ).map((event, i) => ({ ...event, seq: 20 + i, at: 20_000 + i * 1_000 }));
  // Leading page without a preceding settled turn does not fold (partial-page guard).
  // Including `laterTurn` makes `autonomousRun` historical so `settledTurnCache` stores `autonomous: false`.
  const initialTurns = turnTranscript([...autonomousRun, ...laterTurn]);
  expect(initialTurns).toHaveLength(2);
  expect(initialTurns[0].process).toEqual([]);

  const earlierStopped = events(
    user("stop me"),
    text("partial answer"),
    state("stopped"),
  );
  const turns = turnTranscript([
    ...earlierStopped,
    ...autonomousRun,
    ...laterTurn,
  ]);
  expect(turns).toHaveLength(3);
  expect(turns[0].stopped).toBe(true);
  expect(turns[0].visible).toContainEqual(
    expect.objectContaining({ type: "assistant", text: "partial answer" }),
  );
  expect(turns[1].user).toBeUndefined();
  expect(turns[1].finalText).toBe("cron update");
  expect(turns[1].process).toMatchObject([{ type: "tool", id: "cron" }]);
  expect(turns[2].finalText).toBe("later reply");
});
it.each(["running", "completed", "failed", "stopped"] as Status[])(
  "keeps confirmed Skill loads visible outside folded process in %s turns",
  (status) => {
    const notice: EventKind = {
      kind: "notice",
      text: "已加载 Skill：tech-article-writer",
    };
    const rows = events(
      user("/tech-article-writer 润色"),
      notice,
      tool,
      result,
      text("final"),
      state(status),
    );
    const turn = turnTranscript(rows)[0];
    expect(turn.visible).toContainEqual(
      expect.objectContaining({ value: notice }),
    );
    expect(turn.process).not.toContainEqual(
      expect.objectContaining({ value: notice }),
    );
    render(
      <TurnTranscript events={rows}>
        {(item) => (
          <p>
            {item.type === "event" && item.value.kind === "notice"
              ? item.value.text
              : item.type === "assistant"
                ? item.text
                : "record"}
          </p>
        )}
      </TurnTranscript>,
    );
    const label = screen.getByText(notice.text);
    expect(label.closest("details")).toBeNull();
    expect(screen.getAllByText(notice.text)).toHaveLength(1);
  },
);
it("keeps unrelated notices in the normal completed-turn process", () => {
  const notice: EventKind = { kind: "notice", text: "普通提示" };
  const turn = turnTranscript(
    events(user("q"), notice, text("final"), state("completed")),
  )[0];
  expect(turn.process).toContainEqual(
    expect.objectContaining({ value: notice }),
  );
  expect(turn.visible).not.toContainEqual(
    expect.objectContaining({ value: notice }),
  );
});
it("keeps sent queue bubbles visible after completion and deduplicates execution across groups", () => {
  const rows = events(
    user("original"),
    tool,
    { kind: "queued_message_sent", request_id: "queued", text: "follow up" },
    result,
    text("original final"),
    state("completed"),
    { kind: "user", request_id: "queued", text: "follow up" },
    text("follow up final"),
    state("completed"),
  );
  const view = render(
    <TurnTranscript events={rows}>
      {(item) =>
        item.type === "user" ? (
          <UserMessage text={item.text} at={item.at} />
        ) : item.type === "assistant" ? (
          <p>{item.text}</p>
        ) : (
          <p>tool</p>
        )
      }
    </TurnTranscript>,
  );
  const bubble = screen.getByText("follow up");
  expect(bubble.className).toBe("user-message");
  expect(bubble.closest("details")).toBeNull();
  expect(screen.getAllByText("follow up")).toHaveLength(1);
  expect(screen.getByText("follow up final")).toBeTruthy();
  expect(turnTranscript(rows)[0].process).toMatchObject([{ type: "tool" }]);
  expect(turnTranscript(rows)[1].user).toMatchObject({ hidden: true });
  view.rerender(
    <TurnTranscript events={rows.slice(2)}>
      {(item) =>
        item.type === "user" ? (
          <UserMessage text={item.text} at={item.at} />
        ) : (
          <p>record</p>
        )
      }
    </TurnTranscript>,
  );
  expect(screen.getAllByText("follow up")).toHaveLength(1);
  expect(turnTranscript(rows.slice(2))[0].user).toBeUndefined();
});
it("folds process on both sides of a handoff independently while keeping the bubble and final reply outside", () => {
  const rows = events(
    user("original"),
    text("before handoff"),
    tool,
    { kind: "queued_message_sent", request_id: "extra", text: "忽略 GLM" },
    result,
    text("after handoff"),
    { ...tool, id: "second" },
    { ...result, id: "second" },
    text("final answer"),
    state("completed"),
  );
  const content = (rows: Event[]) => (
    <TurnTranscript events={rows}>
      {(item) =>
        item.type === "user" ? (
          <UserMessage text={item.text} at={item.at} />
        ) : (
          <p>{item.type === "assistant" ? item.text : "tool"}</p>
        )
      }
    </TurnTranscript>
  );
  const view = render(content(rows));
  const parts = view.container.querySelectorAll<HTMLDetailsElement>("details");
  expect(parts).toHaveLength(2);
  expect([...parts].every((part) => !part.open)).toBe(true);
  const bubble = screen.getByText("忽略 GLM");
  const final = screen.getByText("final answer");
  expect(bubble.closest("details")).toBeNull();
  expect(final.closest("details")).toBeNull();
  expect(
    parts[0].compareDocumentPosition(bubble) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(
    bubble.compareDocumentPosition(parts[1]) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(
    parts[1].compareDocumentPosition(final) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(screen.getAllByRole("button", { name: "复制回复" })).toHaveLength(1);
  parts[0].open = true;
  fireEvent(parts[0], new window.Event("toggle"));
  expect(screen.getByText("before handoff").closest("details")).toBe(parts[0]);
  expect(screen.queryByText("after handoff")).toBeNull();
  const firstTool = turnTranscript(rows)[0].process.find(
    (item) => item.type === "tool",
  );
  expect(firstTool).toMatchObject({ status: "completed", output: "ok" });
  view.rerender(content([...rows]));
  expect(parts[0].open).toBe(true);
  expect(parts[1].open).toBe(false);
  parts[1].open = true;
  fireEvent(parts[1], new window.Event("toggle"));
  expect(screen.getByText("after handoff").closest("details")).toBe(parts[1]);
  expect(screen.getAllByText("忽略 GLM")).toHaveLength(1);
  view.rerender(
    content([...rows, { ...rows.at(-1)!, seq: rows.length, at: rows.length }]),
  );
  expect(
    [...view.container.querySelectorAll("details")].every((part) => part.open),
  ).toBe(true);
  expect(screen.getByText("final answer").closest("details")).toBeNull();
});
it("preserves repeated and consecutive handoffs without empty process sections", () => {
  const rows = events(
    user("q"),
    text("progress one"),
    { kind: "queued_message_sent", request_id: "a", text: "same" },
    { kind: "queued_message_sent", request_id: "b", text: "same" },
    text("progress two"),
    tool,
    result,
    { kind: "queued_message_sent", request_id: "c", text: "last" },
    text("final"),
    state("completed"),
  );
  const turn = turnTranscript(rows)[0];
  expect(turn.processCount).toBe(2);
  expect(turn.segments.map((part) => part.process)).toEqual([
    true,
    false,
    true,
    false,
  ]);
  expect(turn.segments.every((part) => part.items.length)).toBe(true);
  expect(
    turn.visible
      .filter((item) => item.type === "user")
      .map((item) => item.text),
  ).toEqual(["same", "same", "last"]);
  expect(turn.finalKey).toBe(rows[8].seq);
  expect(turnTranscript(rows.slice(1))[0].process).toEqual([]);
});
it.each(["running", "waiting", "failed", "unknown"] as Status[])(
  "retains the full handoff process in %s turns",
  (status) => {
    const turn = turnTranscript(
      events(
        user("q"),
        text("before"),
        tool,
        { kind: "queued_message_sent", request_id: "extra", text: "extra" },
        result,
        text("after"),
        state(status),
      ),
    )[0];
    expect(turn.processCount).toBe(0);
    expect(
      turn.visible
        .filter((item) => item.type === "assistant")
        .map((item) => item.text),
    ).toEqual(["before", "after"]);
    expect(turn.visible).toContainEqual(
      expect.objectContaining({ type: "user", handoff: true }),
    );
  },
);
it("does not promote pre-handoff text to a final answer without a later reply", () => {
  const turn = turnTranscript(
    events(
      user("q"),
      text("previous answer"),
      { kind: "queued_message_sent", request_id: "extra", text: "extra" },
      state("completed"),
    ),
  )[0];
  expect(turn.finalKey).toBeUndefined();
  expect(turn.processCount).toBe(0);
});
it("folds commentary and tools together on completion while retaining the final reply", () => {
  const rows = events(
    user("first"),
    text("progress"),
    tool,
    result,
    text("final"),
    state("completed"),
    user("second"),
    text("still working"),
    state("running"),
  );
  const turns = turnTranscript(rows);
  expect(turns).toHaveLength(2);
  expect(turns[0].process.map((i) => i.type)).toEqual(["assistant", "tool"]);
  expect(turns[0].visible).toEqual([
    expect.objectContaining({ text: "final" }),
  ]);
  expect(turns[1].process).toEqual([]);
  render(
    <TurnTranscript events={rows}>
      {(item) => (
        <p key={item.key}>
          {item.type === "assistant" || item.type === "user"
            ? item.text
            : "tool"}
        </p>
      )}
    </TurnTranscript>,
  );
  const details = screen.getByText("探索 1 处").closest("details")!;
  expect(details.open).toBe(false);
  expect(screen.queryByText("progress")).toBeNull();
  expect(details.contains(screen.getByText("final"))).toBe(false);
  details.open = true;
  fireEvent(details, new window.Event("toggle"));
  expect(details.open).toBe(true);
  expect(details.contains(screen.getByText("progress"))).toBe(true);
  expect(details.contains(screen.getByText("tool"))).toBe(true);
});
it.each(["running", "waiting", "failed", "unknown"] as Status[])(
  "does not collapse %s turns",
  (status) => {
    expect(
      turnTranscript(
        events(user("q"), text("progress"), tool, text("reply"), state(status)),
      )[0].process,
    ).toEqual([]);
  },
);
it("moves streamed commentary into one collapsed process only after completion", () => {
  const rows = events(user("q"), text("progress"), tool, result, text("final"));
  const content = (rows: Event[]) => (
    <TurnTranscript events={rows}>
      {(item) => (
        <p key={item.key}>{item.type === "assistant" ? item.text : "record"}</p>
      )}
    </TurnTranscript>
  );
  const view = render(content(rows));
  expect(screen.getByText("progress")).toBeTruthy();
  view.rerender(
    content([
      ...rows,
      ...events(state("completed")).map((e) => ({ ...e, seq: rows.length })),
    ]),
  );
  expect(screen.queryByText("progress")).toBeNull();
  expect(screen.getByText("final").closest("details")).toBeNull();
  expect(screen.getByText("探索 1 处").closest("details")!.open).toBe(false);
});
it.each(["completion", "session"])(
  "preserves expansion across a %s refresh and scopes it to the conversation",
  (change) => {
    const rows = events(
      user("q"),
      text("progress"),
      tool,
      result,
      text("final"),
      state("completed"),
    );
    const content = (rows: Event[]) => (
      <TurnTranscript events={rows}>
        {(item) => (
          <p key={item.key}>
            {item.type === "assistant" ? item.text : "record"}
          </p>
        )}
      </TurnTranscript>
    );
    const view = render(content(rows));
    const details = screen.getByText("探索 1 处").closest("details")!;
    details.open = true;
    fireEvent(details, new window.Event("toggle"));
    view.rerender(content([...rows]));
    expect(screen.getByText("progress")).toBeTruthy();
    expect(details.open).toBe(true);
    const next =
      change === "session"
        ? rows.map((e) => ({ ...e, session_id: "other" }))
        : [
            ...rows,
            {
              seq: rows.length,
              session_id: "s",
              at: rows.length,
              event: state("completed"),
            },
          ];
    view.rerender(content(next));
    expect(screen.getByText("探索 1 处").closest("details")!.open).toBe(
      change === "completion",
    );
    if (change === "completion")
      expect(screen.getByText("progress").closest("details")).toBe(details);
    else expect(screen.queryByText("progress")).toBeNull();
    expect(screen.getByText("final").closest("details")).toBeNull();
  },
);
it("does not turn pre-tool commentary or incomplete history into a final answer", () => {
  expect(
    turnTranscript(
      events(user("q"), text("progress"), tool, result, state("completed")),
    )[0].process,
  ).toEqual([]);
  expect(
    turnTranscript(
      events(text("partial"), tool, text("reply"), state("completed")),
    )[0].process,
  ).toEqual([]);
  expect(
    turnTranscript(
      events(user("q"), text("only answer"), state("completed")),
    )[0].process,
  ).toEqual([]);
});
it("removes reply copying while retaining code copying", () => {
  render(<MessageContent text={"Answer\n\n```ts\nconst a = 1;\n```"} />);
  expect(screen.queryByRole("button", { name: "复制回复" })).toBeNull();
  expect(screen.getByRole("button", { name: "复制代码" })).toBeTruthy();
});

it("hides model metadata, preserves other notices and copies only the final answer", () => {
  const rows = events(
    user("q"),
    { kind: "notice", text: "模型：fable" },
    text("progress"),
    tool,
    result,
    { kind: "notice", text: "Provider：Local · 模型：fable" },
    { kind: "notice", text: "connection warning" },
    text("final"),
    state("completed"),
  );
  const turn = turnTranscript(rows)[0];
  expect(turn.process.filter((i) => i.type === "event")).toEqual([
    expect.objectContaining({
      value: { kind: "notice", text: "connection warning" },
    }),
  ]);
  render(
    <TurnTranscript events={rows}>
      {(item) => (
        <div key={item.key}>{item.type === "assistant" ? item.text : null}</div>
      )}
    </TurnTranscript>,
  );
  expect(screen.getAllByRole("button", { name: "复制回复" })).toHaveLength(1);
  expect(screen.getByRole("button", { name: "复制回复" }).textContent).toBe("");
  expect(formatElapsed(285000)).toBe("用时 4分 45秒");
  expect(formatCompactDuration(86000)).toBe("1m 26s");
  expect(formatCompactDuration(788000)).toBe("13m 08s");
  expect(formatCompactDuration(3840000)).toBe("1h 04m");
  expect(formatElapsed(-1)).toBe("执行过程");
});
it("keeps copy for a completed direct answer without a process", () => {
  const rows = events(user("q"), text("final"), state("completed"));
  rows[2].at = Date.parse("2026-10-13T08:35:00Z");
  const view = render(
    <TurnTranscript events={rows}>
      {(item) => (
        <span key={item.key}>
          {item.type === "assistant" ? item.text : null}
        </span>
      )}
    </TurnTranscript>,
  );
  expect(screen.getByRole("button", { name: "复制回复" })).toBeTruthy();
  expect(view.container.querySelector("time")!.dateTime).toBe(
    "2026-10-13T08:35:00.000Z",
  );
  view.rerender(
    <TurnTranscript
      events={[
        ...rows,
        {
          seq: 3,
          session_id: "s",
          at: Date.parse("2026-10-14T08:35:00Z"),
          event: { kind: "notice", text: "later metadata" },
        },
      ]}
    >
      {(item) => (
        <span key={item.key}>
          {item.type === "assistant" ? item.text : null}
        </span>
      )}
    </TurnTranscript>,
  );
  expect(view.container.querySelector("time")!.dateTime).toBe(
    "2026-10-13T08:35:00.000Z",
  );
});
it("does not treat text before an approval-backed tool as a final answer", () => {
  const turns = turnTranscript(
    events(
      user("write"),
      text("progress"),
      tool,
      {
        kind: "approval",
        request_id: "a",
        tool_use_id: "t",
        tool: "Read",
        input: {},
      },
      { kind: "approval_resolved", request_id: "a", allow: true },
      result,
      state("completed"),
    ),
  );
  expect(turns[0].finalKey).toBeUndefined();
  expect(turns[0].process).toHaveLength(0);
});

it("summarizes confirmed stops, folds tools but preserves prose and rejected approvals", () => {
  const rows = events(
    user("q"),
    text("已有输出"),
    tool,
    result,
    {
      kind: "approval",
      request_id: "a",
      tool: "Write",
      input: {},
    },
    { kind: "approval_resolved", request_id: "a", allow: false },
    {
      kind: "state",
      status: "stopped",
      message: "已停止；已执行的文件改动不会撤销。",
    },
  );
  rows.at(-1)!.at = 13000;
  const turn = turnTranscript(rows)[0];
  expect(turn.elapsed).toBe("已停止 · 13s");
  expect(turn.finalKey).toBeUndefined();
  expect(turn.process.map((i) => i.type)).toEqual(["tool"]);
  expect(
    turn.visible.some((i) => i.type === "assistant" && i.text === "已有输出"),
  ).toBe(true);
  expect(
    turn.visible.some(
      (i) =>
        i.type === "event" &&
        i.value.kind === "approval" &&
        i.resolved &&
        i.decision === "denied",
    ),
  ).toBe(true);
  expect(
    turn.visible.some((i) => i.type === "event" && i.value.kind === "state"),
  ).toBe(false);
  render(
    <TurnTranscript events={rows}>
      {(item) => (
        <p key={item.key}>{item.type === "assistant" ? item.text : "记录"}</p>
      )}
    </TurnTranscript>,
  );
  const stoppedDetails = screen.getByText("探索 1 处").closest("details")!;
  expect(stoppedDetails.open).toBe(false);
  expect(
    stoppedDetails.querySelector("svg.turn-process-icon--warning"),
  ).not.toBeNull();
  expect(stoppedDetails.querySelector("svg.ui-terminal-prompt")).toBeNull();
  expect(
    stoppedDetails.querySelector(".turn-process-duration")?.textContent,
  ).toBe("13s");
  expect(
    stoppedDetails.querySelector(".activity-status.warning")?.textContent,
  ).toBe("已停止");
  expect(screen.getByText("已有输出").closest("details")).toBeNull();
});
it("shows only a non-expandable stopped summary when stopped immediately", () => {
  render(
    <TurnTranscript events={events(user("q"), state("stopped"))}>
      {() => null}
    </TurnTranscript>,
  );
  const summary = screen.getByText("已停止");
  expect(summary.closest("details")).toBeNull();
  expect(summary.querySelector("svg")).toBeNull();
});
it("preserves stopped prose order around multiple folded tool segments and shows one stop summary", () => {
  const rows = events(
    user("stop"),
    text("first report"),
    tool,
    result,
    text("second report"),
    { ...tool, id: "second" },
    { ...result, id: "second" },
    text("last report"),
    state("stopped"),
  );
  const view = render(
    <TurnTranscript events={rows}>
      {(item) => <p>{item.type === "assistant" ? item.text : "tool record"}</p>}
    </TurnTranscript>,
  );
  const parts = view.container.querySelectorAll("details");
  expect(parts).toHaveLength(2);
  const first = screen.getByText("first report"),
    second = screen.getByText("second report"),
    last = screen.getByText("last report");
  expect(
    [first, second, last].every((node) => node.closest("details") === null),
  ).toBe(true);
  expect(
    first.compareDocumentPosition(parts[0]) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(
    parts[0].compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(
    second.compareDocumentPosition(parts[1]) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(
    parts[1].compareDocumentPosition(last) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(screen.getAllByText("已停止")).toHaveLength(1);
  expect(
    view.container.querySelector(".turn-stop-summary")?.textContent,
  ).toContain("共 2 步");
});

it("includes failed step count in stopped or completed semantic process summary", () => {
  const rows: Event[] = [
    { seq: 0, session_id: "s", at: 1000, event: user("build") },
    {
      seq: 1,
      session_id: "s",
      at: 2000,
      event: {
        kind: "tool",
        id: "e1",
        name: "Edit",
        input: {
          file_path: "x.ts",
          old_string: "old",
          new_string: "new1\nnew2",
        },
      },
    },
    {
      seq: 2,
      session_id: "s",
      at: 3000,
      event: { kind: "tool_result", id: "e1", content: "ok", is_error: false },
    },
    {
      seq: 3,
      session_id: "s",
      at: 4000,
      event: {
        kind: "tool",
        id: "b1",
        name: "Bash",
        input: { command: "npm test" },
      },
    },
    {
      seq: 4,
      session_id: "s",
      at: 5000,
      event: {
        kind: "tool_result",
        id: "b1",
        content: "exit 1",
        is_error: true,
      },
    },
    { seq: 5, session_id: "s", at: 1732000, event: state("stopped") },
  ];

  const { container } = render(
    <TurnTranscript events={rows}>{() => <p>step</p>}</TurnTranscript>,
  );
  const summary = container.querySelector(".turn-process > summary")!;
  expect(summary.querySelector(".turn-process-narrative")?.textContent).toBe(
    "编辑 1 个文件 · 1 项失败",
  );
  expect(summary.querySelector(".ui-diff-stat-add")?.textContent).toBe("+2");
  expect(summary.querySelector(".ui-diff-stat-del")?.textContent).toBe("-1");
  expect(summary.querySelector(".turn-process-duration")?.textContent).toBe(
    "28m 51s",
  );
  expect(summary.querySelector(".activity-status.warning")?.textContent).toBe(
    "已停止",
  );
});

it("reconciles launch-receipt background calls and appends active subagent/earlier background tasks into the unfolded tool group", () => {
  const rows = events(
    user("run suite"),
    {
      kind: "tool",
      id: "main-bg-1",
      name: "Bash",
      input: {
        description: "Main background build",
        command: "make build",
        run_in_background: true,
      },
    },
    {
      kind: "tool_result",
      id: "main-bg-1",
      content: "Command running in background with ID: bg-1",
      is_error: false,
    },
    {
      kind: "tool",
      id: "sub-1",
      name: "Agent",
      input: { description: "Replay etcd", run_in_background: true },
    },
    {
      kind: "tool_result",
      id: "sub-1",
      content: "Async agent launched",
      is_error: false,
    },
    state("running"),
  );

  const turns = turnTranscript(rows, {
    tasks: [
      {
        id: "agent-1",
        native_id: "agent-1",
        tool_use_id: "sub-1",
        title: "Replay etcd",
        agent_type: "general-purpose",
        status: "running",
        summary: null,
        last_tool: "Bash",
        started_at: 1000,
        updated_at: 2000,
      },
    ],
    backgroundTasks: [
      {
        id: "bg-1",
        native_id: "bg-1",
        tool_use_id: "main-bg-1",
        title: "Main background build",
        command: "make build",
        status: "running",
        summary: null,
        started_at: 1000,
        updated_at: 2000,
      },
      {
        id: "bg-sub-2",
        native_id: "bg-sub-2",
        tool_use_id: "child-bash-99",
        title: "Run perf_stall 4 times",
        command: "python3 run_perf_stall.py",
        status: "running",
        summary: null,
        started_at: 1500,
        updated_at: 2500,
      },
    ],
  });

  expect(turns).toHaveLength(1);
  expect(turns[0].visible).toHaveLength(1);
  const group = turns[0].visible[0];
  expect(group.type).toBe("tools");
  if (group.type === "tools") {
    expect(group.tools).toHaveLength(3);
    expect(group.tools.map((t) => [t.name, t.background, t.status])).toEqual([
      ["Bash", true, "pending"],
      ["Agent", true, "pending"],
      ["Bash", true, "pending"],
    ]);
  }
});

it("renders semantic >_ process summary with action counts, diff stats, compact duration, and usage tooltip", () => {
  const rows: Event[] = [
    { seq: 0, session_id: "s", at: 1000, event: user("fix bug") },
    {
      seq: 1,
      session_id: "s",
      at: 2000,
      event: {
        kind: "tool",
        id: "r1",
        name: "Read",
        input: { file_path: "a.ts" },
      },
    },
    {
      seq: 2,
      session_id: "s",
      at: 3000,
      event: { kind: "tool_result", id: "r1", content: "ok", is_error: false },
    },
    {
      seq: 3,
      session_id: "s",
      at: 4000,
      event: {
        kind: "tool",
        id: "e1",
        name: "Edit",
        input: { file_path: "a.ts", old_string: "a\nb", new_string: "a\nc\nd" },
      },
    },
    {
      seq: 4,
      session_id: "s",
      at: 5000,
      event: {
        kind: "tool_result",
        id: "e1",
        content: "edited",
        is_error: false,
      },
    },
    {
      seq: 5,
      session_id: "s",
      at: 6000,
      event: {
        kind: "tool",
        id: "b1",
        name: "Bash",
        input: { command: "npm test" },
      },
    },
    {
      seq: 6,
      session_id: "s",
      at: 7000,
      event: {
        kind: "tool_result",
        id: "b1",
        content: "pass",
        is_error: false,
      },
    },
    {
      seq: 7,
      session_id: "s",
      at: 8000,
      event: {
        kind: "usage",
        context: null,
        totals: {
          input_tokens: 500,
          cache_read_tokens: 1000,
          cache_write_tokens: 0,
          output_tokens: 2140,
          model_time_ms: 4000,
          steps: 3,
        },
      },
    },
    { seq: 8, session_id: "s", at: 9000, event: text("Fixed and verified.") },
    { seq: 9, session_id: "s", at: 87000, event: state("completed") },
  ];

  const { container } = render(
    <TurnTranscript events={rows}>
      {(item) => (item.type === "assistant" ? <p>{item.text}</p> : <p>step</p>)}
    </TurnTranscript>,
  );
  const summary = container.querySelector(".turn-process > summary")!;
  expect(summary.querySelector("svg.ui-terminal-prompt")).not.toBeNull();
  expect(summary.querySelector(".turn-process-narrative")?.textContent).toBe(
    "探索 1 处 · 编辑 1 个文件 · 运行 1 条命令",
  );
  expect(summary.querySelector(".ui-diff-stat-add")?.textContent).toBe("+2");
  expect(summary.querySelector(".ui-diff-stat-del")?.textContent).toBe("-1");
  expect(summary.querySelector(".turn-process-duration")?.textContent).toBe(
    "1m 26s",
  );
  expect(summary.getAttribute("title")).toContain("共 3 步");
  expect(summary.getAttribute("title")).toContain("2,140 tokens");
});

it("downgrades launch-receipt background tasks and async subagents to unconfirmed when host disconnects or restarts", () => {
  const rows = events(
    user("run background checks"),
    {
      kind: "tool",
      id: "main-bg-1",
      name: "Bash",
      input: {
        description: "Main background build",
        command: "make build",
        run_in_background: true,
      },
    },
    {
      kind: "tool_result",
      id: "main-bg-1",
      content: "Command running in background with ID: bg-1",
      is_error: false,
    },
    {
      kind: "tool",
      id: "sub-1",
      name: "Agent",
      input: { description: "Replay etcd", run_in_background: true },
    },
    {
      kind: "tool_result",
      id: "sub-1",
      content: "Async agent launched",
      is_error: false,
    },
    text("Launched background verification."),
    state("completed"),
  );

  // Disconnected snapshot: `confirmed: false` and tasks transitioned to `unknown` (including `tool_use_id: null`).
  const disconnectedTurns = turnTranscript(rows, {
    confirmed: false,
    tasks: [
      {
        id: "agent-1",
        native_id: "agent-1",
        tool_use_id: "sub-1",
        title: "Replay etcd",
        status: "unknown",
        summary: null,
        last_tool: null,
        started_at: 1000,
        updated_at: 2000,
      },
    ],
    backgroundTasks: [
      {
        id: "bg-1",
        native_id: "bg-1",
        tool_use_id: null,
        title: "Main background build",
        command: "make build",
        status: "unknown",
        summary: null,
        started_at: 1000,
        updated_at: 2000,
      },
      {
        id: "bg-child-2",
        native_id: "bg-child-2",
        tool_use_id: null,
        title: "Child stress loop",
        command: "python3 stress.py",
        status: "unknown",
        summary: null,
        started_at: 1200,
        updated_at: 2000,
      },
    ],
  });

  const processGroup = disconnectedTurns[0].process[0];
  expect(processGroup.type).toBe("tools");
  if (processGroup.type === "tools") {
    expect(processGroup.tools.map((t) => [t.name, t.status])).toEqual([
      ["Bash", "unconfirmed"],
      ["Agent", "unconfirmed"],
      ["Bash", "unconfirmed"],
    ]);
  }

  // Standalone call without liveTasks (e.g. before first poll or after daemon restart into `unknown`) also stays unconfirmed.
  const standaloneTurns = turnTranscript(rows);
  const standaloneGroup = standaloneTurns[0].process[0];
  expect(standaloneGroup.type).toBe("tools");
  if (standaloneGroup.type === "tools") {
    expect(standaloneGroup.tools.map((t) => t.status)).toEqual([
      "unconfirmed",
      "unconfirmed",
    ]);
  }

  const { container } = render(
    <TurnTranscript events={rows} turns={disconnectedTurns}>
      {(item) => (item.type === "assistant" ? <p>{item.text}</p> : <p>step</p>)}
    </TurnTranscript>,
  );
  const summary = container.querySelector(".turn-process > summary")!;
  expect(summary.querySelector(".turn-process-narrative")?.textContent).toBe(
    "发起 3 项操作",
  );

  // Connected live server: disappearing from active `backgroundTasks` WITHOUT an explicit
  // `completed` record in `settledBackgroundTasks` must stay `unconfirmed`, never `completed`.
  const disappearedLiveTurns = turnTranscript(rows, {
    confirmed: true,
    tasks: [],
    backgroundTasks: [],
  });
  const disappearedGroup = disappearedLiveTurns[0].process[0];
  expect(disappearedGroup.type).toBe("tools");
  if (disappearedGroup.type === "tools") {
    expect(disappearedGroup.tools.map((t) => t.status)).toEqual([
      "unconfirmed",
      "unconfirmed",
    ]);
  }

  // Only explicit terminal records in `settledBackgroundTasks` / `tasks` settle `completed` or `failed`.
  const settledLiveTurns = turnTranscript(rows, {
    confirmed: true,
    tasks: [
      {
        id: "agent-1",
        native_id: "agent-1",
        tool_use_id: "sub-1",
        title: "Replay etcd",
        status: "failed",
        summary: "etcd timeout",
        last_tool: null,
        started_at: 1000,
        updated_at: 3000,
      },
    ],
    backgroundTasks: [],
    settledBackgroundTasks: [
      {
        id: "bg-1",
        native_id: "bg-1",
        tool_use_id: "main-bg-1",
        title: "Main background build",
        command: "make build",
        status: "completed",
        summary: "Build succeeded",
        started_at: 1000,
        updated_at: 3000,
      },
    ],
  });
  const settledGroup = settledLiveTurns[0].process[0];
  expect(settledGroup.type).toBe("tools");
  if (settledGroup.type === "tools") {
    expect(settledGroup.tools.map((t) => t.status)).toEqual([
      "completed",
      "failed",
    ]);
  }
});

it("folds sequential file edits so reverting a file back to its original content shows no net diff", () => {
  const revertedRows: Event[] = [
    { seq: 0, session_id: "s", at: 1000, event: user("try edit and revert") },
    {
      seq: 1,
      session_id: "s",
      at: 2000,
      event: {
        kind: "tool",
        id: "e1",
        name: "Edit",
        input: {
          file_path: "src/app.ts",
          old_string: "const count = 1;",
          new_string: "const count = 2;\nconsole.log(count);",
        },
      },
    },
    {
      seq: 2,
      session_id: "s",
      at: 3000,
      event: { kind: "tool_result", id: "e1", content: "ok", is_error: false },
    },
    {
      seq: 3,
      session_id: "s",
      at: 4000,
      event: {
        kind: "tool",
        id: "e2",
        name: "Edit",
        input: {
          file_path: "src/app.ts",
          old_string:
            "// header\nconst count = 2;\nconsole.log(count);\n// footer",
          new_string: "// header\nconst count = 1;\n// footer",
        },
      },
    },
    {
      seq: 4,
      session_id: "s",
      at: 5000,
      event: { kind: "tool_result", id: "e2", content: "ok", is_error: false },
    },
    { seq: 5, session_id: "s", at: 6000, event: text("Reverted cleanly.") },
    { seq: 6, session_id: "s", at: 7000, event: state("completed") },
  ];

  const turns = turnTranscript(revertedRows);
  expect(turns[0].confirmedDiff).toBeUndefined();

  const { container } = render(
    <TurnTranscript events={revertedRows} turns={turns}>
      {(item) => (item.type === "assistant" ? <p>{item.text}</p> : <p>step</p>)}
    </TurnTranscript>,
  );
  const summary = container.querySelector(".turn-process > summary")!;
  expect(summary.querySelector(".ui-diff-stat")).toBeNull();

  // Authoritative `turn_changes` with `undo: "reverted"` also clears any residual diff stat.
  const undoneRows: Event[] = [
    ...revertedRows.slice(0, 3),
    {
      seq: 5,
      session_id: "s",
      at: 5500,
      event: {
        kind: "turn_changes",
        changes: {
          request_id: "r",
          interrupted: false,
          background_pending: false,
          undo: "reverted",
          summary: {
            total_files: 0,
            next_offset: null,
            offset: null,
            entries: [],
            added: 2,
            removed: 1,
            binary_files: 0,
            truncated: false,
            baseline_at: 1000,
            unavailable: null,
          },
        },
      },
    },
    { seq: 6, session_id: "s", at: 6000, event: text("Undone.") },
    { seq: 7, session_id: "s", at: 7000, event: state("completed") },
  ];
  expect(turnTranscript(undoneRows)[0].confirmedDiff).toBeUndefined();

  // Overwriting an existing file with `Write` (without `turn_changes` baseline) must not fabricate `+N` added lines.
  const overwriteRows: Event[] = [
    { seq: 0, session_id: "s", at: 1000, event: user("overwrite existing") },
    {
      seq: 1,
      session_id: "s",
      at: 2000,
      event: {
        kind: "tool",
        id: "r1",
        name: "Read",
        input: { file_path: "src/existing.ts" },
      },
    },
    {
      seq: 2,
      session_id: "s",
      at: 3000,
      event: {
        kind: "tool_result",
        id: "r1",
        content: "a\nb\nc",
        is_error: false,
      },
    },
    {
      seq: 3,
      session_id: "s",
      at: 4000,
      event: {
        kind: "tool",
        id: "w1",
        name: "Write",
        input: { file_path: "src/existing.ts", content: "a\nb\nc\nd" },
      },
    },
    {
      seq: 4,
      session_id: "s",
      at: 5000,
      event: {
        kind: "tool_result",
        id: "w1",
        content: "The file src/existing.ts has been updated.",
        is_error: false,
      },
    },
    { seq: 5, session_id: "s", at: 6000, event: text("Updated file.") },
    { seq: 6, session_id: "s", at: 7000, event: state("completed") },
  ];
  expect(turnTranscript(overwriteRows)[0].confirmedDiff).toBeUndefined();

  // Confirmed brand-new file creation (`File created successfully`) still counts exact new lines.
  const createdRows: Event[] = [
    { seq: 0, session_id: "s", at: 1000, event: user("create new") },
    {
      seq: 1,
      session_id: "s",
      at: 2000,
      event: {
        kind: "tool",
        id: "w-new",
        name: "Write",
        input: {
          file_path: "src/brandNew.ts",
          content: "export const x = 1;\nexport const y = 2;",
        },
      },
    },
    {
      seq: 2,
      session_id: "s",
      at: 3000,
      event: {
        kind: "tool_result",
        id: "w-new",
        content: "File created successfully at: src/brandNew.ts",
        is_error: false,
      },
    },
    { seq: 3, session_id: "s", at: 4000, event: text("Created.") },
    { seq: 4, session_id: "s", at: 5000, event: state("completed") },
  ];
  expect(turnTranscript(createdRows)[0].confirmedDiff).toEqual({
    added: 2,
    removed: 0,
  });
});

it.each(["failed", "completed"] as const)(
  "invalidates cached historical turns when an existing persisted subagent transitions to %s in a later turn",
  (terminalStatus) => {
    const baseTurn1: Event[] = [
      { seq: 1, session_id: "s-sub", at: 1000, event: user("run subagent") },
      {
        seq: 2,
        session_id: "s-sub",
        at: 1100,
        event: {
          kind: "tool",
          id: "sub-tool-1",
          name: "Agent",
          input: { description: "inspect repo", run_in_background: true },
        },
      },
      {
        seq: 3,
        session_id: "s-sub",
        at: 1200,
        event: {
          kind: "tool_result",
          id: "sub-tool-1",
          content: "Async agent launched",
          is_error: false,
        },
      },
      {
        seq: 4,
        session_id: "s-sub",
        at: 1300,
        event: {
          kind: "subagent",
          update: {
            id: "sub-1",
            tool_use_id: "sub-tool-1",
            title: "Inspect repo",
            agent_type: "Explore",
            status: "running",
            summary: null,
            last_tool: "Read",
          },
        },
      },
      { seq: 5, session_id: "s-sub", at: 1500, event: text("Launched.") },
      { seq: 6, session_id: "s-sub", at: 1600, event: state("completed") },
    ];
    const turn2Start: Event = {
      seq: 7,
      session_id: "s-sub",
      at: 2000,
      event: user("next question"),
    };

    // First pass caches historical Turn 1 while subagent `sub-1` is still running (unconfirmed without liveTasks).
    const initialTurns = turnTranscript([...baseTurn1, turn2Start]);
    const initialTool = initialTurns[0].process.find(
      (item) => item.type === "tool",
    );
    expect(initialTool).toMatchObject({
      id: "sub-tool-1",
      status: "unconfirmed",
    });

    // Later turn appends a terminal status update for the SAME subagent id (count stays 1).
    const subagentTerminalEvent: Event = {
      seq: 8,
      session_id: "s-sub",
      at: 2500,
      event: {
        kind: "subagent",
        update: {
          id: "sub-1",
          tool_use_id: null,
          title: null,
          status: terminalStatus,
          summary: terminalStatus === "failed" ? "boom" : "done",
          last_tool: null,
        },
      },
    };
    const updatedTurns = turnTranscript([
      ...baseTurn1,
      turn2Start,
      subagentTerminalEvent,
    ]);
    const updatedTool = updatedTurns[0].process.find(
      (item) => item.type === "tool",
    );
    expect(updatedTool).toMatchObject({
      id: "sub-tool-1",
      status: terminalStatus,
    });
  },
);
