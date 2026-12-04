import {
  Bot,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Terminal,
} from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { BackgroundTask, Subagent } from "./protocol";
import { formatSubagentDuration } from "./SubagentsPanel";
import { Button, Card, IconButton, StatusSignal } from "./ui";
import type { SubagentsState } from "./useSubagents";

export type ComposerTaskCategory = "subagents" | "background";

function isActiveStatus(status: Subagent["status"]): boolean {
  return status === "running" || status === "paused";
}

export interface ComposerTaskDockModel {
  drawerId: string;
  activeSubagents: Subagent[];
  activeBackgroundTasks: BackgroundTask[];
  expanded: ComposerTaskCategory | null;
  now: number;
  subagentsTriggerRef: React.RefObject<HTMLButtonElement | null>;
  backgroundTriggerRef: React.RefObject<HTMLButtonElement | null>;
  toggle: (category: ComposerTaskCategory) => void;
  collapse: (restoreFocus?: boolean) => void;
}

export function useComposerTaskDock(
  scope: string,
  subagents: SubagentsState | undefined,
  hidden = false,
): ComposerTaskDockModel {
  const drawerId = useId();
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

  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!expanded || hidden) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [expanded, hidden]);

  const toggle = (category: ComposerTaskCategory) => {
    setNow(Date.now());
    setExpandedState((current) => {
      const currentCategory = current.scope === scope ? current.category : null;
      return {
        scope,
        category: currentCategory === category ? null : category,
      };
    });
  };

  const collapse = (restoreFocus = false) => {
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
  };

  return {
    drawerId,
    activeSubagents,
    activeBackgroundTasks,
    expanded,
    now,
    subagentsTriggerRef,
    backgroundTriggerRef,
    toggle,
    collapse,
  };
}

export function ComposerTaskTriggers({
  dock,
}: {
  dock: ComposerTaskDockModel;
}) {
  const { activeSubagents, activeBackgroundTasks, expanded, drawerId, toggle } =
    dock;
  if (activeSubagents.length === 0 && activeBackgroundTasks.length === 0) {
    return null;
  }
  const subagentsRunning = activeSubagents.some(
    (item) => item.status === "running",
  );
  const backgroundRunning = activeBackgroundTasks.some(
    (item) => item.status === "running",
  );

  return (
    <div
      className="composer-task-triggers"
      role="group"
      aria-label="运行中的任务"
    >
      {activeSubagents.length > 0 && (
        <button
          ref={dock.subagentsTriggerRef}
          type="button"
          className="ui-btn ui-btn--subtle ui-btn--sm composer-task-trigger"
          aria-expanded={expanded === "subagents"}
          aria-controls={expanded === "subagents" ? drawerId : undefined}
          data-active={expanded === "subagents" ? "true" : undefined}
          onClick={() => toggle("subagents")}
        >
          <StatusSignal
            status={subagentsRunning ? "running" : "waiting"}
            label={subagentsRunning ? "运行中" : "已暂停"}
          />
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
          className="ui-btn ui-btn--subtle ui-btn--sm composer-task-trigger"
          aria-expanded={expanded === "background"}
          aria-controls={expanded === "background" ? drawerId : undefined}
          data-active={expanded === "background" ? "true" : undefined}
          onClick={() => toggle("background")}
        >
          <StatusSignal
            status={backgroundRunning ? "running" : "waiting"}
            label={backgroundRunning ? "运行中" : "已暂停"}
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
    activeSubagents,
    activeBackgroundTasks,
    now,
    collapse,
  } = dock;
  if (!expanded) return null;

  const isSubagents = expanded === "subagents";
  const count = isSubagents
    ? activeSubagents.length
    : activeBackgroundTasks.length;

  return (
    <Card
      id={drawerId}
      className="composer-task-drawer"
      aria-label={isSubagents ? "运行中的子智能体" : "运行中的后台任务"}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation();
          collapse(true);
        }
      }}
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
            <Button variant="ghost" size="xs" onClick={onOpenSubagents}>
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
              const duration =
                task.started_at !== null
                  ? formatSubagentDuration(Math.max(0, now - task.started_at))
                  : "";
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
                      status={task.status === "paused" ? "waiting" : "running"}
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
                    {duration && (
                      <span className="composer-task-row-duration">
                        {duration}
                      </span>
                    )}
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
                      onClick={() => onOpenSubagent(task)}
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
              const duration = Number.isFinite(startedAt)
                ? formatSubagentDuration(Math.max(0, now - startedAt))
                : "";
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
                      {task.status === "paused" ? (
                        <StatusSignal status="waiting" />
                      ) : (
                        <Terminal
                          size={13.5}
                          className="composer-task-row-icon"
                          aria-hidden="true"
                        />
                      )}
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
                    {duration && (
                      <span className="composer-task-row-side">
                        <span className="composer-task-row-duration">
                          {duration}
                        </span>
                      </span>
                    )}
                  </div>
                </div>
              );
            })}
      </div>
    </Card>
  );
}
