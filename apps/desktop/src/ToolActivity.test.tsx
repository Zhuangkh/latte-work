// @vitest-environment jsdom
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ToolGroup, ToolRow } from "./ToolActivity";
import type { ToolActivity } from "./activity";
import type { ContentEncoding } from "./protocol";

const streamEventContent = vi.fn();
vi.mock("./eventContent", () => ({
  streamEventContent: (...args: unknown[]) => streamEventContent(...args),
  parseFullJsonContent: (content: string) => JSON.parse(content),
  reassembleFullContent: (encoding: ContentEncoding, content: string) =>
    encoding === "text"
      ? content
      : JSON.stringify(JSON.parse(content), null, 2),
}));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

const previewed: ToolActivity = {
  key: 2,
  type: "tool",
  name: "Bash",
  input: { command: "python3 dump.py" },
  output: "预览头部…（内容过大，已截断）",
  load: { seq: 2, size: 679_286 },
  status: "completed",
};

describe("ToolRow load-full streaming", () => {
  it("offers the full payload for previewed results and streams chunks into the output", async () => {
    streamEventContent.mockImplementation(
      async (
        _target: unknown,
        onChunk: (p: {
          accumulated: string;
          received: number;
          total: number;
        }) => void,
      ) => {
        onChunk({
          accumulated: "前 512KiB",
          received: 524_288,
          total: 679_286,
        });
        onChunk({
          accumulated: "前 512KiB·尾部",
          received: 679_286,
          total: 679_286,
        });
        return { encoding: "text", content: "前 512KiB·尾部" };
      },
    );
    render(
      <ToolRow
        tool={previewed}
        loadContext={{ hostId: "h", sessionId: "s" }}
      />,
    );
    const button = screen.getByText(/加载完整内容/);
    fireEvent.click(button);
    await waitFor(() => expect(screen.getByText(/100%/)).toBeTruthy());
    expect(streamEventContent).toHaveBeenCalledWith(
      { hostId: "h", sessionId: "s", seq: 2 },
      expect.any(Function),
    );
    expect(screen.getByText("前 512KiB·尾部")).toBeTruthy();
    expect(screen.queryByText(/加载完整内容/)).toBeNull();
  });

  it("keeps the preview and surfaces an error when streaming fails", async () => {
    streamEventContent.mockRejectedValue(new Error("事件内容游标无效"));
    render(
      <ToolRow
        tool={previewed}
        loadContext={{ hostId: "h", sessionId: "s" }}
      />,
    );
    fireEvent.click(screen.getByText(/加载完整内容/));
    await waitFor(() =>
      expect(screen.getByText(/加载失败：事件内容游标无效/)).toBeTruthy(),
    );
    expect(screen.getByText(/预览头部/)).toBeTruthy();
    expect(screen.getByText(/加载完整内容/)).toBeTruthy();
  });

  it("renders no affordance without load identity or context", () => {
    const { rerender } = render(<ToolRow tool={previewed} />);
    expect(screen.queryByText(/加载完整内容/)).toBeNull();
    rerender(
      <ToolRow
        tool={{ ...previewed, load: undefined }}
        loadContext={{ hostId: "h", sessionId: "s" }}
      />,
    );
    expect(screen.queryByText(/加载完整内容/)).toBeNull();
  });
});

describe("ToolRow mid-stream failure", () => {
  it("restores the preview and the retry affordance after a later chunk fails", async () => {
    streamEventContent.mockImplementation(
      async (
        _target: unknown,
        onChunk: (p: {
          encoding: "text";
          accumulated: string;
          received: number;
          total: number;
        }) => void,
      ) => {
        onChunk({
          encoding: "text",
          accumulated: "第一块",
          received: 4,
          total: 679_286,
        });
        throw new Error("服务已重启");
      },
    );
    render(
      <ToolRow
        tool={previewed}
        loadContext={{ hostId: "h", sessionId: "s" }}
      />,
    );
    fireEvent.click(screen.getByText(/加载完整内容/));
    await waitFor(() =>
      expect(screen.getByText(/加载失败：服务已重启/)).toBeTruthy(),
    );
    // Progress display ended, preview came back, and the retry button is
    // available again.
    expect(screen.queryByText(/正在流式加载/)).toBeNull();
    expect(screen.getByText(/预览头部/)).toBeTruthy();
    const retry = screen.getByText(/加载完整内容/);
    expect((retry as HTMLButtonElement).disabled).toBe(false);
  });
});

describe("ToolRow and ToolGroup semantic presentation", () => {
  const diffCodeLines = (root: HTMLElement) =>
    [...root.querySelectorAll(".activity-diff-code")].map(
      (el) => el.textContent,
    );

  it("renders Bash prompt and Edit diff wells without raw JSON input headers, and scopes failure styling to status badge", () => {
    const failedBash: ToolActivity = {
      key: 10,
      type: "tool",
      name: "Bash",
      input: {
        command: "cargo test --locked",
        description: "Run workspace tests",
      },
      output: "exit code 1",
      status: "failed",
    };
    const { container, rerender } = render(<ToolRow tool={failedBash} />);
    const row = container.querySelector(".activity-row")!;
    expect(row.classList.contains("failure")).toBe(false);
    expect(screen.getByText("失败").classList.contains("failure")).toBe(true);
    expect(screen.getByText("cargo test --locked")).toBeTruthy();
    expect(screen.queryByText("输入")).toBeNull();

    const editTool: ToolActivity = {
      key: 11,
      type: "tool",
      name: "Edit",
      input: {
        file_path: "/repo/apps/desktop/src/App.tsx",
        old_string: "const oldVal = 1;",
        new_string: "const newVal = 2;\nconst extra = 3;",
      },
      output: "updated",
      status: "completed",
    };
    rerender(<ToolRow tool={editTool} />);
    expect(screen.getByText("已编辑")).toBeTruthy();
    expect(diffCodeLines(container)).toContain("const newVal = 2;");
    expect(screen.queryByText(/old_string/)).toBeNull();

    rerender(
      <ToolGroup
        tools={[
          { ...editTool, key: 1 },
          { ...editTool, key: 2 },
          { ...editTool, key: 3 },
          { ...editTool, key: 4 },
        ]}
      />,
    );
    expect(screen.getByText("· 4 步")).toBeTruthy();
  });

  it("expands truncated 101-line Write inputs, reveals saved non-chunked Edit results, and avoids completed phrasing on unconfirmed ToolGroups", () => {
    const lines = Array.from({ length: 101 }, (_, i) => `write-line-${i + 1}`);
    const largeWrite: ToolActivity = {
      key: 30,
      type: "tool",
      name: "Write",
      input: {
        file_path: "/repo/generated.ts",
        content: lines.join("\n"),
      },
      output: "Wrote 101 lines (trailing newline normalized)",
      status: "completed",
    };

    const { container, rerender } = render(<ToolRow tool={largeWrite} />);
    expect(diffCodeLines(container)).toContain("write-line-80");
    expect(diffCodeLines(container)).not.toContain("write-line-101");
    expect(screen.getByText(/已折叠其余 21 行变更预览/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "查看完整输入" }));
    expect(diffCodeLines(container)).toContain("write-line-101");
    fireEvent.click(screen.getByRole("button", { name: "收起完整输入" }));
    expect(diffCodeLines(container)).not.toContain("write-line-101");

    fireEvent.click(screen.getByRole("button", { name: "查看结果" }));
    expect(
      screen.getByText("Wrote 101 lines (trailing newline normalized)"),
    ).toBeTruthy();

    rerender(
      <ToolGroup
        tools={[
          { ...largeWrite, key: 31, output: undefined, status: "unconfirmed" },
          { ...largeWrite, key: 32, output: undefined, status: "unconfirmed" },
        ]}
      />,
    );
    expect(screen.getByText("发起写入 2 次")).toBeTruthy();
    expect(screen.getAllByText("结果待确认")).toHaveLength(3);
    expect(screen.queryByText(/编辑了/)).toBeNull();
  });

  it("exposes full saved Edit input (including long context and replace_all) and separates multi-hunk Edit previews", () => {
    const beforeLines = Array.from({ length: 101 }, (_, i) => `ctx-${i + 1}`);
    const singleMidAfter = [...beforeLines];
    singleMidAfter[50] = "ctx-51-updated";

    const editWithReplaceAll: ToolActivity = {
      key: 40,
      type: "tool",
      name: "Edit",
      input: {
        file_path: "/repo/src/config.ts",
        old_string: beforeLines.join("\n"),
        new_string: singleMidAfter.join("\n"),
        replace_all: true,
      },
      output: "Replaced 3 occurrences",
      status: "completed",
    };

    const { container, rerender } = render(
      <ToolRow tool={editWithReplaceAll} />,
    );
    expect(screen.getByText("全部替换")).toBeTruthy();
    expect(diffCodeLines(container)).toContain("ctx-51-updated");
    expect(screen.queryByText(/ctx-1\\n/)).toBeNull();
    expect(screen.queryByText(/"replace_all": true/)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "查看完整输入" }));
    const rawInputPre = screen.getByText(/"replace_all": true/);
    expect(rawInputPre.textContent).toContain("ctx-1\\n");
    expect(rawInputPre.textContent).toContain("ctx-101");

    fireEvent.click(screen.getByRole("button", { name: "收起完整输入" }));
    expect(screen.queryByText(/"replace_all": true/)).toBeNull();

    const twoHunkAfter = [...beforeLines];
    twoHunkAfter[1] = "ctx-2-updated";
    twoHunkAfter[99] = "ctx-100-updated";
    rerender(
      <ToolRow
        tool={{
          key: 41,
          type: "tool",
          name: "Edit",
          input: {
            file_path: "/repo/src/multi.ts",
            old_string: beforeLines.join("\n"),
            new_string: twoHunkAfter.join("\n"),
          },
          status: "completed",
        }}
      />,
    );
    expect(diffCodeLines(container)).toContain("ctx-2-updated");
    expect(diffCodeLines(container)).toContain("ctx-100-updated");
    expect(screen.getByText("⋯")).toBeTruthy();
    expect(
      container.querySelector(".activity-diff-sep-code")?.textContent,
    ).toBe("@@ -98,4 +98,4 @@");
    expect(diffCodeLines(container)).not.toContain("ctx-50");
    expect(screen.getAllByText("+2").length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText("-2").length).toBeGreaterThanOrEqual(1);
  });

  it("renders GitHub-style dual old/new line numbers, +/- markers, and lexical syntax highlighting for Edit, MultiEdit, and Write", () => {
    const { container, rerender } = render(
      <ToolRow
        tool={{
          key: 45,
          type: "tool",
          name: "Edit",
          input: {
            file_path: "/repo/src/probe.ts",
            old_string: [
              "const header = true;",
              'const r3 = ToolResponse.of("old");',
              "return r3;",
            ].join("\n"),
            new_string: [
              "const header = true;",
              'const mk = MetaKey.of("probe.example/key");',
              "const r3 = ToolResponse.of(mk);",
              "return r3;",
            ].join("\n"),
          },
          status: "completed",
        }}
      />,
    );

    const rows = [...container.querySelectorAll(".activity-diff-line")].map(
      (row) => ({
        kind: row.classList.contains("is-add")
          ? "add"
          : row.classList.contains("is-del")
            ? "del"
            : "ctx",
        oldNo:
          row.querySelector(".activity-diff-gutter--old")?.textContent ?? "",
        newNo:
          row.querySelector(".activity-diff-gutter--new")?.textContent ?? "",
        sign: row.querySelector(".activity-diff-sign")?.textContent ?? "",
        code: row.querySelector(".activity-diff-code")?.textContent ?? "",
      }),
    );

    expect(rows).toEqual([
      {
        kind: "ctx",
        oldNo: "1",
        newNo: "1",
        sign: " ",
        code: "const header = true;",
      },
      {
        kind: "del",
        oldNo: "2",
        newNo: "",
        sign: "-",
        code: 'const r3 = ToolResponse.of("old");',
      },
      {
        kind: "add",
        oldNo: "",
        newNo: "2",
        sign: "+",
        code: 'const mk = MetaKey.of("probe.example/key");',
      },
      {
        kind: "add",
        oldNo: "",
        newNo: "3",
        sign: "+",
        code: "const r3 = ToolResponse.of(mk);",
      },
      {
        kind: "ctx",
        oldNo: "3",
        newNo: "4",
        sign: " ",
        code: "return r3;",
      },
    ]);
    expect(
      [...container.querySelectorAll(".activity-diff-code .syntax-type")].map(
        (el) => el.textContent,
      ),
    ).toEqual(["ToolResponse", "MetaKey", "ToolResponse"]);

    rerender(
      <ToolRow
        tool={{
          key: 46,
          type: "tool",
          name: "MultiEdit",
          input: {
            file_path: "/repo/src/multi_edit.rs",
            edits: [
              { old_string: "let a = 1;", new_string: "let a = 2;" },
              {
                old_string: "let b = 3;",
                new_string: "let b = 4;\nlet c = 5;",
              },
            ],
          },
          status: "completed",
        }}
      />,
    );
    expect(
      container.querySelector(".activity-diff-sep-gutter")?.textContent,
    ).toBe("⋯");
    expect(
      container.querySelector(".activity-diff-sep-code")?.textContent,
    ).toBe("@@ -1,1 +1,2 @@");
  });

  it("preserves kept middle blocks beyond 512 edits, labels budget-exceeded fallbacks as simplified, and caps Edit diff DOM at 80 lines when expanding raw input", () => {
    const kept = Array.from({ length: 900 }, (_, i) => `kept-line-${i + 1}`);
    const inserted = Array.from({ length: 511 }, (_, i) => `ins-line-${i + 1}`);
    const { container, rerender } = render(
      <ToolRow
        tool={{
          key: 50,
          type: "tool",
          name: "Edit",
          input: {
            file_path: "/repo/src/preserved.ts",
            old_string: [...kept, "final-old"].join("\n"),
            new_string: [...inserted, ...kept, "final-new"].join("\n"),
          },
          status: "completed",
        }}
      />,
    );
    const firstDiffLine = container.querySelector(".activity-diff-line")!;
    expect(firstDiffLine.classList.contains("is-add")).toBe(true);
    expect(firstDiffLine.textContent).toContain("ins-line-1");
    expect(screen.queryByText("差异已简化")).toBeNull();
    expect(screen.getAllByText("+512").length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText("-1").length).toBeGreaterThanOrEqual(1);

    // Moving 1 comment from top to bottom of 300 kept lines renders +1/-1, not +300/-300
    const body300 = Array.from({ length: 300 }, (_, i) => `  row: ${i % 5},`);
    rerender(
      <ToolRow
        tool={{
          key: 505,
          type: "tool",
          name: "Edit",
          input: {
            file_path: "/repo/src/moved.ts",
            old_string: ["// relocated-note", ...body300].join("\n"),
            new_string: [...body300, "// relocated-note"].join("\n"),
          },
          status: "completed",
        }}
      />,
    );
    expect(screen.queryByText("差异已简化")).toBeNull();
    expect(screen.getAllByText("+1").length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText("-1").length).toBeGreaterThanOrEqual(2);
    expect(screen.queryByText("+300")).toBeNull();

    // 2,000-line interleaved replacement: expanding raw input must NOT inflate .activity-diff-line beyond 80 rows
    const replace2000Old = Array.from({ length: 2000 }, (_, i) =>
      i % 2 === 0 ? "}" : `old-bulk-${i + 1}`,
    );
    const replace2000New = Array.from({ length: 2000 }, (_, i) =>
      i % 2 === 0 ? "}" : `new-bulk-${i + 1}`,
    );
    rerender(
      <ToolRow
        tool={{
          key: 51,
          type: "tool",
          name: "Edit",
          input: {
            file_path: "/repo/src/massive.ts",
            old_string: replace2000Old.join("\n"),
            new_string: replace2000New.join("\n"),
          },
          status: "completed",
        }}
      />,
    );
    expect(container.querySelectorAll(".activity-diff-line")).toHaveLength(80);
    expect(screen.getAllByText("差异已简化").length).toBeGreaterThanOrEqual(2);
    expect(container.querySelector(".ui-diff-stat")).toBeNull();
    expect(
      screen.getByText(/变更超出精确比对上限，以下按整段旧值与新值简化展示/),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "查看完整输入" }));
    expect(container.querySelectorAll(".activity-diff-line")).toHaveLength(80);
    const rawPre = screen.getByText(/new-bulk-2000/);
    expect(rawPre.textContent).toContain("old-bulk-2000");
  });

  it("keeps Bash prompt sigil strictly '$' and renders cwd in header only when outside project root", () => {
    const { container, rerender } = render(
      <ToolRow
        projectPath="/Users/dev/latte-work"
        tool={{
          key: 60,
          type: "tool",
          name: "Bash",
          input: {
            command: "npm test",
            workdir: "/Users/dev/latte-work/",
          },
          output: "ok",
          status: "completed",
        }}
      />,
    );
    expect(container.querySelector(".activity-well-header")).toBeNull();
    expect(container.querySelector(".activity-prompt-sigil")?.textContent).toBe(
      "$",
    );

    rerender(
      <ToolRow
        projectPath="/Users/dev/latte-work"
        tool={{
          key: 61,
          type: "tool",
          name: "Bash",
          input: {
            command: "vitest run",
            cwd: "/Users/dev/latte-work/apps/desktop",
          },
          output: "ok",
          status: "completed",
        }}
      />,
    );
    const subdirHeader = container.querySelector(
      ".activity-well-header .activity-terminal-cwd",
    )!;
    expect(subdirHeader.textContent).toBe("apps/desktop");
    expect(subdirHeader.getAttribute("title")).toBe(
      "/Users/dev/latte-work/apps/desktop",
    );
    expect(container.querySelector(".activity-prompt-sigil")?.textContent).toBe(
      "$",
    );

    rerender(
      <ToolRow
        projectPath="/Users/dev/latte-work"
        tool={{
          key: 62,
          type: "tool",
          name: "Bash",
          input: {
            command: "python - <<'PY'\nprint(1)\nPY",
            cwd: "/data00/home/dev/sandboxes/dot-nera-hierarchy-EBlkGy",
          },
          output: "1",
          status: "completed",
        }}
      />,
    );
    const externalHeader = container.querySelector(
      ".activity-well-header .activity-terminal-cwd",
    )!;
    expect(externalHeader.textContent).toBe(
      "/data00/…/sandboxes/dot-nera-hierarchy-EBlkGy",
    );
    expect(externalHeader.getAttribute("title")).toBe(
      "/data00/home/dev/sandboxes/dot-nera-hierarchy-EBlkGy",
    );
    expect(container.querySelector(".activity-prompt-sigil")?.textContent).toBe(
      "$",
    );
  });

  it("surfaces self-healed failures as a muted count inside ToolGroup and escalates only all-failed or unrecovered tail groups", () => {
    const okRead = (key: number): ToolActivity => ({
      key,
      type: "tool",
      name: "Read",
      input: { file_path: `/repo/file-${key}.ts` },
      output: "ok",
      status: "completed",
    });
    const failedRead = (key: number): ToolActivity => ({
      key,
      type: "tool",
      name: "Read",
      input: { file_path: `/repo/missing-${key}.json` },
      output: "No such file",
      status: "failed",
    });

    const { container, rerender } = render(
      <ToolGroup tools={[okRead(1), failedRead(2), okRead(3), okRead(4)]} />,
    );
    const groupSummary = container.querySelector(".activity-group > summary")!;
    expect(groupSummary.querySelector(".activity-icon--danger")).toBeNull();
    expect(groupSummary.querySelector(".activity-status.failure")).toBeNull();
    expect(
      groupSummary.querySelector(".activity-group-summary")?.textContent,
    ).toBe("探索了 3 个文件");
    expect(
      groupSummary.querySelector(".activity-group-count")?.textContent,
    ).toBe("· 4 步（1 项失败）");
    // Level 2 still preserves the failed row's red badge
    expect(
      container.querySelectorAll(".activity-children .activity-status.failure"),
    ).toHaveLength(1);

    // Unrecovered tail failure escalates Level 1 icon + failure badge
    rerender(
      <ToolGroup tools={[okRead(1), okRead(2), failedRead(3)]} unrecovered />,
    );
    const haltedSummary = container.querySelector(".activity-group > summary")!;
    expect(
      haltedSummary.querySelector(".activity-icon--danger"),
    ).not.toBeNull();
    expect(
      haltedSummary.querySelector(".activity-status.failure")?.textContent,
    ).toBe("失败");
    expect(
      haltedSummary.querySelector(".activity-group-count")?.textContent,
    ).toBe("· 1 项失败");

    // All-failed group also escalates Level 1
    rerender(<ToolGroup tools={[failedRead(1), failedRead(2)]} />);
    const allFailedSummary = container.querySelector(
      ".activity-group > summary",
    )!;
    expect(
      allFailedSummary.querySelector(".activity-icon--danger"),
    ).not.toBeNull();
    expect(
      allFailedSummary.querySelector(".activity-group-summary")?.textContent,
    ).toBe("尝试读取 2 次未通过");
    expect(
      allFailedSummary.querySelector(".activity-status.failure")?.textContent,
    ).toBe("失败");
  });

  it("renders ANSI SGR styling inside structured JSON tool outputs and streamed JSON without leaking \\u001b escapes", async () => {
    const structuredTool: ToolActivity = {
      key: 99,
      type: "tool",
      name: "McpExec",
      input: { cmd: "doas" },
      output: {
        stdout: "\x1b[32;1mInfo:\x1b[0m ok",
        stderr: "\x1b[31mFailed\x1b[0m",
        exitCode: 1,
      },
      load: { seq: 99, size: 128 },
      status: "failed",
    };
    const { container } = render(
      <ToolRow
        tool={structuredTool}
        loadContext={{ hostId: "h", sessionId: "s" }}
      />,
    );
    const pres = container.querySelectorAll(".activity-well pre");
    const pre = pres[pres.length - 1]!;
    expect(pre.textContent).not.toContain("\\u001b");
    expect(pre.textContent).not.toContain("\x1b");
    expect(pre.textContent).toContain('"stdout": "Info: ok"');
    expect(pre.querySelector(".ansi-bold.ansi-fg-green")?.textContent).toBe(
      "Info:",
    );
    expect(pre.querySelector(".ansi-fg-red")?.textContent).toBe("Failed");

    streamEventContent.mockImplementation(async (_target, onChunk) => {
      const fullJson = JSON.stringify({
        stdout: "\x1b[33mStreamed:\x1b[0m complete",
      });
      onChunk({
        encoding: "json",
        accumulated: fullJson,
        received: fullJson.length,
        total: fullJson.length,
      });
      return { encoding: "json", content: fullJson };
    });
    fireEvent.click(screen.getByText(/加载完整内容/));
    await waitFor(() => {
      const updatedPres = container.querySelectorAll(".activity-well pre");
      const streamedPre = updatedPres[updatedPres.length - 1]!;
      expect(streamedPre.querySelector(".ansi-fg-yellow")?.textContent).toBe(
        "Streamed:",
      );
      expect(streamedPre.textContent).not.toContain("\\u001b");
      expect(streamedPre.textContent).toContain(
        '"stdout": "Streamed: complete"',
      );
    });
  });

  it("uses animated >_ terminal prompt while pending and static >_ once subagents or background commands complete", () => {
    const runningAgent: ToolActivity = {
      key: 1,
      type: "tool",
      name: "Agent",
      input: { description: "Finish etcd replay" },
      status: "pending",
    };
    const runningBgBash: ToolActivity = {
      key: 2,
      type: "tool",
      name: "Bash",
      background: true,
      input: {
        description: "Rebuild verifier:0.8.0",
        command: "docker build -t verifier:0.8.0 .",
        run_in_background: true,
      },
      status: "pending",
    };
    const doneAgent: ToolActivity = {
      key: 3,
      type: "tool",
      name: "Agent",
      input: { description: "Finish rocksdb replay" },
      status: "completed",
    };

    const { container, rerender } = render(
      <ToolGroup tools={[runningAgent, runningBgBash, doneAgent]} />,
    );
    const groupSummary = container.querySelector(".activity-group > summary")!;
    expect(
      groupSummary.querySelector(".activity-group-summary")?.textContent,
    ).toBe("正在后台运行 1 条命令并协同 2 个子智能体");
    expect(groupSummary.querySelector("svg.ui-terminal-prompt")).not.toBeNull();
    expect(
      groupSummary
        .querySelector("svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBeNull();

    const rows = container.querySelectorAll(".activity-row > summary");
    expect(rows).toHaveLength(3);
    expect(
      rows[0]
        ?.querySelector("svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBe("true");
    expect(
      rows[1]
        ?.querySelector("svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBe("true");
    expect(rows[1]?.querySelector(".activity-verb")?.textContent).toBe(
      "后台运行",
    );
    expect(rows[1]?.querySelector(".activity-status")?.textContent).toBe(
      "执行中",
    );
    // Completed subagent row renders static >_ without breathing animation
    expect(rows[2]?.querySelector("svg.ui-terminal-prompt")).not.toBeNull();
    expect(
      rows[2]
        ?.querySelector("svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBeNull();

    rerender(
      <ToolGroup
        tools={[
          { ...runningAgent, status: "completed" },
          { ...runningBgBash, status: "completed" },
          doneAgent,
        ]}
      />,
    );
    expect(
      container
        .querySelector(".activity-group > summary svg.ui-terminal-prompt")
        ?.getAttribute("data-animated"),
    ).toBeNull();
  });

  it("keeps a collapsed standalone pending ToolRow static and animates >_ only when expanded", () => {
    const singleRunningBash: ToolActivity = {
      key: 299,
      type: "tool",
      name: "Bash",
      input: { command: "cargo test --workspace" },
      status: "pending",
    };
    const { container } = render(<ToolRow tool={singleRunningBash} />);
    const details = container.querySelector(
      "details.activity-row",
    ) as HTMLDetailsElement;
    const icon = () =>
      container.querySelector(".activity-row > summary svg.ui-terminal-prompt");

    expect(icon()).not.toBeNull();
    expect(icon()?.getAttribute("data-animated")).toBeNull();

    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(icon()?.getAttribute("data-animated")).toBe("true");

    details.open = false;
    fireEvent(details, new Event("toggle"));
    expect(icon()?.getAttribute("data-animated")).toBeNull();
  });

  it("renders net confirmed DiffStat on settled ToolGroup headers while excluding unconfirmed edits", () => {
    const confirmedEdit: ToolActivity = {
      key: 301,
      type: "tool",
      name: "Edit",
      input: {
        file_path: "/repo/a.ts",
        old_string: "const a = 1;",
        new_string: "const a = 2;\nconst b = 3;",
      },
      output: "ok",
      status: "completed",
    };
    const unconfirmedEdit: ToolActivity = {
      key: 302,
      type: "tool",
      name: "Edit",
      input: {
        file_path: "/repo/b.ts",
        old_string: "x",
        new_string: "y\nz\nw",
      },
      status: "unconfirmed",
    };
    const failedBash: ToolActivity = {
      key: 303,
      type: "tool",
      name: "Bash",
      input: { command: "npm test" },
      output: "failed",
      status: "failed",
    };

    const { container } = render(
      <ToolGroup
        tools={[confirmedEdit, unconfirmedEdit, failedBash]}
        unrecovered
      />,
    );
    const summary = container.querySelector(".activity-group > summary")!;
    expect(summary.querySelector(".ui-diff-stat-add")?.textContent).toBe("+2");
    expect(summary.querySelector(".ui-diff-stat-del")?.textContent).toBe("-1");
    expect(summary.querySelector(".activity-status.failure")?.textContent).toBe(
      "失败",
    );
  });

  it("omits ToolGroup diff stat when sequential confirmed edits revert a file back to its original text", () => {
    const firstEdit: ToolActivity = {
      key: 401,
      type: "tool",
      name: "Edit",
      input: {
        file_path: "src/config.ts",
        old_string: "export const port = 3000;",
        new_string: "export const port = 8080;",
      },
      output: "ok",
      status: "completed",
    };
    const revertEdit: ToolActivity = {
      key: 402,
      type: "tool",
      name: "Edit",
      input: {
        file_path: "src/config.ts",
        old_string: "export const port = 8080;",
        new_string: "export const port = 3000;",
      },
      output: "ok",
      status: "completed",
    };

    const { container } = render(<ToolGroup tools={[firstEdit, revertEdit]} />);
    const summary = container.querySelector(".activity-group > summary")!;
    expect(summary.querySelector(".ui-diff-stat")).toBeNull();

    // Overwriting an existing file with `Write` omits fabricated `+N` on both `ToolGroup` and `ToolRow`
    const overwriteWrite: ToolActivity = {
      key: 403,
      type: "tool",
      name: "Write",
      input: {
        file_path: "src/config.ts",
        content: "line1\nline2\nline3\nline4",
      },
      output: "The file src/config.ts has been updated.",
      status: "completed",
    };
    const { container: writeContainer } = render(
      <ToolGroup tools={[overwriteWrite]} />,
    );
    expect(writeContainer.querySelector(".ui-diff-stat")).toBeNull();

    // Confirmed brand-new file creation (including POSIX trailing newline) displays exact `+4` rather than `+5`
    const createdWrite: ToolActivity = {
      ...overwriteWrite,
      key: 404,
      input: {
        file_path: "src/new-file.ts",
        content: "line1\nline2\nline3\nline4\n",
      },
      output: "File created successfully at: src/new-file.ts",
    };
    const { container: createdContainer } = render(
      <ToolGroup tools={[createdWrite]} />,
    );
    const groupSummaryStat = createdContainer.querySelector(
      ".activity-group > summary .ui-diff-stat",
    );
    expect(groupSummaryStat?.textContent).toContain("+4");
    expect(groupSummaryStat?.textContent).not.toContain("+5");
    expect(diffCodeLines(createdContainer)).toHaveLength(4);
  });
});
