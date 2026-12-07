import { ImageGallery } from "./ImageGallery";
import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { ArrowDown, Bot, ChevronRight } from "lucide-react";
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
import { CardList, EmptyState, FloatingPill, NoticeBanner } from "./ui";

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
  const selected = state.tasks.find((task) => task.id === taskId);
  const transcript = useSubagentTranscript(
    hostId,
    sessionId,
    taskId,
    active && connected && !!selected,
    !!selected && ["running", "paused"].includes(selected.status),
    selected?.updated_at,
    state.connectionVersion,
    state.serverId,
  );
  const root = useRef<HTMLDivElement>(null);
  const readingScope = JSON.stringify([hostId, sessionId, taskId]);
  const savedPosition =
    sessionId && taskId
      ? subagentTranscriptCache.getReadingPosition(hostId, sessionId, taskId)
      : undefined;
  const position = useRef({
    scope: readingScope,
    top: savedPosition?.top ?? 0,
    follow: savedPosition?.follow ?? true,
  });
  const previousRoot = useRef<HTMLDivElement | null>(null);
  const wasActive = useRef(false);
  const [away, setAway] = useState(!(savedPosition?.follow ?? true));
  useLayoutEffect(() => {
    if (position.current.scope !== readingScope) {
      const restored =
        sessionId && taskId
          ? subagentTranscriptCache.getReadingPosition(
              hostId,
              sessionId,
              taskId,
            )
          : undefined;
      position.current = {
        scope: readingScope,
        top: restored?.top ?? 0,
        follow: restored?.follow ?? true,
      };
    }
    setAway(!position.current.follow);
  }, [hostId, sessionId, taskId, readingScope]);
  useLayoutEffect(() => {
    const el = root.current;
    if (!active) {
      wasActive.current = false;
      return;
    }
    if (!selected || !el) return;
    if (position.current.follow) el.scrollTop = el.scrollHeight;
    else if (previousRoot.current !== el || !wasActive.current)
      el.scrollTop = position.current.top;
    wasActive.current = true;
    previousRoot.current = el;
  }, [transcript.events, selected?.id, active, selected?.status, readingScope]);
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
            id: `subagent-transcript:${hostId}:${sessionId}:${taskId}`,
            title: `${selected.title} 的过程无法读取`,
            error: transcript.error,
            pending: transcript.loading,
            retryToken: transcript.retryCount,
            action: { label: "重试", run: transcript.reload },
          },
          {
            id: `subagent-inline-ref:${hostId}:${sessionId}:${taskId}`,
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
  if (selected) {
    const working = subagentExecutionStatus(
      selected,
      sessionId ?? "",
      transcript.events,
      connected,
    );
    return (
      <div
        className="conversation subagent-conversation"
        aria-label={`${selected.title} 的对话`}
      >
        <div className="conversation-history">
          <div
            className="conversation-scroll"
            ref={root}
            onScroll={(e) => {
              const el = e.currentTarget;
              if (!active || !el.clientHeight) return;
              const follow =
                el.scrollHeight - el.clientHeight - el.scrollTop < 90;
              position.current = {
                scope: readingScope,
                top: el.scrollTop,
                follow,
              };
              if (sessionId && taskId) {
                subagentTranscriptCache.setReadingPosition(
                  hostId,
                  sessionId,
                  taskId,
                  { top: el.scrollTop, follow },
                );
              }
              setAway(!follow);
            }}
          >
            <div className="messages">
              <ImageGallery scope={readingScope} active={active}>
                <MessageActionsProvider value={openFile ? messageActions : {}}>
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
                    tone={selected.status === "failed" ? "danger" : "neutral"}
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
              if (sessionId && taskId) {
                subagentTranscriptCache.setReadingPosition(
                  hostId,
                  sessionId,
                  taskId,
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
    );
  }
  if (taskId)
    return (
      <div className="subagents-panel">
        <p className="subagent-empty">
          {state.loading
            ? "正在读取子智能体…"
            : state.error
              ? null
              : "此子智能体记录暂不可用"}
        </p>
      </div>
    );
  return (
    <div className="subagents-panel">
      {state.loading && !state.tasks.length && (
        <WorkingStatus label="正在读取子智能体…" animated />
      )}
      {!state.loading && !state.error && !state.tasks.length && (
        <EmptyState icon={<Bot size={20} />} title="当前对话尚未启动子智能体" />
      )}
      {(
        [
          [
            "已开启",
            state.tasks.filter((task) =>
              ["running", "paused"].includes(task.status),
            ),
          ],
          ["完成", state.tasks.filter((task) => task.status === "completed")],
          [
            "其他状态",
            state.tasks.filter(
              (task) =>
                !["running", "paused", "completed"].includes(task.status),
            ),
          ],
        ] as const
      ).map(
        ([label, tasks]) =>
          tasks.length > 0 && (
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
              <CardList className="subagent-list">
                {tasks.map((task) => (
                  <button
                    type="button"
                    key={task.id}
                    className="subagent-row"
                    onClick={() => onOpen?.(task)}
                  >
                    <span
                      className={`subagent-icon subagent-state ${task.status}`}
                      aria-hidden="true"
                    >
                      <Bot size={15} />
                    </span>
                    <span className="subagent-row-content">
                      <span className="subagent-title" title={task.title}>
                        {task.title}
                      </span>
                      <span className="subagent-metadata">
                        {task.agent_type?.trim() && (
                          <>
                            <span
                              className="subagent-type"
                              title={task.agent_type}
                            >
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
                ))}
              </CardList>
            </SubagentGroup>
          ),
      )}
      {state.truncated && (
        <p className="subagent-empty">
          远端服务仅返回部分子智能体记录，运行中任务优先。
        </p>
      )}
    </div>
  );
}
