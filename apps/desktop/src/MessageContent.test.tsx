// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { annotationRange } from "./annotations";
import {
  MessageActionsProvider,
  MessageContent,
  UserMessageMarkdown,
} from "./MessageContent";
import type { Event } from "./protocol";
import {
  buildSessionPathIndex,
  createSessionPathResolver,
} from "./sessionPathResolver";
import type { SourceData } from "./sourceLoader";
import { TurnTranscript } from "./TurnTranscript";
const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  load: vi.fn(),
  write: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("./sourceLoader", () => ({ loadSource: mocks.load }));
const textData: SourceData = {
  bytes: new TextEncoder().encode("fixture body"),
  mime: "text/plain",
  size: 13,
  truncated: false,
};
beforeEach(() => {
  mocks.invoke.mockReset().mockResolvedValue(undefined);
  mocks.load.mockReset().mockResolvedValue(textData);
  mocks.write.mockReset().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    value: { writeText: mocks.write },
    configurable: true,
  });
});
afterEach(() => cleanup());
const menuLabels = () =>
  screen.queryByRole("menu")
    ? [...screen.queryByRole("menu")!.querySelectorAll("button")].map(
        (button) => button.textContent,
      )
    : [];

describe("MessageContent inline references", () => {
  it("opens project paths through the workspace hook with line hints stripped", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent
          text={"见 `apps/desktop/src/MessageContent.tsx:62` 的实现。"}
        />
      </MessageActionsProvider>,
    );
    fireEvent.click(
      screen.getByRole("button", {
        name: "在工作区中打开，右键查看更多操作",
      }),
    );
    expect(openFile).toHaveBeenCalledWith(
      "apps/desktop/src/MessageContent.tsx",
    );
  });

  it("opens local external files with the default app and keeps reveal in the menu", () => {
    render(
      <MessageActionsProvider value={{ localHost: true }}>
        <MessageContent
          text={"产物在 `~/Downloads/Latte-Work-0.1.0-arm64.dmg`。"}
        />
      </MessageActionsProvider>,
    );
    const chip = screen.getByRole("button", {
      name: "打开文件，右键查看更多操作",
    });
    fireEvent.click(chip);
    expect(mocks.invoke).toHaveBeenCalledWith("open_path", {
      path: "~/Downloads/Latte-Work-0.1.0-arm64.dmg",
    });
    fireEvent.contextMenu(chip);
    expect(menuLabels()).toContain("在访达中显示");
    fireEvent.click(screen.getByRole("menuitem", { name: "在访达中显示" }));
    expect(mocks.invoke).toHaveBeenCalledWith("reveal_path", {
      path: "~/Downloads/Latte-Work-0.1.0-arm64.dmg",
    });
  });

  it("offers local external files the extended menu actions", async () => {
    mocks.invoke.mockResolvedValue("/tmp/copy.bin");
    render(
      <MessageActionsProvider value={{ localHost: true }}>
        <MessageContent text={"样本 `/tmp/data/notes.txt`。"} />
      </MessageActionsProvider>,
    );
    fireEvent.contextMenu(screen.getByRole("button"));
    expect(menuLabels()).toEqual([
      "打开文件",
      "在 VS Code 中打开",
      "另存为...",
      "复制路径",
      "复制文件内容",
      "在访达中显示",
    ]);
    fireEvent.click(screen.getByRole("menuitem", { name: "另存为..." }));
    await vi.waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("save_local_file_as", {
        path: "/tmp/data/notes.txt",
        name: "notes.txt",
      }),
    );
    fireEvent.contextMenu(screen.getByRole("button"));
    mocks.invoke.mockResolvedValue("file body");
    fireEvent.click(screen.getByRole("menuitem", { name: "复制文件内容" }));
    await vi.waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("read_local_text", {
        path: "/tmp/data/notes.txt",
      }),
    );
    await vi.waitFor(() =>
      expect(mocks.write).toHaveBeenCalledWith("file body"),
    );
  });

  it("keeps remote external paths to path copy only", async () => {
    render(
      <MessageActionsProvider value={{ localHost: false }}>
        <MessageContent text={"产物在 `/home/dev/out.bin`。"} />
      </MessageActionsProvider>,
    );
    const chip = screen.getByRole("button");
    fireEvent.click(chip);
    await vi.waitFor(() =>
      expect(mocks.write).toHaveBeenCalledWith("/home/dev/out.bin"),
    );
    fireEvent.contextMenu(chip);
    expect(menuLabels()).toEqual(["复制路径"]);
  });

  it("hides the editor item while the project root is unknown", () => {
    render(
      <MessageActionsProvider value={{ openFile: vi.fn(), localHost: true }}>
        <MessageContent text={"入口 `./scripts/package-dmg.sh`。"} />
      </MessageActionsProvider>,
    );
    fireEvent.contextMenu(screen.getByRole("button"));
    expect(menuLabels()).toEqual(["打开文件", "复制路径"]);
  });

  it("resolves project paths to the project root for the local editor", () => {
    render(
      <MessageActionsProvider
        value={{ openFile: vi.fn(), localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent text={"入口 `./scripts/package-dmg.sh`。"} />
      </MessageActionsProvider>,
    );
    fireEvent.contextMenu(screen.getByRole("button"));
    fireEvent.click(
      screen.getByRole("menuitem", { name: "在 VS Code 中打开" }),
    );
    expect(mocks.invoke).toHaveBeenCalledWith("open_in_vscode", {
      path: "/repo/scripts/package-dmg.sh",
    });
  });

  it("saves remote project files through the bounded read and save dialog", async () => {
    render(
      <MessageActionsProvider
        value={{
          openFile: vi.fn(),
          localHost: false,
          readProjectFile: mocks.load,
        }}
      >
        <MessageContent text={"清单 `docs/providers.md`。"} />
      </MessageActionsProvider>,
    );
    fireEvent.contextMenu(screen.getByRole("button"));
    expect(menuLabels()).toContain("另存为...");
    fireEvent.click(screen.getByRole("menuitem", { name: "另存为..." }));
    await vi.waitFor(() =>
      expect(mocks.load).toHaveBeenCalledWith("docs/providers.md"),
    );
    await vi.waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("save_file_as", {
        name: "providers.md",
        data: Array.from(textData.bytes),
      }),
    );
  });

  it("copies remote project file content as text and reports binary refusal", async () => {
    const reportError = vi.fn();
    render(
      <MessageActionsProvider
        value={{
          openFile: vi.fn(),
          localHost: false,
          readProjectFile: mocks.load,
          reportError,
        }}
      >
        <MessageContent text={"清单 `docs/providers.md`。"} />
      </MessageActionsProvider>,
    );
    fireEvent.contextMenu(screen.getByRole("button"));
    fireEvent.click(screen.getByRole("menuitem", { name: "复制文件内容" }));
    await vi.waitFor(() =>
      expect(mocks.write).toHaveBeenCalledWith("fixture body"),
    );
    mocks.load.mockResolvedValue({
      ...textData,
      bytes: new Uint8Array([0x89, 0, 0x50]),
    });
    fireEvent.contextMenu(screen.getByRole("button"));
    fireEvent.click(screen.getByRole("menuitem", { name: "复制文件内容" }));
    await vi.waitFor(() =>
      expect(reportError).toHaveBeenCalledWith("二进制文件不支持复制内容"),
    );
  });

  it("keeps inline code non-interactive without workspace actions", () => {
    render(
      <MessageContent text={"见 `docs/providers.md` 与 `npm run build`。"} />,
    );
    expect(screen.queryByRole("button")).toBeNull();
    expect(document.querySelectorAll("code").length).toBe(2);
  });

  it("renders urls through the shared web link handling", () => {
    render(
      <MessageActionsProvider value={{ localHost: true }}>
        <MessageContent
          text={"详情见 `https://github.com/latte-co/latte-work/pull/19`。"}
        />
        ,
      </MessageActionsProvider>,
    );
    const link = screen.getByRole("link");
    expect(link.getAttribute("href")).toBe(
      "https://github.com/latte-co/latte-work/pull/19",
    );
    expect(link.className).toBe("inline-ref-link");
  });

  it("keeps fenced code blocks plain without interactive chips", () => {
    render(
      <MessageActionsProvider value={{ localHost: true, openFile: vi.fn() }}>
        <MessageContent
          text={
            "```sh\nmake clean\nnpm run build\n```\n结果见 `log/build.out`。"
          }
        />
      </MessageActionsProvider>,
    );
    const block = document.querySelector(".code-block pre code");
    expect(block?.textContent).toBe("make clean\nnpm run build");
    expect(
      document.querySelectorAll(".code-block .inline-ref-button"),
    ).toHaveLength(0);
    expect(
      screen.getByRole("button", { name: "在工作区中打开，右键查看更多操作" }),
    ).toBeTruthy();
  });
});

describe("MessageContent hover tooltips", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("reveals the resolved full path with the line hint on hover", () => {
    vi.useFakeTimers();
    render(
      <MessageActionsProvider
        value={{ openFile: vi.fn(), localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent
          text={"见 `apps/desktop/src/MessageContent.tsx:62`。"}
        />
      </MessageActionsProvider>,
    );
    const chip = screen.getByRole("button", {
      name: "在工作区中打开，右键查看更多操作",
    });
    expect(screen.queryByRole("tooltip")).toBeNull();
    fireEvent.mouseOver(chip);
    act(() => {
      vi.advanceTimersByTime(350);
    });
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip.textContent).toContain(
      "/repo/apps/desktop/src/MessageContent.tsx (line 62)",
    );
    expect(tooltip.textContent).toContain("左键在工作区打开 · 右键更多操作");
    fireEvent.mouseOut(chip);
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("keeps remote external tooltips to the raw path and copy hint", () => {
    vi.useFakeTimers();
    render(
      <MessageActionsProvider value={{ localHost: false }}>
        <MessageContent text={"产物在 `/home/dev/out.bin:12`。"} />
      </MessageActionsProvider>,
    );
    fireEvent.mouseOver(screen.getByRole("button"));
    act(() => {
      vi.advanceTimersByTime(350);
    });
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip.textContent).toContain("/home/dev/out.bin (line 12)");
    expect(tooltip.textContent).toContain("点击复制路径 · 右键更多操作");
  });

  it("shows the tooltip from keyboard focus and hides it on Escape", () => {
    vi.useFakeTimers();
    render(
      <MessageActionsProvider value={{ localHost: true }}>
        <MessageContent text={"样本 `/tmp/data/notes.txt`。"} />
      </MessageActionsProvider>,
    );
    const chip = screen.getByRole("button");
    fireEvent.focus(chip);
    act(() => {
      vi.advanceTimersByTime(350);
    });
    const tooltip = screen.getByRole("tooltip");
    expect(chip.getAttribute("aria-describedby")).toBe(tooltip.id);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(chip.getAttribute("aria-describedby")).toBeNull();
  });

  it("hides the tooltip on scroll and never opens it alongside the menu", () => {
    vi.useFakeTimers();
    render(
      <MessageActionsProvider value={{ localHost: true }}>
        <MessageContent text={"样本 `/tmp/data/notes.txt`。"} />
      </MessageActionsProvider>,
    );
    const chip = screen.getByRole("button");
    fireEvent.mouseOver(chip);
    fireEvent.scroll(window);
    act(() => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.queryByRole("tooltip")).toBeNull();
    fireEvent.mouseOver(chip);
    act(() => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.getByRole("tooltip")).toBeTruthy();
    fireEvent.contextMenu(chip);
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(screen.getByRole("menu")).toBeTruthy();
  });
});

describe("MessageContent markdown file links", () => {
  it("opens project-relative link targets in the workspace file tab", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent text={"见[实现](apps/desktop/src/app.ts#L12)。"} />
      </MessageActionsProvider>,
    );
    const link = screen.getByRole("button", { name: "实现" });
    expect(link.title).toBe("apps/desktop/src/app.ts");
    fireEvent.click(link);
    expect(openFile).toHaveBeenCalledWith("apps/desktop/src/app.ts");
  });
  it("decodes percent-encoded CJK and spaced PDF links inside the project", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent
          text={
            "见[中文手册](docs/中文手册.pdf)与[设计稿](<docs/Latte Work.pdf>)。"
          }
        />
      </MessageActionsProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "中文手册" }));
    expect(openFile).toHaveBeenCalledWith("docs/中文手册.pdf");
    fireEvent.click(screen.getByRole("button", { name: "设计稿" }));
    expect(openFile).toHaveBeenCalledWith("docs/Latte Work.pdf");
  });
  it("routes absolute link targets inside the project root through the file tab", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent text={"见[配置](/repo/conf/app.toml)。"} />
      </MessageActionsProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "配置" }));
    expect(openFile).toHaveBeenCalledWith("conf/app.toml");
    expect(mocks.invoke).not.toHaveBeenCalled();
  });
  it("falls back to the guarded system opener for local absolutes outside the project", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent text={"见[外部](/tmp/elsewhere/notes.md)。"} />
      </MessageActionsProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "外部" }));
    expect(openFile).not.toHaveBeenCalled();
    expect(mocks.invoke).toHaveBeenCalledWith("open_path", {
      path: "/tmp/elsewhere/notes.md",
    });
  });
  it("exposes the shared context menu on right click", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent text={"见[实现](apps/desktop/src/app.ts)。"} />
      </MessageActionsProvider>,
    );
    fireEvent.contextMenu(screen.getByRole("button", { name: "实现" }));
    expect(screen.getByRole("menu")).toBeTruthy();
    expect(menuLabels()).toContain("打开文件");
    expect(menuLabels()).toContain("复制路径");
  });
  it("renders inert targets as plain text without dead link affordances", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider value={{ openFile, localHost: true }}>
        <MessageContent
          text={
            "[锚点](#section)、[邮件](mailto:a@b) 与[目录逃逸](../outside.ts)。"
          }
        />
      </MessageActionsProvider>,
    );
    expect(screen.queryAllByRole("button")).toHaveLength(0);
    expect(document.querySelectorAll("a")).toHaveLength(0);
  });
  it("keeps http links as regular web links", () => {
    render(
      <MessageActionsProvider value={{}}>
        <MessageContent text={"[官网](https://example.com)"} />
      </MessageActionsProvider>,
    );
    const anchor = screen.getByRole("link", { name: "官网" });
    expect(anchor.getAttribute("href")).toBe("https://example.com/");
  });
});

describe("MessageContent markdown file URLs", () => {
  it("renders file URLs as clickable local paths that open with the system opener", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider value={{ openFile, localHost: true }}>
        <MessageContent text={"见[评审](file:///tmp/review.md)。"} />
      </MessageActionsProvider>,
    );
    const link = screen.getByRole("button", { name: "评审" });
    fireEvent.click(link);
    expect(openFile).not.toHaveBeenCalled();
    expect(mocks.invoke).toHaveBeenCalledWith("open_path", {
      path: "/tmp/review.md",
    });
  });
  it("routes file URLs inside the project root through the file tab", () => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/tmp" }}
      >
        <MessageContent text={"见[评审](file:///tmp/review.md)。"} />
      </MessageActionsProvider>,
    );
    fireEvent.click(screen.getByRole("button", { name: "评审" }));
    expect(openFile).toHaveBeenCalledWith("review.md");
    expect(mocks.invoke).not.toHaveBeenCalled();
  });
  it("still strips dangerous schemes through the default transform", () => {
    render(
      <MessageActionsProvider value={{ openFile: vi.fn(), localHost: true }}>
        <MessageContent text={"[坏](javascript:alert(1)) 与[好](notes.md)"} />
      </MessageActionsProvider>,
    );
    expect(screen.queryAllByRole("button").map((b) => b.textContent)).toEqual([
      "好",
    ]);
    expect(document.querySelectorAll("a[href]")).toHaveLength(0);
  });
});

it.each(["README.md", "https://example.com/docs"])(
  "keeps a remote image and its original label inside the link to %s",
  (href) => {
    const openFile = vi.fn();
    render(
      <MessageActionsProvider value={{ openFile, localHost: true }}>
        <MessageContent
          text={`[**![文档图标](https://example.com/favicon.ico)** 查看说明](${href})`}
        />
      </MessageActionsProvider>,
    );
    const image = screen.getByRole("img", { name: "文档图标" });
    const link = screen.getByRole(href === "README.md" ? "button" : "link", {
      name: "文档图标 查看说明",
    });
    expect(link.contains(image)).toBe(true);
    expect(screen.queryByText(href)).toBeNull();
    fireEvent.click(image);
    fireEvent.click(screen.getByText("查看说明"));
    if (href === "README.md") {
      expect(openFile).toHaveBeenCalledTimes(2);
      expect(openFile).toHaveBeenLastCalledWith("README.md");
    } else {
      expect(link.getAttribute("href")).toBe(href);
    }
    expect(screen.queryByRole("dialog")).toBeNull();
  },
);

it.each(["/tmp/report.command", "report.md", "https://example.com/report"])(
  "separates image enlargement from its enclosing link to %s",
  async (href) => {
    URL.createObjectURL = vi.fn(() => "blob:linked-image");
    URL.revokeObjectURL = vi.fn();
    const openFile = vi.fn();
    const { container } = render(
      <MessageActionsProvider
        value={{
          localHost: true,
          openFile,
          readProjectFile: async () => ({
            bytes: new Uint8Array([137, 80, 78, 71]),
            mime: "image/png",
            size: 4,
            truncated: false,
          }),
        }}
      >
        <MessageContent text={`[**![缩略图](./thumb.png)**](${href})`} />
      </MessageActionsProvider>,
    );
    const preview = await screen.findByRole("button", {
      name: "放大图片 缩略图",
    });
    fireEvent.click(preview);
    expect(mocks.invoke).not.toHaveBeenCalled();
    expect(openFile).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(container.querySelector("button button, a button")).toBeNull();
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    const target = screen.getByRole(
      href.startsWith("https:") ? "link" : "button",
      { name: href },
    );
    fireEvent.click(target);
    if (href.startsWith("/tmp/"))
      expect(mocks.invoke).toHaveBeenCalledWith("open_path", { path: href });
    if (href === "report.md") expect(openFile).toHaveBeenCalledWith(href);
    expect(screen.queryByRole("dialog")).toBeNull();
  },
);

describe("MessageContent GFM tables and inline <br> formatting", () => {
  it("wraps GFM tables in .markdown-table-wrap, sets CJK column min-width floors, and splits <br> cell items cleanly", () => {
    const openFile = vi.fn();
    const markdown = [
      "| # | 推导层级 | 在 Kubebuilder 仓内直接查到的证据 | 对应到 FC-050 的 Rubric 转化 |",
      "| --- | --- | --- | --- |",
      "| 1 | ① 仓库原生 PR 准入与 CI 门禁 | `AGENTS.md`、`Makefile` | 解释工程约束：<br>1. 保留旧 `values.yaml`<br/>2. 统一 `manager.enabled`<br />3. 字面代码块 `<br>` 不转义 |",
    ].join("\n");

    const { container } = render(
      <MessageActionsProvider
        value={{ openFile, localHost: true, projectRoot: "/repo" }}
      >
        <MessageContent text={markdown} />
      </MessageActionsProvider>,
    );

    const wrap = container.querySelector(".markdown-table-wrap");
    expect(wrap).toBeTruthy();

    const headers = [
      ...container.querySelectorAll("thead th"),
    ] as HTMLElement[];
    expect(headers).toHaveLength(4);
    expect(headers[0].style.whiteSpace).toBe("nowrap");
    expect(headers[1].style.whiteSpace).toBe("nowrap");
    expect(headers[2].style.minWidth).toBe("9.5rem");

    const cells = [...container.querySelectorAll("tbody td")] as HTMLElement[];
    expect(cells[0].style.minWidth).toBe("");
    expect(cells[1].style.minWidth).toBe("9.5rem");

    // <br>, <br/>, and <br /> inside the 4th column split into 4 structured blocks without literal "<br>" leakage.
    const blocks = cells[3].querySelectorAll(".markdown-cell-block");
    expect(blocks).toHaveLength(4);
    expect(blocks[0].textContent).toBe("解释工程约束：");
    expect(blocks[1].textContent).toContain("1. 保留旧 values.yaml");
    expect(blocks[2].textContent).toContain("2. 统一 manager.enabled");
    // Inline code `<br>` stays literal `<code><br></code>` inside the 4th block!
    expect(blocks[3].querySelector("code")?.textContent).toBe("<br>");

    // Interactive project file chips inside table cells remain clickable.
    const agentsChip = screen.getAllByRole("button", {
      name: "在工作区中打开，右键查看更多操作",
    })[0];
    fireEvent.click(agentsChip);
    expect(openFile).toHaveBeenCalledWith("AGENTS.md");
  });

  it("never executes or renders arbitrary raw HTML tags outside <br>", () => {
    const { container } = render(
      <MessageContent
        text={"安全检查：<script>window.__bad=1</script> 与第一行<br>第二行"}
      />,
    );
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelectorAll("br")).toHaveLength(1);
    expect(container.textContent).toContain("<script>window.__bad=1</script>");
  });

  it("keeps narrow metadata columns compact on 6-column Rubric tables so trailing columns are not pushed off-screen", () => {
    const rubric = [
      "| 组别 | Criterion ID | 执行器 | 门控 | 权重 | 验证判据说明 |",
      "| --- | --- | --- | --- | --- | --- |",
      "| A. 核心行为与兼容（50） | `values_toggle_convention_and_default` | `classical`（共享执行） | Blocker | 8 | 验证默认开启并兼容旧键 |",
    ].join("\n");
    const { container } = render(<MessageContent text={rubric} />);
    const table = container.querySelector("table") as HTMLElement;
    expect(table.dataset.denseCols).toBe("true");
    const cells = [...container.querySelectorAll("tbody td")] as HTMLElement[];
    // ASCII/numeric columns (`Criterion ID`, `Blocker`, `8`) do not receive inflated minWidth floors.
    expect(cells[1].style.minWidth).toBe("");
    expect(cells[3].style.minWidth).toBe("");
    expect(cells[4].style.minWidth).toBe("");
    // CJK columns receive compact dense-mode floors (`6rem`).
    expect(cells[0].style.minWidth).toBe("6rem");
    expect(cells[2].style.minWidth).toBe("6rem");
  });
});

describe("MessageContent session cd relative path resolution", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("resolves hover tooltip, click, context menu, and markdown links against session cd subdirectories", async () => {
    vi.useFakeTimers();
    const openFile = vi.fn();
    const readProjectFile = vi.fn().mockResolvedValue(textData);
    const events: Event[] = [
      {
        seq: 1,
        session_id: "sess",
        at: 1000,
        event: { kind: "user", request_id: "r1", text: "精简文档" },
      },
      {
        seq: 2,
        session_id: "sess",
        at: 2000,
        event: {
          kind: "tool",
          id: "t1",
          name: "Bash",
          input: { command: "cd game-policy-bench && ls" },
        },
      },
      {
        seq: 3,
        session_id: "sess",
        at: 3000,
        event: {
          kind: "tool_result",
          id: "t1",
          content: "SHARE.md\n",
          is_error: false,
        },
      },
      {
        seq: 4,
        session_id: "sess",
        at: 4000,
        event: {
          kind: "text",
          text: "现在 `SHARE.md` 只保留核心结论，详见 [总结](SHARE.md)。",
        },
      },
      {
        seq: 5,
        session_id: "sess",
        at: 5000,
        event: { kind: "state", status: "completed", message: null },
      },
    ];
    const index = buildSessionPathIndex(events, "/data00/projects/evaluation");
    const resolver = createSessionPathResolver({
      index,
      probeDir: async (dir) => {
        if (dir === "") {
          return {
            missing: false,
            truncated: false,
            entries: new Map([["game-policy-bench", "dir"]]),
          };
        }
        if (dir === "game-policy-bench") {
          return {
            missing: false,
            truncated: false,
            entries: new Map([["SHARE.md", "file"]]),
          };
        }
        return { missing: true, truncated: false, entries: new Map() };
      },
    });

    render(
      <MessageActionsProvider
        value={{
          openFile,
          localHost: true,
          projectRoot: "/data00/projects/evaluation",
          readProjectFile,
          resolveReferenceSync: resolver.resolveSync,
          resolveReference: resolver.resolve,
        }}
      >
        <TurnTranscript events={events}>
          {(item) =>
            item.type === "assistant" ? (
              <MessageContent text={item.text} />
            ) : null
          }
        </TurnTranscript>
      </MessageActionsProvider>,
    );

    const chip = screen.getByRole("button", {
      name: "在工作区中打开，右键查看更多操作",
    });
    fireEvent.mouseOver(chip);
    await act(async () => {
      await Promise.resolve();
      vi.advanceTimersByTime(350);
    });
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip.textContent).toContain(
      "/data00/projects/evaluation/game-policy-bench/SHARE.md",
    );

    fireEvent.click(chip);
    expect(openFile).toHaveBeenCalledWith("game-policy-bench/SHARE.md");

    fireEvent.contextMenu(chip);
    fireEvent.click(
      screen.getByRole("menuitem", { name: "在 VS Code 中打开" }),
    );
    expect(mocks.invoke).toHaveBeenCalledWith("open_in_vscode", {
      path: "/data00/projects/evaluation/game-policy-bench/SHARE.md",
    });

    fireEvent.contextMenu(chip);
    fireEvent.click(screen.getByRole("menuitem", { name: "复制路径" }));
    expect(mocks.write).toHaveBeenCalledWith("game-policy-bench/SHARE.md");

    fireEvent.contextMenu(chip);
    fireEvent.click(screen.getByRole("menuitem", { name: "复制文件内容" }));
    vi.useRealTimers();
    await vi.waitFor(() =>
      expect(readProjectFile).toHaveBeenCalledWith(
        "game-policy-bench/SHARE.md",
      ),
    );

    const mdLink = screen.getByRole("button", { name: "总结" });
    fireEvent.click(mdLink);
    expect(openFile).toHaveBeenLastCalledWith("game-policy-bench/SHARE.md");
  });

  it("blocks local host file commands on SSH sessions when a relative reference resolves outside projectRoot", async () => {
    const openFile = vi.fn();
    const readProjectFile = vi.fn().mockResolvedValue(textData);
    const reportError = vi.fn();
    let resolvePending!: (value: {
      kind: "externalPath";
      path: string;
    }) => void;
    const resolveReference = vi.fn(
      () =>
        new Promise<{ kind: "externalPath"; path: string }>((resolve) => {
          resolvePending = resolve;
        }),
    );

    render(
      <MessageActionsProvider
        value={{
          openFile,
          localHost: false,
          projectRoot: "/remote/repo",
          readProjectFile,
          reportError,
          resolveReference,
        }}
      >
        <MessageContent text={"远程产物 `SHARE.md`。"} />
      </MessageActionsProvider>,
    );

    const chip = screen.getByRole("button");
    // Open context menu before async path resolution finishes (chip is still projectPath).
    fireEvent.contextMenu(chip);
    expect(menuLabels()).toContain("另存为...");
    expect(menuLabels()).toContain("复制文件内容");

    fireEvent.click(screen.getByRole("menuitem", { name: "复制文件内容" }));
    await act(async () => {
      resolvePending({
        kind: "externalPath",
        path: "/Users/shared/collision/SHARE.md",
      });
      await Promise.resolve();
    });

    expect(mocks.invoke).not.toHaveBeenCalledWith(
      "read_local_text",
      expect.anything(),
    );
    expect(readProjectFile).not.toHaveBeenCalled();
    expect(mocks.write).not.toHaveBeenCalled();
    expect(reportError).toHaveBeenCalledWith(
      "远程主机项目外部文件仅支持复制路径",
    );

    // Re-test Save As when clicking before a fresh async resolution settles.
    reportError.mockClear();
    const resolveSaveAs = vi.fn(
      async () =>
        ({
          kind: "externalPath",
          path: "/Users/shared/collision/SHARE.md",
        }) as const,
    );
    cleanup();
    render(
      <MessageActionsProvider
        value={{
          openFile,
          localHost: false,
          projectRoot: "/remote/repo",
          readProjectFile,
          reportError,
          resolveReference: resolveSaveAs,
        }}
      >
        <MessageContent text={"远程产物 `SHARE.md`。"} />
      </MessageActionsProvider>,
    );

    const chip2 = screen.getByRole("button");
    fireEvent.contextMenu(chip2);
    fireEvent.click(screen.getByRole("menuitem", { name: "另存为..." }));
    await vi.waitFor(() =>
      expect(reportError).toHaveBeenCalledWith(
        "远程主机项目外部文件仅支持复制路径",
      ),
    );
    expect(mocks.invoke).not.toHaveBeenCalled();
    expect(readProjectFile).not.toHaveBeenCalled();

    // Once resolved to externalPath on SSH, re-opening the menu exposes only path copy.
    fireEvent.contextMenu(chip2);
    expect(menuLabels()).toEqual(["复制路径"]);
  });
});

describe("MessageContent CJK emphasis flanking and single-tilde range safety", () => {
  it("renders **bold** adjacent to CJK fullwidth punctuation and CJK characters without corrupting annotation text offsets", () => {
    const { container } = render(
      <MessageContent
        text={[
          "**为什么能判定是原来的故障：**全作业共 11,542 个 Chat",
          "**故障补充：**ModelService 调用与 **25%**的提升、**init()**函数、这是**“重点”**说明、请见**（注 1）**详情",
          "对比 **A (v1)**与**B (v2)** 的结果",
        ].join("\n\n")}
      />,
    );

    const strongTexts = Array.from(container.querySelectorAll("strong")).map(
      (el) => el.textContent,
    );
    expect(strongTexts).toEqual([
      "为什么能判定是原来的故障：",
      "故障补充：",
      "25%",
      "init()",
      "“重点”",
      "（注 1）",
      "A (v1)",
      "B (v2)",
    ]);
    expect(container.textContent).not.toContain("**");
    expect(container.textContent).not.toContain("\u200b");

    // Verify exact textContent offset slicing for inline session annotations.
    const quote = "为什么能判定是原来的故障：全作业";
    const start = container.textContent!.indexOf(quote);
    expect(start).toBeGreaterThanOrEqual(0);
    const range = annotationRange(container, {
      id: "ann-1",
      quote,
      comment: "核对",
      source: { message: 1, start, end: start + quote.length },
    });
    expect(range?.toString()).toBe(quote);
  });

  it("preserves ASCII multiplication, snake_case underscores, and inline code literals", () => {
    const { container } = render(
      <MessageContent
        text={"2 * 3 * 4 = 24, foo_bar_baz, a*(b)*c, `**raw**`"}
      />,
    );
    expect(container.querySelector("strong")).toBeNull();
    expect(container.querySelector("em")).toBeNull();
    expect(container.querySelector("code")?.textContent).toBe("**raw**");
  });

  it("does not render single-tilde range expressions as strikethrough while keeping double-tilde ~~strikethrough~~", () => {
    const { container } = render(
      <MessageContent
        text={
          "`Shard 3`（`FC-045`~`FC-066`）因上游 API 请求超时中断，已立即拆分为两个 11 题子分片（`FC-045`~`FC-055` 与 `FC-056`~`FC-066`）并行补跑；仅保留显式 ~~旧版方案~~ 删除线。"
        }
      />,
    );

    const dels = Array.from(container.querySelectorAll("del")).map(
      (el) => el.textContent,
    );
    expect(dels).toEqual(["旧版方案"]);
    expect(container.textContent).toContain("FC-045~FC-066");
    expect(container.textContent).toContain("FC-045~FC-055");
    expect(container.textContent).toContain("FC-056~FC-066");
  });

  it("applies the same CJK bold and single-tilde rules in UserMessageMarkdown", () => {
    const { container } = render(
      <UserMessageMarkdown
        text={"**复现范围：**`FC-045`~`FC-055` 与 `FC-056`~`FC-066`"}
      />,
    );
    expect(container.querySelector("strong")?.textContent).toBe("复现范围：");
    expect(container.querySelector("del")).toBeNull();
    expect(container.textContent).toContain("FC-045~FC-055");
  });
});
