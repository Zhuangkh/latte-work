import {
  Bot,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Terminal,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { BackgroundTask, Subagent } from "./protocol";
import { formatSubagentDuration } from "./SubagentsPanel";
import { Button, IconButton, StatusSignal } from "./ui";
import type { SubagentsState } from "./useSubagents";

export type ComposerTaskCategory = "subagents" | "background";

function isActiveStatus(status: Subagent["status"]): boolean {
  return status === "running" || status === "paused";
}

function isInertElement(element: HTMLElement | null): boolean {
  for (let cur = element; cur; cur = cur.parentElement) {
    if (cur.inert || cur.hasAttribute("inert")) return true;
  }
  return false;
}

export interface ComposerTaskDockModel {
  drawerId: string;
  activeSubagents: Subagent[];
  activeBackgroundTasks: BackgroundTask[];
  expanded: ComposerTaskCategory | null;
  hidden: boolean;
  triggersRef: React.RefObject<HTMLDivElement | null>;
  drawerRef: React.RefObject<HTMLElement | null>;
  subagentsTriggerRef: React.RefObject<HTMLButtonElement | null>;
  backgroundTriggerRef: React.RefObject<HTMLButtonElement | null>;
  toggle: (category: ComposerTaskCategory) => void;
  collapse: (restoreFocus?: boolean) => void;
}

function LiveTaskDuration({
  startedAt,
  paused = false,
  className,
}: {
  startedAt: number | null;
  paused?: boolean;
  className?: string;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (paused || startedAt === null || !Number.isFinite(startedAt)) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [paused, startedAt]);
  if (startedAt === null || !Number.isFinite(startedAt)) return null;
  const duration = formatSubagentDuration(Math.max(0, now - startedAt));
  if (!duration) return null;
  return <span className={className}>{duration}</span>;
}

export function useComposerTaskDock(
  scope: string,
  subagents: SubagentsState | undefined,
  hidden = false,
): ComposerTaskDockModel {
  const drawerId = useId();
  const triggersRef = useRef<HTMLDivElement | null>(null);
  const drawerRef = useRef<HTMLElement | null>(null);
  const subagentsTriggerRef = useRef<HTMLButtonElement | null>(null);
  const backgroundTriggerRef = useRef<HTMLButtonElement | null>(null);

  const activeSubagents = useMemo(
    () =>
      (subagents?.tasks ?? []).filter((task) => isActiveStatus(task.status)),
    [subagents?.tasks],
  );
  const activeBackgroundTasks = useMemo(
    () =>
      (subagents?.backgroundTasks ?? []).filter((task) =>
        isActiveStatus(task.status),
      ),
    [subagents?.backgroundTasks],
  );

  const [expandedState, setExpandedState] = useState<{
    scope: string;
    category: ComposerTaskCategory | null;
  }>({ scope, category: null });

  const rawCategory =
    expandedState.scope === scope ? expandedState.category : null;
  const expanded: ComposerTaskCategory | null =
    rawCategory === "subagents" && activeSubagents.length > 0
      ? "subagents"
      : rawCategory === "background" && activeBackgroundTasks.length > 0
        ? "background"
        : null;

  useEffect(() => {
    if (rawCategory !== null && expanded === null) {
      setExpandedState({ scope, category: null });
    }
  }, [rawCategory, expanded, scope]);

  const toggle = useCallback(
    (category: ComposerTaskCategory) => {
      setExpandedState((current) => {
        const currentCategory =
          current.scope === scope ? current.category : null;
        return {
          scope,
          category: currentCategory === category ? null : category,
        };
      });
    },
    [scope],
  );

  const collapse = useCallback(
    (restoreFocus = false) => {
      const previous = expanded;
      setExpandedState({ scope, category: null });
      if (restoreFocus) {
        const target =
          previous === "subagents"
            ? subagentsTriggerRef.current
            : previous === "background"
              ? backgroundTriggerRef.current
              : null;
        target?.focus();
      }
    },
    [expanded, scope],
  );

  useEffect(() => {
    if (!expanded || hidden) return;
    const onPointerDown = (event: PointerEvent) => {
      if (isInertElement(drawerRef.current ?? triggersRef.current)) return;
      const target = event.target as Node | null;
      if (
        target &&
        !drawerRef.current?.contains(target) &&
        !triggersRef.current?.contains(target)
      ) {
        collapse(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.isComposing ||
        event.defaultPrevented ||
        isInertElement(drawerRef.current ?? triggersRef.current)
      ) {
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        collapse(true);
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [expanded, hidden, collapse]);

  return {
    drawerId,
    activeSubagents,
    activeBackgroundTasks,
    expanded,
    hidden,
    triggersRef,
    drawerRef,
    subagentsTriggerRef,
    backgroundTriggerRef,
    toggle,
    collapse,
  };
}

export function ComposerTaskTriggers({
  dock,
  mainRunning = false,
}: {
  dock: ComposerTaskDockModel;
  mainRunning?: boolean;
}) {
  const {
    activeSubagents,
    activeBackgroundTasks,
    expanded,
    drawerId,
    triggersRef,
    toggle,
  } = dock;
  if (activeSubagents.length === 0 && activeBackgroundTasks.length === 0) {
    return null;
  }
  const subagentsRunning = activeSubagents.some(
    (item) => item.status === "running",
  );
  const backgroundRunning = activeBackgroundTasks.some(
    (item) => item.status === "running",
  );
  const idleBreath = !mainRunning;

  return (
    <div
      ref={triggersRef}
      className="composer-task-triggers"
      role="group"
      aria-label="运行中的任务"
    >
      {activeSubagents.length > 0 && (
        <button
          ref={dock.subagentsTriggerRef}
          type="button"
          className="ui-btn ui-btn--ghost ui-btn--sm composer-task-trigger"
          aria-haspopup="dialog"
          aria-expanded={expanded === "subagents"}
          aria-controls={expanded === "subagents" ? drawerId : undefined}
          data-active={expanded === "subagents" ? "true" : undefined}
          onClick={() => toggle("subagents")}
        >
          {subagentsRunning ? (
            <span
              className="composer-task-trigger-bot"
              data-animated={idleBreath ? "true" : undefined}
              role="img"
              aria-label="运行中"
              title="运行中"
            >
              <Bot size={13.5} aria-hidden="true" />
            </span>
          ) : (
            <StatusSignal status="waiting" label="已暂停" />
          )}
          <span className="composer-task-trigger-label">子智能体</span>
          <span className="composer-task-trigger-count">
            {activeSubagents.length}
          </span>
          <ChevronUp
            size={13}
            className="composer-task-trigger-chevron"
            aria-hidden="true"
          />
        </button>
      )}
      {activeBackgroundTasks.length > 0 && (
        <button
          ref={dock.backgroundTriggerRef}
          type="button"
          className="ui-btn ui-btn--ghost ui-btn--sm composer-task-trigger"
          aria-haspopup="dialog"
          aria-expanded={expanded === "background"}
          aria-controls={expanded === "background" ? drawerId : undefined}
          data-active={expanded === "background" ? "true" : undefined}
          onClick={() => toggle("background")}
        >
          <StatusSignal
            status={backgroundRunning ? "background" : "waiting"}
            label={backgroundRunning ? "运行中" : "已暂停"}
            animated={idleBreath}
          />
          <span className="composer-task-trigger-label">后台任务</span>
          <span className="composer-task-trigger-count">
            {activeBackgroundTasks.length}
          </span>
          <ChevronUp
            size={13}
            className="composer-task-trigger-chevron"
            aria-hidden="true"
          />
        </button>
      )}
    </div>
  );
}

export function ComposerTaskDrawer({
  dock,
  onOpenSubagents,
  onOpenSubagent,
}: {
  dock: ComposerTaskDockModel;
  onOpenSubagents?: () => void;
  onOpenSubagent?: (task: Subagent) => void;
}) {
  const {
    drawerId,
    expanded,
    hidden,
    activeSubagents,
    activeBackgroundTasks,
    drawerRef,
    subagentsTriggerRef,
    backgroundTriggerRef,
    collapse,
  } = dock;
  const [drawerLeft, setDrawerLeft] = useState(0);

  useLayoutEffect(() => {
    if (!expanded) {
      setDrawerLeft(0);
      return;
    }
    const updatePosition = () => {
      const drawerEl = drawerRef.current;
      const triggerEl =
        expanded === "subagents"
          ? subagentsTriggerRef.current
          : backgroundTriggerRef.current;
      const containerEl =
        (drawerEl?.offsetParent as HTMLElement | null) ??
        drawerEl?.parentElement ??
        null;
      if (!drawerEl || !triggerEl || !containerEl) {
        setDrawerLeft(0);
        return;
      }
      const containerRect = containerEl.getBoundingClientRect();
      const triggerRect = triggerEl.getBoundingClientRect();
      const drawerWidth =
        drawerEl.offsetWidth || drawerEl.getBoundingClientRect().width;
      if (containerRect.width <= 0) {
        setDrawerLeft(0);
        return;
      }
      const rawLeft = triggerRect.left - containerRect.left;
      const maxLeft = Math.max(0, containerRect.width - drawerWidth);
      const nextLeft = Math.max(
        0,
        Math.min(Math.round(rawLeft), Math.round(maxLeft)),
      );
      setDrawerLeft((prev) => (prev === nextLeft ? prev : nextLeft));
    };
    updatePosition();
    const containerEl =
      (drawerRef.current?.offsetParent as HTMLElement | null) ??
      drawerRef.current?.parentElement ??
      null;
    const observer =
      typeof ResizeObserver !== "undefined" && containerEl
        ? new ResizeObserver(updatePosition)
        : null;
    if (observer && containerEl) observer.observe(containerEl);
    window.addEventListener("resize", updatePosition);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", updatePosition);
    };
  }, [
    expanded,
    activeSubagents.length,
    activeBackgroundTasks.length,
    drawerRef,
    subagentsTriggerRef,
    backgroundTriggerRef,
  ]);

  if (!expanded) return null;

  const isSubagents = expanded === "subagents";
  const count = isSubagents
    ? activeSubagents.length
    : activeBackgroundTasks.length;

  return (
    <section
      id={drawerId}
      ref={drawerRef}
      className="composer-task-drawer"
      style={{ left: drawerLeft }}
      aria-label={isSubagents ? "运行中的子智能体" : "运行中的后台任务"}
    >
      <div className="composer-task-drawer-header">
        <div className="composer-task-drawer-heading">
          {isSubagents ? (
            <Bot size={14} aria-hidden="true" />
          ) : (
            <Terminal size={14} aria-hidden="true" />
          )}
          <span className="composer-task-drawer-title">
            {isSubagents ? "子智能体" : "后台任务"}
          </span>
          <span className="composer-task-drawer-count" aria-hidden="true">
            · {count}
          </span>
        </div>
        <div className="composer-task-drawer-actions">
          {isSubagents && onOpenSubagents && (
            <Button
              variant="ghost"
              size="xs"
              onClick={() => {
                collapse(false);
                onOpenSubagents();
              }}
            >
              查看全部
            </Button>
          )}
          <IconButton
            variant="ghost"
            size="xs"
            label="收起任务列表"
            title="收起"
            onClick={() => collapse(true)}
          >
            <ChevronDown size={14} />
          </IconButton>
        </div>
      </div>
      <div className="composer-task-drawer-list" role="list">
        {isSubagents
          ? activeSubagents.map((task) => {
              const role = task.agent_type?.trim();
              const meta = [
                role,
                task.status === "running" ? task.last_tool : null,
              ]
                .filter(Boolean)
                .join(" · ");
              const content = (
                <>
                  <span className="composer-task-row-lead">
                    <StatusSignal
                      status={
                        task.status === "paused" ? "waiting" : "background"
                      }
                    />
                  </span>
                  <span className="composer-task-row-main">
                    <span className="composer-task-row-title">
                      {task.title}
                    </span>
                    {meta && (
                      <span className="composer-task-row-meta">{meta}</span>
                    )}
                  </span>
                  <span className="composer-task-row-side">
                    <LiveTaskDuration
                      startedAt={task.started_at}
                      paused={hidden}
                      className="composer-task-row-duration"
                    />
                    {onOpenSubagent && (
                      <ChevronRight
                        size={13}
                        className="composer-task-row-arrow"
                        aria-hidden="true"
                      />
                    )}
                  </span>
                </>
              );
              return (
                <div
                  role="listitem"
                  key={task.id}
                  className="composer-task-item"
                >
                  {onOpenSubagent ? (
                    <button
                      type="button"
                      className="composer-task-row composer-task-row--interactive"
                      title={task.title}
                      onClick={() => {
                        collapse(false);
                        onOpenSubagent(task);
                      }}
                    >
                      {content}
                    </button>
                  ) : (
                    <div className="composer-task-row" title={task.title}>
                      {content}
                    </div>
                  )}
                </div>
              );
            })
          : activeBackgroundTasks.map((task) => {
              const startedAt = task.started_at ?? task.updated_at;
              const commandSnippet =
                task.command && task.command.trim() !== task.title.trim()
                  ? task.command.trim()
                  : "";
              const tip = commandSnippet
                ? `${task.title}\n$ ${commandSnippet}`
                : task.title;
              return (
                <div
                  role="listitem"
                  key={task.id}
                  className="composer-task-item"
                >
                  <div className="composer-task-row" title={tip}>
                    <span className="composer-task-row-lead">
                      <StatusSignal
                        status={
                          task.status === "paused" ? "waiting" : "background"
                        }
                      />
                    </span>
                    <span className="composer-task-row-main">
                      <span className="composer-task-row-title">
                        {task.title}
                      </span>
                      {commandSnippet ? (
                        <code className="composer-task-row-command">
                          {commandSnippet}
                        </code>
                      ) : (
                        task.summary?.trim() && (
                          <span className="composer-task-row-meta">
                            {task.summary}
                          </span>
                        )
                      )}
                    </span>
                    {Number.isFinite(startedAt) && (
                      <span className="composer-task-row-side">
                        <LiveTaskDuration
                          startedAt={startedAt}
                          paused={hidden}
                          className="composer-task-row-duration"
                        />
                      </span>
                    )}
                  </div>
                </div>
              );
            })}
      </div>
    </section>
  );
}
