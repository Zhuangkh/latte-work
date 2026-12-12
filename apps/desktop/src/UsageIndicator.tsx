import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { ContextUsage, Event, TurnUsage } from "./protocol";

export function usageSnapshot(events: Event[], sessionId?: string) {
  let context: ContextUsage | null = null;
  let totals: TurnUsage | null = null;
  for (const { event } of events.filter((e) => e.session_id === sessionId)) {
    if (event.kind === "user") totals = null;
    if (event.kind === "usage") {
      // Null totals on a context-only update must not erase this turn's usage.
      context =
        event.context && event.context.used_tokens > 0 ? event.context : null;
      if (event.totals || !event.context) totals = event.totals;
    }
  }
  return { context, totals };
}

const number = (value: number | null | undefined) =>
  value == null ? "未提供" : value.toLocaleString("zh-CN");

export function cacheRate(totals: TurnUsage | null) {
  if (
    !totals ||
    totals.input_tokens == null ||
    totals.cache_read_tokens == null ||
    totals.cache_write_tokens == null
  )
    return null;
  const input =
    totals.input_tokens + totals.cache_read_tokens + totals.cache_write_tokens;
  return input > 0 ? (totals.cache_read_tokens / input) * 100 : null;
}

export function UsageIndicator({
  events,
  sessionId,
  hidden = false,
}: {
  events: Event[];
  sessionId?: string;
  hidden?: boolean;
}) {
  const { context, totals } = usageSnapshot(events, sessionId);
  const percent = context?.window_tokens
    ? (context.used_tokens / context.window_tokens) * 100
    : null;
  const hit = cacheRate(totals);
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({
    left: 8,
    top: 8,
    width: 256,
  });
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const id = useId();

  useEffect(() => {
    setOpen(false);
  }, [sessionId, hidden]);

  useLayoutEffect(() => {
    if (!open || !button.current) return;
    const place = () => {
      if (!button.current) return;
      const box = button.current.getBoundingClientRect();
      const width = Math.min(256, window.innerWidth - 16);
      const height = panel.current?.offsetHeight ?? 108;
      const above = box.top - 14;
      const below = window.innerHeight - box.bottom - 14;
      const up = above >= height || above >= below;
      setPosition({
        width,
        left: Math.max(
          8,
          Math.min(box.right - width, window.innerWidth - width - 8),
        ),
        top: up
          ? Math.max(8, box.top - height - 6)
          : Math.min(window.innerHeight - height - 8, box.bottom + 6),
      });
    };
    place();
    window.addEventListener("resize", place);
    panel.current?.focus({ preventScroll: true });
    return () => window.removeEventListener("resize", place);
  }, [open, percent, hit, context?.used_tokens, context?.window_tokens]);

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (
        !button.current?.contains(event.target as Node) &&
        !panel.current?.contains(event.target as Node)
      )
        setOpen(false);
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setOpen(false);
        button.current?.focus();
      }
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", key, true);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", key, true);
    };
  }, [open]);

  return (
    <div className="usage-indicator">
      <button
        ref={button}
        type="button"
        className="usage-trigger"
        aria-label="上下文与用量统计"
        title="上下文与用量统计"
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen(!open)}
      >
        <svg width="18" height="18" viewBox="0 0 20 20" aria-hidden="true">
          <circle
            cx="10"
            cy="10"
            r="7"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.5"
            opacity="0.25"
          />
          {percent != null && (
            <circle
              cx="10"
              cy="10"
              r="7"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.5"
              pathLength="100"
              strokeDasharray={`${Math.min(100, Math.max(0, percent))} 100`}
              transform="rotate(-90 10 10)"
            />
          )}
        </svg>
      </button>
      {open &&
        !hidden &&
        createPortal(
          <div
            ref={panel}
            id={id}
            role="dialog"
            tabIndex={-1}
            aria-label="上下文与用量统计"
            className="usage-panel"
            style={position}
          >
            <div className="usage-summary-head">
              <strong>上下文</strong>
              {percent != null && <span>{Math.round(percent)}% 已用</span>}
            </div>
            {percent != null && (
              <div className="usage-track" aria-hidden="true">
                <i
                  style={{
                    width: `${Math.min(100, Math.max(0, percent))}%`,
                  }}
                />
              </div>
            )}
            <dl className="usage-summary-list">
              <dt>上下文用量</dt>
              <dd>
                {context ? (
                  percent != null ? (
                    <>
                      {number(context.used_tokens)} /{" "}
                      {number(context.window_tokens)}
                    </>
                  ) : (
                    number(context.used_tokens)
                  )
                ) : (
                  "暂无用量数据"
                )}
              </dd>
              <dt>缓存命中率</dt>
              <dd>{hit == null ? "—" : `${Math.round(hit)}%`}</dd>
            </dl>
          </div>,
          document.body,
        )}
    </div>
  );
}
