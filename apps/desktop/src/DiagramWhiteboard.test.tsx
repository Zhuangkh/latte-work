// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { APPEARANCE_EVENT } from "./appearance";
import { annotationRange, type Annotation } from "./annotations";
import { isAsciiDiagram, renderAsciiDiagramSvg } from "./asciiDiagram";
import {
  __setMermaidLoaderForTests,
  renderMermaidSvg,
  sanitizeSvgMarkup,
} from "./mermaidDiagram";
import { MessageContent } from "./MessageContent";

afterEach(() => {
  cleanup();
  __setMermaidLoaderForTests(null);
});

const PROXY_CJK_DIAGRAM = [
  "    ┌──────────────────────────┐     ┌──────────────────────────┐",
  "    │ 独占 --data-dir (≤32MiB) │     │ 缓存 Placement Map/Lease │",
  "    └─────────────┬────────────┘     └─────────────┬────────────┘",
  "                  │                                │",
  "  ════════════════╪════════════════════════════════╪══════════════════",
  "                  ▼                                ▼",
  "        ┌──────────────────────────────────────────────────────┐",
  "        │   Verifier Transparent Network & Fault Injection Proxy │",
  "        │  - 记录全部控制面/数据面字节量、请求计数、并发度与耗时分布      │",
  "        │  - 精准拦截：挂起/放行单条写请求(Fencing)、半条带写中断(WriteHole)│",
  "        │  - 故障注入：节点/Rack 级网络分区、延迟抖动、连接截断           │",
  "        └──────┬─────────────┬─────────────┬─────────────┬─────┘",
  "               ▼             ▼             ▼             ▼",
  "         [Storage Node 1] [Storage Node 2] ... [Storage Node N] (N = 6..9, 跨 3 Rack)",
  "         每节点独占 --data-dir (独立磁盘容量记账 + Verifier 可离线注入 Bit-rot)",
].join("\n");

describe("asciiDiagram parser & vector SVG renderer", () => {
  it("recognizes mixed CJK/ASCII architecture diagrams with ragged right borders while ignoring directory trees and source code", () => {
    expect(isAsciiDiagram(PROXY_CJK_DIAGRAM, "text")).toBe(true);
    expect(isAsciiDiagram(PROXY_CJK_DIAGRAM, "")).toBe(true);
    expect(isAsciiDiagram(PROXY_CJK_DIAGRAM, "typescript")).toBe(false);

    const directoryTree = [
      "continue/",
      "├── apps/desktop/",
      "│   ├── src/App.tsx",
      "│   └── package.json",
      "└── Cargo.toml",
    ].join("\n");
    expect(isAsciiDiagram(directoryTree, "text")).toBe(false);

    const result = renderAsciiDiagramSvg(PROXY_CJK_DIAGRAM);
    expect(result.boxCount).toBe(3);
    expect(result.svg).toContain(
      "Verifier Transparent Network &amp; Fault Injection Proxy",
    );
    expect(result.svg).toContain("独占 --data-dir (≤32MiB)");
    expect(result.svg).toContain("Storage Node 1");
    expect(result.svg).toContain('class="dg-chip"');
    expect(result.svg).toContain('class="dg-arrow"');
  });

  it("supports nested container boxes enclosing child service cards", () => {
    const nested = [
      "┌──────────────────────────────────────────┐",
      "│ Control Plane Cluster                    │",
      "│  ┌────────────┐        ┌────────────┐    │",
      "│  │  Leader    │───────►│  Follower  │    │",
      "│  └────────────┘        └────────────┘    │",
      "└──────────────────────────────────────────┘",
    ].join("\n");
    expect(isAsciiDiagram(nested, "text")).toBe(true);
    const rendered = renderAsciiDiagramSvg(nested);
    expect(rendered.boxCount).toBe(3);
    expect(rendered.svg).toContain('class="dg-container"');
    expect(rendered.svg).toContain("Control Plane Cluster");
    expect(rendered.svg).toContain("Leader");
    expect(rendered.svg).toContain("Follower");
  });
});

describe("mermaidDiagram sanitizer", () => {
  it("strips scripts, foreignObject, inline event handlers, and external hrefs while extracting intrinsic viewBox bounds", () => {
    const dirty = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 520 280" width="100%" style="max-width: 520px" onload="alert(1)">
      <script>alert("xss")</script>
      <foreignObject><body xmlns="http://www.w3.org/1999/xhtml"><div onclick="evil()">bad</div></body></foreignObject>
      <a href="javascript:alert(1)"><rect width="100" height="40" onmouseover="steal()" /></a>
      <use href="#node-shape" />
      <text x="20" y="24">Safe Node</text>
    </svg>`;
    const clean = sanitizeSvgMarkup(dirty);
    expect(clean.width).toBe(520);
    expect(clean.height).toBe(280);
    expect(clean.svg).not.toContain("<script");
    expect(clean.svg).not.toContain("foreignObject");
    expect(clean.svg).not.toContain("onload");
    expect(clean.svg).not.toContain("onmouseover");
    expect(clean.svg).not.toContain("javascript:");
    expect(clean.svg).toContain('href="#node-shape"');
    expect(clean.svg).toContain("Safe Node");
  });

  it("renders visible SVG text labels without foreignObject across flowchart, class, state, and requirement diagrams using real Mermaid", async () => {
    // jsdom lacks SVGElement.getBBox; polyfill deterministic text/shape metrics so real Mermaid 12.4 lays out SVG <text> nodes.
    const svgProto = SVGElement.prototype as SVGElement & {
      getBBox?: () => { x: number; y: number; width: number; height: number };
      getComputedTextLength?: () => number;
    };
    const origGetBBox = svgProto.getBBox;
    const origTextLen = svgProto.getComputedTextLength;
    svgProto.getBBox = function (this: SVGElement) {
      const len = (this.textContent ?? "").length;
      return { x: 0, y: 0, width: Math.max(40, len * 8), height: 20 };
    };
    svgProto.getComputedTextLength = function (this: SVGElement) {
      return Math.max(24, (this.textContent ?? "").length * 8);
    };

    try {
      const cases: Array<{ name: string; source: string; labels: string[] }> = [
        {
          name: "flowchart",
          source: "flowchart LR\n  Desktop --> Service",
          labels: ["Desktop", "Service"],
        },
        {
          name: "classDiagram",
          source: "classDiagram\n  class OrderService {\n    +submit()\n  }",
          labels: ["OrderService"],
        },
        {
          name: "stateDiagram-v2",
          source:
            "stateDiagram-v2\n  [*] --> ActiveState\n  ActiveState --> [*]",
          labels: ["ActiveState"],
        },
        {
          name: "requirementDiagram",
          source:
            "requirementDiagram\n  requirement SafetyGate {\n    id: 1\n    text: Verify close\n    risk: high\n    verifymethod: test\n  }",
          labels: ["SafetyGate"],
        },
      ];

      for (const item of cases) {
        const rendered = await renderMermaidSvg(item.source);
        expect(rendered.svg).not.toContain("foreignObject");
        const doc = new DOMParser().parseFromString(
          rendered.svg,
          "image/svg+xml",
        );
        const visibleText = doc.documentElement.textContent ?? "";
        for (const label of item.labels) {
          expect(
            visibleText,
            `${item.name} must retain node label "${label}" after SVG sanitization`,
          ).toContain(label);
        }
      }
    } finally {
      svgProto.getBBox = origGetBBox;
      svgProto.getComputedTextLength = origTextLen;
    }
  }, 20000);
});

describe("DiagramWhiteboard in MessageContent", () => {
  it("renders ASCII box-drawing blocks as an interactive whiteboard with pan, zoom, mode toggle, fullscreen modal, and invariant prose annotation offsets", () => {
    const markdown = `前置说明段落。\n\n\`\`\`text\n${PROXY_CJK_DIAGRAM}\n\`\`\`\n\n后续结论关键句。`;
    const { container } = render(<MessageContent text={markdown} />);

    // Record exact character offset of trailing prose while in default "画板" mode
    const quote = "后续结论关键句。";
    const start = container.textContent!.indexOf(quote);
    expect(start).toBeGreaterThan(0);
    const annotation: Annotation = {
      id: "a1",
      quote,
      comment: "核对",
      source: { message: 1, start, end: start + quote.length },
    };
    expect(annotationRange(container, annotation)?.toString()).toBe(quote);

    // ShadowRoot contains rendered vector SVG
    const shadowHost = container.querySelector(".diagram-svg-shadow-host")!;
    expect(shadowHost.shadowRoot?.querySelector("svg")).not.toBeNull();
    expect(shadowHost.shadowRoot?.innerHTML).toContain("Storage Node 1");

    // Zoom in & pan update transform while keeping prose annotation offsets unchanged
    const layer = container.querySelector(
      ".diagram-canvas-layer",
    ) as HTMLElement;
    const initialTransform = layer.style.transform;
    fireEvent.click(screen.getByRole("button", { name: "放大画板" }));
    expect(layer.style.transform).not.toBe(initialTransform);

    const viewport = container.querySelector(
      ".diagram-canvas-viewport",
    ) as HTMLElement;
    fireEvent.pointerDown(viewport, {
      pointerId: 1,
      button: 0,
      clientX: 100,
      clientY: 100,
    });
    fireEvent.pointerMove(viewport, {
      pointerId: 1,
      clientX: 160,
      clientY: 135,
    });
    fireEvent.pointerUp(viewport, { pointerId: 1, clientX: 160, clientY: 135 });
    expect(layer.style.transform).toContain("px");

    // Switch to "源码" and back to "画板" — trailing prose annotation offset never drifts
    fireEvent.click(screen.getByRole("button", { name: "源码" }));
    expect(container.querySelector("pre")?.hidden).toBe(false);
    expect(annotationRange(container, annotation)?.toString()).toBe(quote);

    fireEvent.click(screen.getByRole("button", { name: "画板" }));
    expect(container.querySelector("pre")?.hidden).toBe(true);
    expect(annotationRange(container, annotation)?.toString()).toBe(quote);

    // Open fullscreen preview modal and verify it omits base 460px `.modal` class, then close with Escape
    fireEvent.click(screen.getByRole("button", { name: "全屏预览画板" }));
    const dialog = screen.getByRole("dialog", { name: "架构画板全屏预览" });
    expect(dialog.className).toBe("diagram-fullscreen-dialog");
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(
      screen.queryByRole("dialog", { name: "架构画板全屏预览" }),
    ).toBeNull();
  });

  it("lazy-renders Mermaid blocks, updates on theme appearance events, and falls back to source on incomplete streaming syntax", async () => {
    const renderMock = vi.fn(async (_id: string, code: string) => {
      if (code.includes("INVALID_STREAM")) {
        throw new Error("Parse error on line 2");
      }
      return {
        svg: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 200"><text x="20" y="40">Flowchart Ready</text></svg>',
      };
    });
    const initializeMock = vi.fn();
    __setMermaidLoaderForTests(
      async () =>
        ({
          initialize: initializeMock,
          render: renderMock,
        }) as unknown as typeof import("mermaid").default,
    );

    const { container, rerender } = render(
      <MessageContent
        text={
          "```mermaid\nflowchart LR\n  A[Client] --> B[Server]\n```\n\n尾部段落"
        }
      />,
    );

    await waitFor(() => {
      const host = container.querySelector(".diagram-svg-shadow-host");
      expect(host?.shadowRoot?.innerHTML).toContain("Flowchart Ready");
    });
    expect(initializeMock).toHaveBeenCalledWith(
      expect.objectContaining({
        securityLevel: "strict",
      }),
    );

    // Theme switch triggers re-render with updated palette
    document.documentElement.dataset.theme = "light";
    act(() => {
      window.dispatchEvent(new Event(APPEARANCE_EVENT));
    });
    await waitFor(() => {
      expect(renderMock.mock.calls.length).toBeGreaterThanOrEqual(2);
    });
    document.documentElement.dataset.theme = "dark";

    // Incomplete syntax falls back cleanly to raw <pre> without crashing
    rerender(
      <MessageContent
        text={"```mermaid\nflowchart LR\n  INVALID_STREAM\n```"}
      />,
    );
    await waitFor(() => {
      expect(
        container.querySelector(".diagram-fallback-banner"),
      ).not.toBeNull();
    });
    expect(container.querySelector("pre")?.hidden).toBe(false);
  });
});
