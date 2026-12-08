/**
 * Lazy-loaded, theme-synchronized, and strictly sanitized Mermaid SVG renderer.
 *
 * - Splits `mermaid` into an on-demand async chunk so startup bundle execution
 *   never pays for diagram grammars unless a `mermaid` block is rendered.
 * - Enforces `securityLevel: "strict"` + pure SVG `<text>` (`htmlLabels: false`)
 *   for Retina zoom sharpness and XSS safety, followed by DOM SVG sanitization.
 */

export interface MermaidRenderResult {
  svg: string;
  width: number;
  height: number;
}

export interface MermaidPalette {
  dark: boolean;
  canvas: string;
  surface: string;
  card: string;
  text: string;
  textSecondary: string;
  border: string;
  borderStrong: string;
  primary: string;
  fontFamily: string;
}

const DISALLOWED_SVG_TAGS = new Set([
  "script",
  "iframe",
  "object",
  "embed",
  "audio",
  "video",
  "canvas",
  "foreignobject",
]);

let mermaidLoader: Promise<typeof import("mermaid").default> | null = null;
let renderMutex: Promise<void> = Promise.resolve();
let nextRenderSeq = 1;

function loadMermaid() {
  if (!mermaidLoader) {
    mermaidLoader = import("mermaid").then((mod) => mod.default);
  }
  return mermaidLoader;
}

/** Allow tests to inject or reset the lazy loader deterministically. */
export function __setMermaidLoaderForTests(
  loader: (() => Promise<typeof import("mermaid").default>) | null,
) {
  mermaidLoader = loader ? loader() : null;
}

function cssVar(style: CSSStyleDeclaration, name: string, fallback: string) {
  const raw = style.getPropertyValue(name).trim();
  if (!raw) return fallback;
  // Mermaid's color parser expects 6-digit `#RRGGBB` hex for derived colors
  if (/^#[\da-f]{8}$/i.test(raw)) return raw.slice(0, 7);
  return raw;
}

export function readMermaidPalette(): MermaidPalette {
  if (typeof document === "undefined") {
    return {
      dark: true,
      canvas: "#121316",
      surface: "#181A1E",
      card: "#18191D",
      text: "#F3F4F6",
      textSecondary: "#C9CBD2",
      border: "#282B33",
      borderStrong: "#343843",
      primary: "#6EA1F7",
      fontFamily: "sans-serif",
    };
  }
  const root = document.documentElement;
  const dark = root.dataset.theme !== "light";
  const style = getComputedStyle(root);
  return {
    dark,
    canvas: cssVar(style, "--color-canvas", dark ? "#121316" : "#FFFFFF"),
    surface: cssVar(style, "--color-surface", dark ? "#181A1E" : "#F4F5F8"),
    card: cssVar(style, "--color-card", dark ? "#18191D" : "#FFFFFF"),
    text: cssVar(style, "--color-text", dark ? "#F3F4F6" : "#15171A"),
    textSecondary: cssVar(
      style,
      "--color-text-secondary",
      dark ? "#C9CBD2" : "#3D4148",
    ),
    border: cssVar(style, "--color-border", dark ? "#282B33" : "#DFE2EA"),
    borderStrong: cssVar(
      style,
      "--color-border-strong",
      dark ? "#343843" : "#CCCED8",
    ),
    primary: cssVar(style, "--color-primary", dark ? "#6EA1F7" : "#2563EB"),
    fontFamily:
      style.getPropertyValue("--font-ui").trim() ||
      '-apple-system, BlinkMacSystemFont, "PingFang SC", sans-serif',
  };
}

export function paletteSignature(p: MermaidPalette): string {
  return [
    p.dark ? "dark" : "light",
    p.canvas,
    p.card,
    p.text,
    p.borderStrong,
    p.primary,
  ].join("|");
}

export function sanitizeSvgMarkup(rawSvg: string): MermaidRenderResult {
  const parser = new DOMParser();
  const doc = parser.parseFromString(rawSvg, "image/svg+xml");
  const parseErr = doc.querySelector("parsererror");
  const svgEl = doc.documentElement;
  if (parseErr || !svgEl || svgEl.tagName.toLowerCase() !== "svg") {
    throw new Error("生成的 SVG 结构无效");
  }

  // Remove dangerous elements & event/URI attributes
  const descendants = [svgEl, ...Array.from(svgEl.querySelectorAll("*"))];
  for (const el of descendants) {
    if (DISALLOWED_SVG_TAGS.has(el.tagName.toLowerCase())) {
      el.remove();
      continue;
    }
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      const val = attr.value.trim();
      if (name.startsWith("on")) {
        el.removeAttribute(attr.name);
      } else if (
        (name === "href" || name === "xlink:href") &&
        val &&
        !val.startsWith("#")
      ) {
        el.removeAttribute(attr.name);
      }
    }
  }

  let width = 640;
  let height = 380;
  const viewBox = svgEl.getAttribute("viewBox");
  if (viewBox) {
    const parts = viewBox
      .trim()
      .split(/[\s,]+/)
      .map(Number);
    if (
      parts.length === 4 &&
      parts.every((n) => Number.isFinite(n)) &&
      parts[2] > 0 &&
      parts[3] > 0
    ) {
      width = Math.ceil(parts[2]);
      height = Math.ceil(parts[3]);
    }
  } else {
    const wAttr = parseFloat(svgEl.getAttribute("width") ?? "");
    const hAttr = parseFloat(svgEl.getAttribute("height") ?? "");
    if (Number.isFinite(wAttr) && wAttr > 0) width = Math.ceil(wAttr);
    if (Number.isFinite(hAttr) && hAttr > 0) height = Math.ceil(hAttr);
    svgEl.setAttribute("viewBox", `0 0 ${width} ${height}`);
  }

  // Replace Mermaid's `width="100%" style="max-width: ..."` with intrinsic pixel dimensions so pan/zoom controls exact scale
  svgEl.setAttribute("width", String(width));
  svgEl.setAttribute("height", String(height));
  svgEl.removeAttribute("style");

  return {
    svg: new XMLSerializer().serializeToString(svgEl),
    width,
    height,
  };
}

export function renderMermaidSvg(
  source: string,
  palette = readMermaidPalette(),
): Promise<MermaidRenderResult> {
  const trimmed = source.trim();
  if (!trimmed) {
    return Promise.reject(new Error("图表内容为空"));
  }

  const job = renderMutex.then(async () => {
    const mermaid = await loadMermaid();
    const renderId = `latte-mermaid-${nextRenderSeq++}`;

    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      suppressErrorRendering: true,
      htmlLabels: false,
      theme: "base",
      fontFamily: palette.fontFamily,
      flowchart: {
        htmlLabels: false,
        useMaxWidth: false,
        curve: "basis",
        padding: 14,
      },
      sequence: {
        useMaxWidth: false,
      },
      gantt: {
        useMaxWidth: false,
      },
      class: {
        htmlLabels: false,
      },
      state: {
        useMaxWidth: false,
      },
      themeVariables: {
        darkMode: palette.dark,
        background: palette.canvas,
        fontFamily: palette.fontFamily,
        fontSize: "13px",
        primaryColor: palette.card,
        primaryTextColor: palette.text,
        primaryBorderColor: palette.primary,
        secondaryColor: palette.surface,
        secondaryTextColor: palette.text,
        secondaryBorderColor: palette.borderStrong,
        tertiaryColor: palette.surface,
        tertiaryTextColor: palette.text,
        tertiaryBorderColor: palette.border,
        lineColor: palette.textSecondary,
        textColor: palette.text,
        mainBkg: palette.card,
        nodeBorder: palette.primary,
        clusterBkg: palette.surface,
        clusterBorder: palette.borderStrong,
        titleColor: palette.text,
        edgeLabelBackground: palette.card,
        actorBkg: palette.card,
        actorBorder: palette.primary,
        actorTextColor: palette.text,
        actorLineColor: palette.textSecondary,
        signalColor: palette.text,
        signalTextColor: palette.text,
        labelBoxBkgColor: palette.card,
        labelBoxBorderColor: palette.borderStrong,
        labelTextColor: palette.text,
        loopTextColor: palette.textSecondary,
        noteBkgColor: palette.surface,
        noteTextColor: palette.text,
        noteBorderColor: palette.borderStrong,
      },
    });

    try {
      const { svg } = await mermaid.render(renderId, trimmed);
      return sanitizeSvgMarkup(svg);
    } finally {
      // Clean up any temporary container Mermaid may attach on error in older runtimes
      if (typeof document !== "undefined") {
        document.getElementById(renderId)?.remove();
        document.getElementById(`d${renderId}`)?.remove();
      }
    }
  });

  // Keep mutex chain alive even if an individual diagram fails to parse
  renderMutex = job.then(
    () => undefined,
    () => undefined,
  );

  return job;
}
