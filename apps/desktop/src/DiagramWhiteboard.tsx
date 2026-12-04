import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import {
  Code2,
  LoaderCircle,
  Maximize2,
  Minimize2,
  RotateCcw,
  Workflow,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { APPEARANCE_EVENT } from "./appearance";
import { isAsciiDiagram, renderAsciiDiagramSvg } from "./asciiDiagram";
import {
  paletteSignature,
  readMermaidPalette,
  renderMermaidSvg,
} from "./mermaidDiagram";
import { Modal } from "./Modal";

export type DiagramKind = "mermaid" | "ascii";

export function detectDiagramKind(
  raw: string,
  language?: string,
): DiagramKind | null {
  const norm = (language ?? "").trim().toLowerCase();
  if (norm === "mermaid" || norm === "mmd") {
    return raw.trim().length > 0 ? "mermaid" : null;
  }
  if (isAsciiDiagram(raw, norm)) {
    return "ascii";
  }
  return null;
}

interface SvgDiagramData {
  svg: string;
  width: number;
  height: number;
}

const MIN_SCALE = 0.2;
const MAX_SCALE = 3.5;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

/**
 * Mounts sanitized SVG markup inside an open ShadowRoot so:
 * 1. Mermaid's internal `<style>` rules stay strictly isolated from document CSS
 *    while inheriting `--color-*` and `--font-*` custom properties.
 * 2. Light-DOM `messageRoot.textContent` stays byte-for-byte invariant for
 *    character-offset prose annotations (`annotations.ts`).
 */
function ShadowSvgStage({ svg }: { svg: string }) {
  const hostRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const shadow = host.shadowRoot ?? host.attachShadow({ mode: "open" });
    shadow.innerHTML = `<style>:host{display:block;line-height:0;user-select:none;-webkit-user-select:none;}svg{display:block;overflow:visible;}</style>${svg}`;
  }, [svg]);

  return (
    <div ref={hostRef} className="diagram-svg-shadow-host" aria-hidden="true" />
  );
}

interface ViewportTransform {
  scale: number;
  x: number;
  y: number;
}

function computeFitTransform(
  viewW: number,
  viewH: number,
  svgW: number,
  svgH: number,
  maxInitialScale = 1.05,
): ViewportTransform {
  const safeViewW = viewW > 40 ? viewW : 640;
  const safeViewH = viewH > 40 ? viewH : 320;
  const pad = 28;
  const availW = Math.max(80, safeViewW - pad * 2);
  const availH = Math.max(80, safeViewH - pad * 2);
  const scale = clamp(
    Math.min(availW / Math.max(1, svgW), availH / Math.max(1, svgH)),
    MIN_SCALE,
    maxInitialScale,
  );
  return {
    scale,
    x: Math.round((safeViewW - svgW * scale) / 2),
    y: Math.round((safeViewH - svgH * scale) / 2),
  };
}

interface DiagramViewportState {
  transform: ViewportTransform;
  dragging: boolean;
  zoomBy: (factor: number) => void;
  resetFit: () => void;
  viewportRef: React.RefObject<HTMLDivElement | null>;
  handlers: {
    onPointerDown: (e: React.PointerEvent<HTMLDivElement>) => void;
    onPointerMove: (e: React.PointerEvent<HTMLDivElement>) => void;
    onPointerUp: (e: React.PointerEvent<HTMLDivElement>) => void;
    onPointerCancel: (e: React.PointerEvent<HTMLDivElement>) => void;
    onDoubleClick: (e: React.MouseEvent<HTMLDivElement>) => void;
  };
}

function useDiagramViewport(
  diagram: SvgDiagramData | null,
  fullscreen: boolean,
  active: boolean,
): DiagramViewportState {
  const viewportRef = useRef<HTMLDivElement>(null);
  const userAdjustedRef = useRef(false);
  const dragSessionRef = useRef<{
    pointerId: number;
    startClientX: number;
    startClientY: number;
    originX: number;
    originY: number;
  } | null>(null);
  const [dragging, setDragging] = useState(false);
  const [transform, setTransform] = useState<ViewportTransform>(() =>
    diagram
      ? computeFitTransform(
          640,
          fullscreen ? 560 : 320,
          diagram.width,
          diagram.height,
          fullscreen ? 1.35 : 1.05,
        )
      : { scale: 1, x: 0, y: 0 },
  );

  const applyFit = useCallback(() => {
    if (!diagram) return;
    const el = viewportRef.current;
    const vw = el?.clientWidth || (fullscreen ? 960 : 640);
    const vh = el?.clientHeight || (fullscreen ? 620 : 320);
    setTransform(
      computeFitTransform(
        vw,
        vh,
        diagram.width,
        diagram.height,
        fullscreen ? 1.35 : 1.05,
      ),
    );
  }, [diagram, fullscreen]);

  useEffect(() => {
    if (!diagram || !active) return;
    userAdjustedRef.current = false;
    applyFit();
  }, [diagram, active, applyFit]);

  useEffect(() => {
    const el = viewportRef.current;
    if (!el || !diagram || !active || typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(() => {
      if (!userAdjustedRef.current) {
        applyFit();
      }
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [diagram, active, applyFit]);

  // Native non-passive wheel listener for smooth cursor-anchored zoom
  useEffect(() => {
    const el = viewportRef.current;
    if (!el || !diagram || !active) return;
    const onWheel = (event: WheelEvent) => {
      // Inline cards let plain vertical wheel scroll the conversation; pinch/Cmd/Ctrl+wheel zooms.
      // Fullscreen dialog captures wheel directly for zoom.
      if (!fullscreen && !event.ctrlKey && !event.metaKey) return;
      event.preventDefault();
      userAdjustedRef.current = true;
      const rect = el.getBoundingClientRect();
      const anchorX =
        rect.width > 0
          ? event.clientX - rect.left
          : (el.clientWidth || 640) / 2;
      const anchorY =
        rect.height > 0
          ? event.clientY - rect.top
          : (el.clientHeight || 320) / 2;
      const delta = clamp(-event.deltaY, -120, 120);
      const factor = Math.exp(delta * 0.0022);
      setTransform((prev) => {
        const nextScale = clamp(prev.scale * factor, MIN_SCALE, MAX_SCALE);
        const ratio = nextScale / prev.scale;
        return {
          scale: nextScale,
          x: anchorX - (anchorX - prev.x) * ratio,
          y: anchorY - (anchorY - prev.y) * ratio,
        };
      });
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [diagram, fullscreen, active]);

  const zoomBy = useCallback((factor: number) => {
    userAdjustedRef.current = true;
    const el = viewportRef.current;
    const cx = (el?.clientWidth || 640) / 2;
    const cy = (el?.clientHeight || 320) / 2;
    setTransform((prev) => {
      const nextScale = clamp(prev.scale * factor, MIN_SCALE, MAX_SCALE);
      const ratio = nextScale / prev.scale;
      return {
        scale: nextScale,
        x: cx - (cx - prev.x) * ratio,
        y: cy - (cy - prev.y) * ratio,
      };
    });
  }, []);

  const resetFit = useCallback(() => {
    userAdjustedRef.current = false;
    applyFit();
  }, [applyFit]);

  const onPointerDown = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (e.button !== 0 && e.button !== 1) return;
      e.preventDefault();
      e.currentTarget.setPointerCapture?.(e.pointerId);
      dragSessionRef.current = {
        pointerId: e.pointerId,
        startClientX: e.clientX,
        startClientY: e.clientY,
        originX: transform.x,
        originY: transform.y,
      };
      setDragging(true);
    },
    [transform.x, transform.y],
  );

  const onPointerMove = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    const session = dragSessionRef.current;
    if (!session || session.pointerId !== e.pointerId) return;
    const dx = e.clientX - session.startClientX;
    const dy = e.clientY - session.startClientY;
    if (Math.abs(dx) > 1 || Math.abs(dy) > 1) {
      userAdjustedRef.current = true;
    }
    setTransform((prev) => ({
      ...prev,
      x: session.originX + dx,
      y: session.originY + dy,
    }));
  }, []);

  const endDrag = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    const session = dragSessionRef.current;
    if (!session || session.pointerId !== e.pointerId) return;
    e.currentTarget.releasePointerCapture?.(e.pointerId);
    dragSessionRef.current = null;
    setDragging(false);
  }, []);

  const onDoubleClick = useCallback(
    (e: React.MouseEvent<HTMLDivElement>) => {
      if (!diagram) return;
      if (userAdjustedRef.current) {
        resetFit();
      } else {
        userAdjustedRef.current = true;
        const rect = e.currentTarget.getBoundingClientRect();
        const anchorX = rect.width > 0 ? e.clientX - rect.left : 320;
        const anchorY = rect.height > 0 ? e.clientY - rect.top : 160;
        setTransform((prev) => {
          const nextScale = clamp(prev.scale * 1.45, MIN_SCALE, MAX_SCALE);
          const ratio = nextScale / prev.scale;
          return {
            scale: nextScale,
            x: anchorX - (anchorX - prev.x) * ratio,
            y: anchorY - (anchorY - prev.y) * ratio,
          };
        });
      }
    },
    [diagram, resetFit],
  );

  return {
    transform,
    dragging,
    zoomBy,
    resetFit,
    viewportRef,
    handlers: {
      onPointerDown,
      onPointerMove,
      onPointerUp: endDrag,
      onPointerCancel: endDrag,
      onDoubleClick,
    },
  };
}

function CanvasControls({
  scale,
  onZoomIn,
  onZoomOut,
  onReset,
  onToggleFullscreen,
  fullscreen,
}: {
  scale: number;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onReset: () => void;
  onToggleFullscreen: () => void;
  fullscreen: boolean;
}) {
  const pct = `${Math.round(scale * 100)}%`;
  return (
    <div className="diagram-canvas-hud" role="toolbar" aria-label="画板控制">
      <button
        type="button"
        className="diagram-hud-btn"
        aria-label="缩小画板"
        title="缩小"
        onClick={onZoomOut}
      >
        <ZoomOut size={13.5} />
      </button>
      <button
        type="button"
        className="diagram-hud-zoom"
        aria-label="重置缩放比例"
        title="点击适应画板"
        data-zoom={pct}
        onClick={onReset}
      />
      <button
        type="button"
        className="diagram-hud-btn"
        aria-label="放大画板"
        title="放大"
        onClick={onZoomIn}
      >
        <ZoomIn size={13.5} />
      </button>
      <button
        type="button"
        className="diagram-hud-btn"
        aria-label="适应视图"
        title="适应视图"
        onClick={onReset}
      >
        <RotateCcw size={13} />
      </button>
      <button
        type="button"
        className="diagram-hud-btn"
        aria-label={fullscreen ? "退出全屏预览" : "全屏预览画板"}
        title={fullscreen ? "退出全屏" : "全屏放大预览"}
        onClick={onToggleFullscreen}
      >
        {fullscreen ? <Minimize2 size={13.5} /> : <Maximize2 size={13.5} />}
      </button>
    </div>
  );
}

export function DiagramWhiteboard({
  kind,
  raw,
  codeClassName,
  copyAction,
}: {
  kind: DiagramKind;
  raw: string;
  codeClassName?: string;
  copyAction: ReactNode;
}) {
  const [mode, setMode] = useState<"board" | "code">("board");
  const [fullscreen, setFullscreen] = useState(false);

  // Track theme palette changes so Mermaid diagrams re-render live on Dark/Light toggle
  const [paletteSig, setPaletteSig] = useState(() =>
    paletteSignature(readMermaidPalette()),
  );
  useEffect(() => {
    if (kind !== "mermaid" || typeof window === "undefined") return;
    const syncPalette = () => {
      setPaletteSig(paletteSignature(readMermaidPalette()));
    };
    window.addEventListener(APPEARANCE_EVENT, syncPalette);
    return () => window.removeEventListener(APPEARANCE_EVENT, syncPalette);
  }, [kind]);

  // Synchronous ASCII diagram computation
  const asciiData = useMemo<SvgDiagramData | null>(() => {
    if (kind !== "ascii") return null;
    const res = renderAsciiDiagramSvg(raw);
    return { svg: res.svg, width: res.width, height: res.height };
  }, [kind, raw]);

  // Asynchronous lazy Mermaid computation (preserves previous valid frame during streaming)
  const [mermaidState, setMermaidState] = useState<{
    data: SvgDiagramData | null;
    loading: boolean;
    error: string;
  }>({
    data: null,
    loading: kind === "mermaid",
    error: "",
  });

  useEffect(() => {
    if (kind !== "mermaid") return;
    let cancelled = false;
    setMermaidState((prev) => ({ ...prev, loading: true, error: "" }));
    const palette = readMermaidPalette();
    void renderMermaidSvg(raw, palette).then(
      (result) => {
        if (cancelled) return;
        setMermaidState({
          data: result,
          loading: false,
          error: "",
        });
      },
      (err: unknown) => {
        if (cancelled) return;
        const msg = err instanceof Error ? err.message : String(err);
        setMermaidState({
          data: null,
          loading: false,
          error: msg || "图表解析失败",
        });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [kind, raw, paletteSig]);

  const diagram = kind === "ascii" ? asciiData : mermaidState.data;
  const fallbackToCode =
    kind === "mermaid" &&
    !diagram &&
    !mermaidState.loading &&
    Boolean(mermaidState.error);
  const effectiveMode = fallbackToCode ? "code" : mode;

  const inlineViewport = useDiagramViewport(
    diagram,
    false,
    effectiveMode === "board",
  );
  const modalViewport = useDiagramViewport(
    diagram,
    true,
    fullscreen && effectiveMode === "board",
  );

  const inlineHeight = diagram
    ? clamp(Math.round(diagram.height + 36), 210, 440)
    : 240;

  const titleLabel = kind === "mermaid" ? "Mermaid 画板" : "架构画板";
  const gridOffsetInline = `${((inlineViewport.transform.x % 18) + 18) % 18}px ${((inlineViewport.transform.y % 18) + 18) % 18}px`;
  const gridOffsetModal = `${((modalViewport.transform.x % 18) + 18) % 18}px ${((modalViewport.transform.y % 18) + 18) % 18}px`;

  return (
    <div className="code-block diagram-block">
      <div className="code-block-heading diagram-block-heading">
        <span className="diagram-heading-title">
          <Workflow size={13.5} />
          <span>{titleLabel}</span>
        </span>
        <div className="diagram-heading-actions">
          <div
            className="diagram-mode-switch"
            role="group"
            aria-label="展示模式"
          >
            <button
              type="button"
              className={`diagram-mode-btn${effectiveMode === "board" ? " is-active" : ""}`}
              aria-pressed={effectiveMode === "board"}
              disabled={fallbackToCode}
              onClick={() => setMode("board")}
            >
              <Workflow size={12} />
              画板
            </button>
            <button
              type="button"
              className={`diagram-mode-btn${effectiveMode === "code" ? " is-active" : ""}`}
              aria-pressed={effectiveMode === "code"}
              onClick={() => setMode("code")}
            >
              <Code2 size={12} />
              源码
            </button>
          </div>
          {copyAction}
        </div>
      </div>

      {effectiveMode === "board" && (
        <div
          className="diagram-board-stage"
          style={{ height: `${inlineHeight}px` }}
        >
          {diagram ? (
            <>
              <div
                ref={inlineViewport.viewportRef}
                className={`diagram-canvas-viewport${inlineViewport.dragging ? " is-dragging" : ""}`}
                style={{ backgroundPosition: gridOffsetInline }}
                {...inlineViewport.handlers}
              >
                <div
                  className="diagram-canvas-layer"
                  style={{
                    transform: `translate3d(${inlineViewport.transform.x}px, ${inlineViewport.transform.y}px, 0) scale(${inlineViewport.transform.scale})`,
                  }}
                >
                  <ShadowSvgStage svg={diagram.svg} />
                </div>
              </div>
              <CanvasControls
                scale={inlineViewport.transform.scale}
                onZoomIn={() => inlineViewport.zoomBy(1.25)}
                onZoomOut={() => inlineViewport.zoomBy(0.8)}
                onReset={inlineViewport.resetFit}
                onToggleFullscreen={() => setFullscreen(true)}
                fullscreen={false}
              />
            </>
          ) : (
            <div className="diagram-board-loading" aria-hidden="true">
              <LoaderCircle size={15} className="spin" />
              <span data-loading-label="正在渲染画板…" />
            </div>
          )}
        </div>
      )}

      {fallbackToCode && (
        <div
          className="diagram-fallback-banner"
          data-fallback-label="图表暂未解析完成，当前展示原始文本"
          aria-hidden="true"
        />
      )}

      <pre hidden={effectiveMode === "board"}>
        <code className={codeClassName}>{raw}</code>
      </pre>

      {fullscreen &&
        diagram &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            className="modal-backdrop diagram-modal-backdrop"
            onClick={(e) => {
              if (e.target === e.currentTarget) setFullscreen(false);
            }}
          >
            <Modal
              className="diagram-fullscreen-dialog"
              aria-label={`${titleLabel}全屏预览`}
              onKeyDown={(e) => {
                if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) {
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  e.stopPropagation();
                  setFullscreen(false);
                } else if (e.key === "+" || e.key === "=") {
                  e.preventDefault();
                  modalViewport.zoomBy(1.25);
                } else if (e.key === "-") {
                  e.preventDefault();
                  modalViewport.zoomBy(0.8);
                } else if (e.key === "0") {
                  e.preventDefault();
                  modalViewport.resetFit();
                }
              }}
            >
              <header className="diagram-modal-header">
                <span className="diagram-heading-title">
                  <Workflow size={15} />
                  <span>{titleLabel}</span>
                  <small className="diagram-modal-hint">
                    拖拽平移 · 滚轮缩放 · 双击切换比例
                  </small>
                </span>
                <div className="diagram-heading-actions">
                  {copyAction}
                  <button
                    type="button"
                    className="diagram-modal-close"
                    aria-label="关闭画板预览"
                    onClick={() => setFullscreen(false)}
                  >
                    <X size={16} />
                  </button>
                </div>
              </header>
              <div className="diagram-modal-body">
                <div
                  ref={modalViewport.viewportRef}
                  className={`diagram-canvas-viewport is-fullscreen${modalViewport.dragging ? " is-dragging" : ""}`}
                  style={{ backgroundPosition: gridOffsetModal }}
                  {...modalViewport.handlers}
                >
                  <div
                    className="diagram-canvas-layer"
                    style={{
                      transform: `translate3d(${modalViewport.transform.x}px, ${modalViewport.transform.y}px, 0) scale(${modalViewport.transform.scale})`,
                    }}
                  >
                    <ShadowSvgStage svg={diagram.svg} />
                  </div>
                </div>
                <CanvasControls
                  scale={modalViewport.transform.scale}
                  onZoomIn={() => modalViewport.zoomBy(1.25)}
                  onZoomOut={() => modalViewport.zoomBy(0.8)}
                  onReset={modalViewport.resetFit}
                  onToggleFullscreen={() => setFullscreen(false)}
                  fullscreen
                />
              </div>
            </Modal>
          </div>,
          document.body,
        )}
    </div>
  );
}
