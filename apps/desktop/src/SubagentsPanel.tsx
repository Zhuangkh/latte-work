import { ImageGallery } from "./ImageGallery";
import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  ArrowDown,
  Bot,
  Check,
  ChevronRight,
  List,
  Square,
} from "lucide-react";
import { MessageActionsProvider, MessageContent } from "./MessageContent";
import { WorkingStatus } from "./WorkingStatus";
import type { Event, Subagent, SubagentStatus } from "./protocol";
import { useSessionMessageActions } from "./useSessionMessageActions";
import type { SubagentsState } from "./useSubagents";
import { useSubagentTranscript } from "./useSubagentTranscript";
import { subagentTranscriptCache } from "./subagentTranscriptCache";
import { SubagentTranscript } from "./SubagentTranscript";
import { subagentExecutionStatus } from "./executionStatus";
import { useStatusIssues } from "./statusNotices";
import { useTaskDisclosure } from "./useTaskDisclosure";
import {
  CardList,
  EmptyState,
  FloatingPill,
  IconButton,
  NoticeBanner,
  StatusSignal,
  Subbar,
} from "./ui";

export const SUBAGENTS_SPLIT_MIN_WIDTH = 560;

function SubagentGroup({
  label,
  count,
  scope,
  children,
}: {
  label: string;
  count: number;
  scope?: string;
  children: ReactNode;
}) {
  const id = useId();
  const [open, toggle] = useTaskDisclosure(scope, label, label !== "完成");
  return (
    <section aria-label={label}>
      <h2 className="subagent-group-label">
        <button
          type="button"
          className="subagent-group-toggle"
          aria-expanded={open}
          aria-controls={id}
          onClick={toggle}
        >
          <span>
            {label} · {count}
          </span>
          <ChevronRight size={14} className="disclosure-chevron" />
        </button>
      </h2>
      <div id={id} hidden={!open}>
        {children}
      </div>
    </section>
  );
}

export const subagentLabels: Record<SubagentStatus, string> = {
  running: "处理中",
  paused: "已暂停",
  completed: "已完成",
  failed: "执行失败",
  stopped: "已停止",
  unknown: "状态待确认",
};

export function formatSubagentDuration(milliseconds: number): string {
  if (!Number.isFinite(milliseconds)) return "";
  const totalSeconds = Math.max(0, Math.floor(milliseconds / 1000));
  if (totalSeconds < 60) return `${totalSeconds}s`;
  const days = Math.floor(totalSeconds / 86400);
  const hours = Math.floor((totalSeconds % 86400) / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  return [
    days > 0 ? `${days}d` : "",
    hours > 0 ? `${hours}h` : "",
    minutes > 0 ? `${minutes}m` : "",
    seconds > 0 ? `${seconds}s` : "",
  ]
    .filter(Boolean)
    .join("");
}

export function subagentCounts(tasks: Subagent[]) {
  return {
    active: tasks.filter(
      (task) => task.status === "running" || task.status === "paused",
    ).length,
    completed: tasks.filter((task) => task.status === "completed").length,
    other: tasks.filter(
      (task) => !["running", "paused", "completed"].includes(task.status),
    ).length,
  };
}

function SubagentAge({
  task,
  panelActive,
}: {
  task: Subagent;
  panelActive: boolean;
}) {
  const isLive = task.status === "running" || task.status === "paused";
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!panelActive || !isLive || task.started_at === null) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [panelActive, isLive, task.started_at]);
  if (task.started_at === null) return null;
  const end = isLive ? now : task.updated_at;
  return <>{formatSubagentDuration(end - task.started_at)}</>;
}

function SubagentStatusGlyph({
  status,
  animated = true,
}: {
  status: SubagentStatus;
  animated?: boolean;
}) {
  if (status === "running") {
    return <StatusSignal status="running" animated={animated} />;
  }
  if (status === "paused") {
    return <StatusSignal status="waiting" />;
  }
  if (status === "failed") {
    return <StatusSignal status="failed" />;
  }
  if (status === "unknown") {
    return <StatusSignal status="unknown" />;
  }
  if (status === "completed") {
    return (
      <Check
        size={13.5}
        className="subagent-glyph-completed"
        aria-hidden="true"
      />
    );
  }
  return (
    <Square size={11.5} className="subagent-glyph-stopped" aria-hidden="true" />
  );
}

export function SubagentsTaskList({
  state,
  selectedId,
  onSelect,
  hostId = "",
  sessionId,
  active = false,
  embedded = false,
}: {
  state: SubagentsState;
  selectedId?: string;
  onSelect?: (task: Subagent) => void;
  hostId?: string;
  sessionId?: string;
  active?: boolean;
  embedded?: boolean;
}) {
  const groups = [
    [
      "已开启",
      state.tasks.filter((task) => ["running", "paused"].includes(task.status)),
    ],
    ["完成", state.tasks.filter((task) => task.status === "completed")],
    [
      "其他状态",
      state.tasks.filter(
        (task) => !["running", "paused", "completed"].includes(task.status),
      ),
    ],
  ] as const;

  return (
    <div className="subagents-panel">
      {groups.map(([label, tasks]) => {
        if (!tasks.length) return null;
        const rows = tasks.map((task) => {
          const isSelected = !embedded && selectedId === task.id;
          return (
            <button
              type="button"
              key={task.id}
              className="subagent-row"
              data-selected={isSelected ? "true" : undefined}
              aria-current={isSelected ? "true" : undefined}
              onClick={() => onSelect?.(task)}
            >
              {embedded ? (
                <span
                  className={`subagent-icon subagent-state ${task.status}`}
                  aria-hidden="true"
                >
                  <Bot size={15} />
                </span>
              ) : (
                <span className="subagent-rail-lead" aria-hidden="true">
                  <SubagentStatusGlyph
                    status={task.status}
                    animated={active && task.status === "running"}
                  />
                </span>
              )}
              <span className="subagent-row-content">
                <span className="subagent-title" title={task.title}>
                  {task.title}
                </span>
                <span className="subagent-metadata">
                  {task.agent_type?.trim() && (
                    <>
                      <span className="subagent-type" title={task.agent_type}>
                        {task.agent_type}
                      </span>
                      <span aria-hidden="true"> · </span>
                    </>
                  )}
                  <span className={`subagent-state ${task.status}`}>
                    {subagentLabels[task.status]}
                    {task.status === "running" &&
                      task.last_tool &&
                      ` · ${task.last_tool}`}
                  </span>
                </span>
              </span>
              <span className="subagent-age">
                <SubagentAge task={task} panelActive={active} />
              </span>
            </button>
          );
        });
        return (
          <SubagentGroup
            key={label}
            label={label}
            count={tasks.length}
            scope={
              sessionId
                ? JSON.stringify(["subagents", hostId, sessionId])
                : undefined
            }
          >
            {embedded ? (
              <CardList className="subagent-list">{rows}</CardList>
            ) : (
              <div className="subagent-list">{rows}</div>
            )}
          </SubagentGroup>
        );
      })}
      {state.truncated && (
        <p className="subagent-empty">
          远端服务仅返回部分子智能体记录，运行中任务优先。
        </p>
      )}
    </div>
  );
}

function measureContainerWidth(element: HTMLElement | null): number {
  if (!element) return 0;
  return (
    element.clientWidth || Math.round(element.getBoundingClientRect().width)
  );
}

export function SubagentsPanel({
  state,
  onOpen,
  taskId,
  hostId = "",
  sessionId,
  projectId,
  projectPath,
  parentEvents,
  openFile,
  active = false,
  connected = true,
}: {
  state: SubagentsState;
  onOpen?: (task: Subagent) => void;
  taskId?: string;
  hostId?: string;
  sessionId?: string;
  projectId?: string;
  projectPath?: string;
  parentEvents?: readonly Event[];
  openFile?: (path: string) => void;
  active?: boolean;
  connected?: boolean;
}) {
  const railId = useId();
  const workspaceRef = useRef<HTMLDivElement>(null);
  const [isNarrow, setIsNarrow] = useState(false);
  const [wideRailOpen, setWideRailOpen] = useState(true);
  const [narrowDrawerOpen, setNarrowDrawerOpen] = useState(false);

  const panelScope = JSON.stringify([hostId, sessionId]);
  const [selectionState, setSelectionState] = useState<{
    scope: string;
    propTaskId: string | undefined;
    pinnedTaskId: string | undefined;
  }>(() => ({
    scope: panelScope,
    propTaskId: taskId,
    pinnedTaskId: taskId,
  }));

  let effectivePinnedId = selectionState.pinnedTaskId;
  if (
    selectionState.scope !== panelScope ||
    selectionState.propTaskId !== taskId
  ) {
    effectivePinnedId = taskId;
  }

  const explicitSelected = effectivePinnedId
    ? state.tasks.find((task) => task.id === effectivePinnedId)
    : undefined;
  const defaultSelected =
    state.tasks.find(
      (task) => task.status === "running" || task.status === "paused",
    ) ?? state.tasks[0];
  const selected = explicitSelected ?? defaultSelected;
  const selectedTaskId = selected?.id;
  const nextPinnedId = selected ? selected.id : effectivePinnedId;

  if (
    selectionState.scope !== panelScope ||
    selectionState.propTaskId !== taskId ||
    selectionState.pinnedTaskId !== nextPinnedId
  ) {
    setSelectionState({
      scope: panelScope,
      propTaskId: taskId,
      pinnedTaskId: nextPinnedId,
    });
  }

  useLayoutEffect(() => {
    const el = workspaceRef.current;
    if (!el) return;
    const initialWidth = measureContainerWidth(el);
    if (initialWidth > 0) {
      setIsNarrow(initialWidth < SUBAGENTS_SPLIT_MIN_WIDTH);
    }
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const entryWidth = entries[0]?.contentRect?.width;
      const width =
        entryWidth && entryWidth > 0
          ? Math.round(entryWidth)
          : measureContainerWidth(el);
      if (width > 0) {
        const nextNarrow = width < SUBAGENTS_SPLIT_MIN_WIDTH;
        setIsNarrow((prev) => {
          if (prev !== nextNarrow && nextNarrow) {
            setNarrowDrawerOpen(false);
          }
          return nextNarrow;
        });
      }
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [state.tasks.length > 0]);

  const listVisible = isNarrow ? narrowDrawerOpen : wideRailOpen;

  useEffect(() => {
    if (!isNarrow || !narrowDrawerOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        setNarrowDrawerOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [isNarrow, narrowDrawerOpen]);

  const transcript = useSubagentTranscript(
    hostId,
    sessionId,
    selectedTaskId,
    active && connected && !!selected,
    !!selected && ["running", "paused"].includes(selected.status),
    selected?.updated_at,
    state.connectionVersion,
    state.serverId,
  );
  const root = useRef<HTMLDivElement>(null);
  const readingScope = JSON.stringify([hostId, sessionId, selectedTaskId]);
  const savedPosition =
    sessionId && selectedTaskId
      ? subagentTranscriptCache.getReadingPosition(
          hostId,
          sessionId,
          selectedTaskId,
        )
      : undefined;
  const position = useRef({
    scope: readingScope,
    top: savedPosition?.top ?? 0,
    follow: savedPosition?.follow ?? true,
  });
  const previousRoot = useRef<HTMLDivElement | null>(null);
  const wasActive = useRef(false);
  const appliedScroll = useRef<{
    root: HTMLDivElement | null;
    scope: string;
    settled: boolean;
  }>({ root: null, scope: "", settled: false });
  const programmaticScroll = useRef<{
    top: number;
    height: number;
  } | null>(null);
  const [away, setAway] = useState(!(savedPosition?.follow ?? true));

  useLayoutEffect(() => {
    if (position.current.scope !== readingScope) {
      const restored =
        sessionId && selectedTaskId
          ? subagentTranscriptCache.getReadingPosition(
              hostId,
              sessionId,
              selectedTaskId,
            )
          : undefined;
      position.current = {
        scope: readingScope,
        top: restored?.top ?? 0,
        follow: restored?.follow ?? true,
      };
    }
    setAway(!position.current.follow);
  }, [hostId, sessionId, selectedTaskId, readingScope]);

  useLayoutEffect(() => {
    const el = root.current;
    if (!active) {
      wasActive.current = false;
      appliedScroll.current = { root: null, scope: "", settled: false };
      programmaticScroll.current = null;
      return;
    }
    if (!selected || !el) return;
    const scopeChanged =
      previousRoot.current !== el ||
      !wasActive.current ||
      appliedScroll.current.root !== el ||
      appliedScroll.current.scope !== readingScope;
    const allPagesLoaded =
      !sessionId || (transcript.page > 0 && !transcript.readingMore);

    let frame1 = 0;
    let frame2 = 0;
    const armProgrammaticEchoGuard = () => {
      programmaticScroll.current = {
        top: el.scrollTop,
        height: el.scrollHeight,
      };
      frame1 = requestAnimationFrame(() => {
        frame2 = requestAnimationFrame(() => {
          programmaticScroll.current = null;
        });
      });
    };

    if (position.current.follow) {
      el.scrollTop = el.scrollHeight;
      armProgrammaticEchoGuard();
      appliedScroll.current = {
        root: el,
        scope: readingScope,
        settled: allPagesLoaded && !transcript.loading,
      };
    } else if (scopeChanged || !appliedScroll.current.settled) {
      el.scrollTop = position.current.top;
      armProgrammaticEchoGuard();
      const targetReached =
        !el.clientHeight || Math.abs(el.scrollTop - position.current.top) <= 1;
      appliedScroll.current = {
        root: el,
        scope: readingScope,
        settled: allPagesLoaded && (!transcript.loading || targetReached),
      };
    }
    wasActive.current = true;
    previousRoot.current = el;
    return () => {
      if (frame1) cancelAnimationFrame(frame1);
      if (frame2) cancelAnimationFrame(frame2);
    };
  }, [
    transcript.events,
    transcript.loading,
    transcript.page,
    transcript.readingMore,
    selected?.id,
    active,
    selected?.status,
    sessionId,
    readingScope,
  ]);

  const [inlineRefError, setInlineRefError] = useState("");
  const messageActions = useSessionMessageActions({
    hostId,
    projectId: openFile ? projectId : undefined,
    projectRoot: projectPath,
    events: transcript.events,
    parentEvents,
    openFile,
    reportError: setInlineRefError,
  });

  useStatusIssues(
    active && selected
      ? [
          {
            id: `subagent-transcript:${hostId}:${sessionId}:${selected.id}`,
            title: `${selected.title} 的过程无法读取`,
            error: transcript.error,
            pending: transcript.loading,
            retryToken: transcript.retryCount,
            action: { label: "重试", run: transcript.reload },
          },
          {
            id: `subagent-inline-ref:${hostId}:${sessionId}:${selected.id}`,
            title: "无法打开引用的文件",
            error: inlineRefError,
            action: { label: "知道了", run: () => setInlineRefError("") },
          },
        ]
      : [],
  );

  const settledElapsed = (task: Subagent) => {
    if (task.started_at === null) return "";
    if (["running", "paused"].includes(task.status)) return "";
    return formatSubagentDuration(task.updated_at - task.started_at);
  };

  if (!selected) {
    return (
      <div className="subagents-workspace" ref={workspaceRef}>
        <div className="subagents-empty-stage">
          {state.loading ? (
            <WorkingStatus label="正在读取子智能体…" animated />
          ) : !state.error ? (
            <EmptyState
              icon={<Bot size={20} />}
              title="当前对话尚未启动子智能体"
              description="当主对话派发并行探索、代码审查或验证子任务时，实时执行过程与历史记录会在这里自动展开。"
            />
          ) : taskId ? (
            <p className="subagent-empty">此子智能体记录暂不可用</p>
          ) : null}
        </div>
      </div>
    );
  }

  const working = subagentExecutionStatus(
    selected,
    sessionId ?? "",
    transcript.events,
    connected,
  );
  const selectedIndex = Math.max(
    0,
    state.tasks.findIndex((task) => task.id === selected.id),
  );
  const roleLabel = selected.agent_type?.trim();
  const hasDuration = selected.started_at !== null;
  const toggleList = () => {
    if (isNarrow) setNarrowDrawerOpen((open) => !open);
    else setWideRailOpen((open) => !open);
  };

  return (
    <div
      className="subagents-workspace"
      ref={workspaceRef}
      data-layout={isNarrow ? "narrow" : "wide"}
    >
      <Subbar className="subagents-subbar">
        <div className="subagents-subbar-current">
          <span className="subagents-subbar-signal">
            <SubagentStatusGlyph
              status={selected.status}
              animated={
                connected && selected.status === "running" && (!working || away)
              }
            />
          </span>
          <span className="subagents-subbar-title" title={selected.title}>
            {selected.title}
          </span>
          {(roleLabel || hasDuration) && (
            <span className="subagents-subbar-meta">
              <span aria-hidden="true">·</span>
              {roleLabel && (
                <span className="subagents-subbar-role" title={roleLabel}>
                  {roleLabel}
                </span>
              )}
              {roleLabel && hasDuration && <span aria-hidden="true">·</span>}
              {hasDuration && (
                <SubagentAge task={selected} panelActive={active} />
              )}
            </span>
          )}
        </div>
        <div className="subagents-subbar-actions">
          <span
            className="subagents-subbar-index"
            aria-label={`第 ${selectedIndex + 1} 个，共 ${state.tasks.length} 个`}
          >
            {selectedIndex + 1}/{state.tasks.length}
          </span>
          <IconButton
            size="sm"
            className="subagents-list-toggle"
            label="子智能体列表"
            title={listVisible ? "收起子智能体列表" : "展开子智能体列表"}
            active={listVisible}
            aria-pressed={listVisible}
            aria-expanded={listVisible}
            aria-controls={railId}
            onClick={toggleList}
          >
            <List size={15} aria-hidden="true" />
          </IconButton>
        </div>
      </Subbar>
      <div className="subagents-body">
        <div className="subagents-detail">
          <div
            className="conversation subagent-conversation"
            aria-label={`${selected.title} 的对话`}
          >
            <div className="conversation-history">
              <div
                className="conversation-scroll"
                ref={root}
                onWheel={(e) => {
                  programmaticScroll.current = null;
                  appliedScroll.current = {
                    root: e.currentTarget,
                    scope: readingScope,
                    settled: true,
                  };
                }}
                onTouchMove={(e) => {
                  programmaticScroll.current = null;
                  appliedScroll.current = {
                    root: e.currentTarget,
                    scope: readingScope,
                    settled: true,
                  };
                }}
                onPointerDown={(e) => {
                  if (e.target !== e.currentTarget) return;
                  programmaticScroll.current = null;
                  appliedScroll.current = {
                    root: e.currentTarget,
                    scope: readingScope,
                    settled: true,
                  };
                }}
                onScroll={(e) => {
                  const el = e.currentTarget;
                  if (!active || !el.clientHeight) return;
                  if (!appliedScroll.current.settled) return;
                  if (
                    programmaticScroll.current !== null &&
                    el.scrollHeight === programmaticScroll.current.height &&
                    Math.abs(el.scrollTop - programmaticScroll.current.top) <= 1
                  ) {
                    return;
                  }
                  const follow =
                    el.scrollHeight - el.clientHeight - el.scrollTop < 90;
                  position.current = {
                    scope: readingScope,
                    top: el.scrollTop,
                    follow,
                  };
                  if (sessionId && selectedTaskId) {
                    subagentTranscriptCache.setReadingPosition(
                      hostId,
                      sessionId,
                      selectedTaskId,
                      { top: el.scrollTop, follow },
                    );
                  }
                  setAway(!follow);
                }}
              >
                <div className="messages">
                  <ImageGallery scope={readingScope} active={active}>
                    <MessageActionsProvider
                      value={openFile ? messageActions : {}}
                    >
                      {sessionId ? (
                        <SubagentTranscript
                          key={readingScope}
                          hostId={hostId}
                          sessionId={sessionId}
                          task={selected}
                          events={transcript.events}
                          prompt={transcript.prompt}
                          projectPath={projectPath}
                          elapsed={settledElapsed(selected)}
                          incomplete={transcript.incomplete}
                          readingMore={transcript.readingMore}
                          truncatedEvents={transcript.truncatedEvents}
                        />
                      ) : selected.summary ? (
                        <article className="markdown subagent-result">
                          <MessageContent text={selected.summary} />
                        </article>
                      ) : !working ? (
                        <p className="subagent-empty">尚未上报结果</p>
                      ) : null}
                    </MessageActionsProvider>
                  </ImageGallery>
                  {!selected.summary &&
                    ["failed", "stopped"].includes(selected.status) && (
                      <NoticeBanner
                        tone={
                          selected.status === "failed" ? "danger" : "neutral"
                        }
                      >
                        {subagentLabels[selected.status]}
                      </NoticeBanner>
                    )}
                  {working && (
                    <WorkingStatus
                      label={working}
                      animated={connected && selected.status === "running"}
                    />
                  )}
                </div>
              </div>
            </div>
            {away && (
              <FloatingPill
                className="return-latest"
                aria-label="回到最新"
                title="回到最新"
                onClick={() => {
                  position.current.follow = true;
                  if (sessionId && selectedTaskId) {
                    subagentTranscriptCache.setReadingPosition(
                      hostId,
                      sessionId,
                      selectedTaskId,
                      { top: position.current.top, follow: true },
                    );
                  }
                  setAway(false);
                  root.current?.scrollTo({ top: root.current.scrollHeight });
                }}
              >
                <ArrowDown size={14} />
                <span>回到最新</span>
              </FloatingPill>
            )}
          </div>
        </div>
        {isNarrow && listVisible && (
          <div
            className="subagents-drawer-scrim"
            aria-hidden="true"
            onClick={() => setNarrowDrawerOpen(false)}
          />
        )}
        <aside
          id={railId}
          className="subagents-rail"
          aria-label="子智能体列表"
          hidden={!listVisible}
        >
          <SubagentsTaskList
            state={state}
            selectedId={selected.id}
            hostId={hostId}
            sessionId={sessionId}
            active={active && listVisible}
            onSelect={(task) => {
              setSelectionState({
                scope: panelScope,
                propTaskId: taskId,
                pinnedTaskId: task.id,
              });
              if (isNarrow) setNarrowDrawerOpen(false);
              onOpen?.(task);
            }}
          />
        </aside>
      </div>
    </div>
  );
}
