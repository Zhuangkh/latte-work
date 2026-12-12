import { shortcutLabel } from "./shortcutLabel";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { readStorageItem } from "./storageMigration";
import { useListReorder } from "./useListReorder";
import { pinnedOrderKey } from "./pinnedOrder";
import { useProjectReorder } from "./useProjectReorder";
import { projectOrderKey } from "./projectOrder";
import {
  Plus,
  Boxes,
  Folder,
  FolderOpen,
  ChevronDown,
  ChevronRight,
  Settings2,
  Pin,
  Archive,
  SquarePen,
  MoreHorizontal,
  PinOff,
  ArchiveRestore,
} from "lucide-react";
import { IconButton, StatusSignal } from "./ui";
import { BrandLogo } from "./BrandLogo";
import { SidebarToggle } from "./SidebarToggle";
import { WorkingStatus } from "./WorkingStatus";
import { SessionHoverCard, ProjectHoverCard } from "./SidebarHoverCard";
import { SessionTitle } from "./SessionTitle";
import { agentSessionLabels, agentSessionState } from "./agentSessionState";
import { useHistoryLoadingIndicator } from "./useHistoryLoadingIndicator";
import { SessionActions } from "./SessionActions";
import {
  hasActiveSideChat,
  recentSessions,
  sessionSidebarActivity,
  type HostedSession,
} from "./sessionNavigation";
import { sameSessionList } from "./sessionEquality";
import {
  applyStatesToProjectSessions,
  HOST_SESSION_STATES_EVENT,
  SESSION_STATES_RESET_LIMIT,
  type HostSessionStatesDetail,
} from "./sessionStateSync";
import { useRecentSessions } from "./useRecentSessions";
import { useStatusIssues, type StatusIssue } from "./statusNotices";
import { ProjectActions } from "./ProjectActions";
import { RemoteProjectIcon } from "./RemoteProjectIcon";
import type { HostedProject } from "./projectCatalog";
import { message, request } from "./api";
import { statusNames } from "./Conversation";
import type { Session } from "./protocol";
import type { SubagentsState } from "./useSubagents";
import type { Workbench } from "./useWorkbench";
const PROJECT_SESSION_LIMIT = 5;
const PROJECT_EXPANSION_KEY = "continue.project-expansion.v1";

function readProjectExpansion(): Record<string, boolean> {
  try {
    const saved: unknown = JSON.parse(
      readStorageItem(PROJECT_EXPANSION_KEY) ?? "null",
    );
    return saved && typeof saved === "object" && !Array.isArray(saved)
      ? Object.fromEntries(
          Object.entries(saved).filter(
            ([, value]) => typeof value === "boolean",
          ),
        )
      : {};
  } catch {
    return {};
  }
}

export function Sidebar({
  state,
  subagents,
  historyPending = state.historyLoading,
  statusCenter,
}: {
  state: Workbench;
  subagents?: SubagentsState;
  historyPending?: boolean;
  statusCenter?: React.ReactNode;
}) {
  const visible = state.sidebarOpen;
  const loadingScope = JSON.stringify([
    state.hostId,
    state.sessionId,
    state.viewRevision,
  ]);
  const loading = useHistoryLoadingIndicator(!!historyPending, loadingScope);
  const [actionBusy, setActionBusy] = useState<string | null>(null);
  const [sessionContext, setSessionContext] = useState<{
    session: HostedSession;
    point: { x: number; y: number };
  } | null>(null);
  const [context, setContext] = useState<{
    project: HostedProject;
    point: { x: number; y: number };
  } | null>(null);
  useEffect(() => {
    if (!visible) {
      setSessionContext(null);
      setContext(null);
    }
  }, [visible]);
  const [expandedProjects, setExpandedProjects] =
    useState(readProjectExpansion);
  useEffect(() => {
    try {
      localStorage.setItem(
        PROJECT_EXPANSION_KEY,
        JSON.stringify(expandedProjects),
      );
    } catch {
      /* Nonessential presentation preference. */
    }
  }, [expandedProjects]);
  const [showAllProjects, setShowAllProjects] = useState<
    Record<string, boolean>
  >({});
  const [sessionCache, setSessionCache] = useState<Record<string, Session[]>>(
    {},
  );
  const [loadingProjects, setLoadingProjects] = useState<
    Record<string, boolean>
  >({});
  const [projectErrors, setProjectErrors] = useState<Record<string, string>>(
    {},
  );
  const [sections, setSections] = useState(() => {
    const defaults = { pinned: true, projects: true, recent: true };
    try {
      const value: unknown = JSON.parse(
        readStorageItem("continue.sidebar-sections.v1") ?? "null",
      );
      if (!value || typeof value !== "object") return defaults;
      return {
        pinned:
          "pinned" in value && typeof value.pinned === "boolean"
            ? value.pinned
            : true,
        projects:
          "projects" in value && typeof value.projects === "boolean"
            ? value.projects
            : true,
        recent:
          "recent" in value && typeof value.recent === "boolean"
            ? value.recent
            : true,
      };
    } catch {
      return defaults;
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem(
        "continue.sidebar-sections.v1",
        JSON.stringify(sections),
      );
    } catch {
      /* Nonessential presentation preference. */
    }
  }, [sections]);
  const sectionToggle = (key: keyof typeof sections, label: string) => (
    <button
      className="section-toggle"
      aria-expanded={sections[key]}
      aria-controls={`sidebar-${key}`}
      onClick={() => setSections((old) => ({ ...old, [key]: !old[key] }))}
    >
      {label}
      {sections[key] ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
    </button>
  );
  const {
    hosts,
    hostId,
    connected,
    createSession,
    setError,
    projects,
    projectId,
    openProject,
    hostErrors,
    sessions,
    sessionId,
    setModal,
  } = state;
  const reorder = useProjectReorder({
    projects,
    enabled: visible && sections.projects && !state.modal,
    onMove: state.moveProject,
  });
  const pinReorder = useListReorder({
    items: state.pinned,
    enabled: visible && sections.pinned && !state.modal,
    onMove: state.movePinnedSession,
    rowSelector: ".session-item[data-pinned-key]",
    rowKey: "pinnedKey",
    label: (session) => session.title,
  });
  useEffect(() => {
    if (reorder.drag || pinReorder.drag) {
      setSessionContext(null);
      setContext(null);
    }
  }, [!!reorder.drag, !!pinReorder.drag]);
  const connectionStatus = (id: string) =>
    state.hostConnectionStatus?.(id) ??
    (hostErrors[id]
      ? "failed"
      : (state.isHostConnected?.(id) ?? (id === hostId && connected))
        ? "connected"
        : "connecting");
  const selectedIsPinned = state.pinned.some(
    (s) =>
      s.hostId === hostId && s.project_id === projectId && s.id === sessionId,
  );
  useEffect(() => {
    if (!projectId || !sessionId || sections.recent || selectedIsPinned) return;
    const key = projectOrderKey({ hostId, id: projectId });
    setExpandedProjects((old) =>
      old[key] === undefined ? { ...old, [key]: true } : old,
    );
  }, [hostId, projectId, sessionId, sections.recent, selectedIsPinned]);
  const recent = useRecentSessions(
    hosts
      .filter((host) => connectionStatus(host.id) === "connected")
      .map((host) => host.id),
    sections.recent && visible,
    state.hostConnectionVersions,
    state.supportsIncrementalSync,
  );
  const recentRows = recentSessions(
    Object.fromEntries(
      hosts.map((host) => [host.id, recent.hosts[host.id]?.sessions ?? []]),
    ),
    projects,
    hostId,
    sessions,
    state.pinned,
  );
  const activeProjectSelection = useRef({ hostId, projectId, connected });
  activeProjectSelection.current = { hostId, projectId, connected };
  const manualFetchGen = useRef(new Map<string, number>());
  const unmounted = useRef(false);
  useEffect(() => {
    unmounted.current = false;
    return () => {
      unmounted.current = true;
    };
  }, []);
  useEffect(() => {
    if (!projectId || !connected) return;
    const key = `${hostId}:${projectId}`;
    setSessionCache((old) =>
      sameSessionList(old[key], sessions) ? old : { ...old, [key]: sessions },
    );
  }, [hostId, projectId, connected, sessions]);
  const backgroundProjects = JSON.stringify(
    projects
      .filter(
        (p) =>
          (p.hostId !== hostId || p.id !== projectId) &&
          connectionStatus(p.hostId) === "connected",
      )
      .map((p) => ({
        hostId: p.hostId,
        id: p.id,
        connectionVersion: state.hostConnectionVersions?.[p.hostId] ?? 0,
      })),
  );
  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    const fetchGen = new Map<string, number>();
    const activeFetches = new Map<
      string,
      {
        gen: number;
        hostId: string;
        frames: Extract<
          HostSessionStatesDetail["frame"],
          { kind: "session_states" }
        >[];
      }
    >();
    const fetchProjects = async (targets: { hostId: string; id: string }[]) => {
      for (const project of targets) {
        if (disposed) return;
        const key = `${project.hostId}:${project.id}`;
        const gen = (fetchGen.get(key) ?? 0) + 1;
        fetchGen.set(key, gen);
        const tracker = {
          gen,
          hostId: project.hostId,
          frames: [] as HostSessionStatesDetail["frame"][],
        };
        activeFetches.set(key, tracker);
        try {
          const result = await request(project.hostId, {
            method: "sessions",
            project_id: project.id,
          });
          if (
            !disposed &&
            result.kind === "sessions" &&
            fetchGen.get(key) === gen
          ) {
            let reconciled = result.sessions;
            for (const frame of tracker.frames) {
              reconciled = applyStatesToProjectSessions(
                reconciled,
                project.id,
                frame,
              );
            }
            // Commit this project's reconciled snapshot before releasing its
            // in-flight frame tracker so subsequent host deltas (while sibling
            // projects are still fetching) always layer on top of it.
            setSessionCache((old) =>
              sameSessionList(old[key], reconciled)
                ? old
                : { ...old, [key]: reconciled },
            );
          }
        } catch {
          // Keep the last known state; reconnect remains an explicit host action.
        } finally {
          if (activeFetches.get(key)?.gen === gen) {
            activeFetches.delete(key);
          }
        }
      }
    };
    const refresh = async (fromTimer = false) => {
      if (fromTimer && document.visibilityState === "hidden") {
        if (!disposed) timer = setTimeout(() => void refresh(true), 5000);
        return;
      }
      const targets: { hostId: string; id: string }[] =
        JSON.parse(backgroundProjects);
      const legacyTargets = targets.filter(
        (p) => !fromTimer || state.supportsIncrementalSync?.(p.hostId) !== true,
      );
      await fetchProjects(legacyTargets);
      if (!disposed) {
        const anyLegacy = (
          JSON.parse(backgroundProjects) as { hostId: string }[]
        ).some((p) => state.supportsIncrementalSync?.(p.hostId) !== true);
        if (anyLegacy) timer = setTimeout(() => void refresh(true), 5000);
      }
    };
    const onHostStates = (event: globalThis.Event) => {
      const detail = (event as CustomEvent<HostSessionStatesDetail>).detail;
      if (!detail) return;
      for (const tracker of activeFetches.values()) {
        if (tracker.hostId === detail.hostId) {
          tracker.frames.push(detail.frame);
        }
      }
      const targets: { hostId: string; id: string }[] =
        JSON.parse(backgroundProjects);
      const matching = targets.filter((p) => p.hostId === detail.hostId);
      if (matching.length === 0) return;
      setSessionCache((old) => {
        let next: typeof old | null = null;
        for (const project of matching) {
          const key = `${project.hostId}:${project.id}`;
          const prevList = old[key] ?? [];
          const updatedList = applyStatesToProjectSessions(
            prevList,
            project.id,
            detail.frame,
          );
          if (!sameSessionList(prevList, updatedList)) {
            next ??= { ...old };
            next[key] = updatedList;
          }
        }
        return next ?? old;
      });
      if (
        detail.reconcileProjects ||
        (detail.frame.reset &&
          detail.frame.upserts.length >= SESSION_STATES_RESET_LIMIT)
      ) {
        void fetchProjects(matching);
      }
    };
    window.addEventListener(
      HOST_SESSION_STATES_EVENT,
      onHostStates as EventListener,
    );
    void refresh(false);
    return () => {
      disposed = true;
      window.removeEventListener(
        HOST_SESSION_STATES_EVENT,
        onHostStates as EventListener,
      );
      clearTimeout(timer);
    };
  }, [backgroundProjects, connected, state.modal]);
  async function loadProjectSessions(project: HostedProject) {
    const key = `${project.hostId}:${project.id}`;
    const gen = (manualFetchGen.current.get(key) ?? 0) + 1;
    manualFetchGen.current.set(key, gen);
    setLoadingProjects((old) => ({ ...old, [key]: true }));
    setProjectErrors((old) => ({ ...old, [key]: "" }));
    const inFlightFrames: HostSessionStatesDetail["frame"][] = [];
    const onHostStates = (event: globalThis.Event) => {
      const detail = (event as CustomEvent<HostSessionStatesDetail>).detail;
      if (detail?.hostId === project.hostId) {
        inFlightFrames.push(detail.frame);
      }
    };
    window.addEventListener(
      HOST_SESSION_STATES_EVENT,
      onHostStates as EventListener,
    );
    try {
      const fetch = () =>
        request(project.hostId, {
          method: "sessions",
          project_id: project.id,
        });
      let result;
      try {
        result = await fetch();
      } catch {
        const host = hosts.find((value) => value.id === project.hostId);
        if (!host) throw new Error("项目所在主机已移除");
        await state.refreshHost(host);
        result = await fetch();
      }
      if (unmounted.current || manualFetchGen.current.get(key) !== gen) return;
      if (result.kind !== "sessions") throw new Error("无法加载项目任务");
      const currentSelection = activeProjectSelection.current;
      if (
        currentSelection.connected &&
        currentSelection.hostId === project.hostId &&
        currentSelection.projectId === project.id
      ) {
        return;
      }
      let reconciled = result.sessions;
      for (const frame of inFlightFrames) {
        reconciled = applyStatesToProjectSessions(
          reconciled,
          project.id,
          frame,
        );
      }
      setSessionCache((old) =>
        sameSessionList(old[key], reconciled)
          ? old
          : { ...old, [key]: reconciled },
      );
    } catch (error) {
      if (!unmounted.current && manualFetchGen.current.get(key) === gen) {
        setProjectErrors((old) => ({ ...old, [key]: message(error) }));
      }
    } finally {
      window.removeEventListener(
        HOST_SESSION_STATES_EVENT,
        onHostStates as EventListener,
      );
      if (!unmounted.current && manualFetchGen.current.get(key) === gen) {
        setLoadingProjects((old) => ({ ...old, [key]: false }));
      }
    }
  }
  useStatusIssues([
    ...hosts
      .filter((host) => connectionStatus(host.id) === "connected")
      .map((host): StatusIssue => {
        const data = recent.hosts[host.id];
        const unsupported = data?.errorKind === "unsupported";
        return {
          id: `recent:${host.id}`,
          title: `${host.name} 的${unsupported ? "完整历史暂不可用" : data?.errorKind === "more" ? "更早记录未能加载" : data?.errorKind === "refresh" ? "历史未能刷新" : "历史未能加载"}`,
          error: unsupported
            ? "连接正常，仍可从项目列表打开对话。当前服务版本不支持跨项目汇总历史；更新此主机上的服务并重新连接后会自动显示。"
            : (data?.error ?? ""),
          level: unsupported ? "warning" : "error",
          pending: data?.loading && sections.recent && visible,
          action: unsupported
            ? {
                label: "环境设置",
                run: () => {
                  state.setSettingsTab("environments");
                  setModal("settings");
                },
              }
            : {
                label: sections.recent && visible ? "重试" : "查看最近",
                run: () => {
                  if (sections.recent && visible) recent.reload(host.id);
                  else {
                    setSections((old) => ({ ...old, recent: true }));
                    if (!visible) state.toggleSidebar();
                  }
                },
              },
        };
      }),
    ...projects
      .filter((p) => connectionStatus(p.hostId) === "connected")
      .map((p): StatusIssue => ({
        id: `project-history:${p.hostId}:${p.id}`,
        title: `${p.name} 的对话未能加载`,
        error: projectErrors[`${p.hostId}:${p.id}`] ?? "",
        pending: loadingProjects[`${p.hostId}:${p.id}`],
        action: { label: "重试", run: () => loadProjectSessions(p) },
      })),
  ]);
  const liveSessionState = (s: HostedSession) =>
    state.agentSessionState?.(s) ??
    agentSessionState(
      s,
      state.isHostConnected?.(s.hostId) ?? (s.hostId === hostId && connected),
    );
  const activeSessionTaskState: "running" | "waiting" | undefined =
    subagents && !subagents.loading && !subagents.error
      ? subagents.tasks.some((t) => t.status === "running") ||
        (subagents.backgroundTasks ?? []).some((t) => t.status === "running")
        ? "running"
        : subagents.tasks.some((t) => t.status === "paused") ||
            (subagents.backgroundTasks ?? []).some((t) => t.status === "paused")
          ? "waiting"
          : undefined
      : undefined;
  const resolveSessionActivity = (s: HostedSession) => {
    const sConnected =
      state.isHostConnected?.(s.hostId) ?? (s.hostId === hostId && connected);
    const sLiveState = liveSessionState(s);
    const isSelected = s.hostId === hostId && s.id === sessionId;
    return sessionSidebarActivity(s, {
      hostConnected: sConnected,
      agentOpen: sLiveState === "open",
      activeTasks:
        isSelected && sLiveState !== "unknown" && sLiveState !== "error"
          ? activeSessionTaskState
          : undefined,
    });
  };
  const contextSession = sessionContext?.session;
  const menuSession = contextSession
    ? {
        ...((contextSession.hostId === hostId
          ? sessions.find((s) => s.id === contextSession.id)
          : undefined) ??
          state.pinned.find(
            (s) =>
              s.hostId === contextSession.hostId && s.id === contextSession.id,
          ) ??
          recentRows.find(
            (s) =>
              s.hostId === contextSession.hostId && s.id === contextSession.id,
          ) ??
          sessionCache[
            `${contextSession.hostId}:${contextSession.project_id}`
          ]?.find((s) => s.id === contextSession.id) ??
          contextSession),
        hostId: contextSession.hostId,
      }
    : null;
  const sessionRow = (
    s: HostedSession,
    list: "project" | "pinned" | "recent" = "project",
  ) => {
    const sourceProject = projects.find(
      (p) => p.hostId === s.hostId && p.id === s.project_id,
    );
    const sourceHost = hosts.find((h) => h.id === s.hostId);
    const duplicateTitle =
      list !== "project" &&
      (list === "pinned" ? state.pinned : recentRows).filter(
        (p) => p.title === s.title,
      ).length > 1;
    const showMenu = (point: { x: number; y: number }) => {
      setContext(null);
      setSessionContext({ session: s, point });
    };
    const loadingHistory =
      s.id === sessionId && s.hostId === hostId && loading.visible;
    const liveState = liveSessionState(s);
    const liveLabel = agentSessionLabels[liveState];
    const pendingAgent = liveState === "opening" || liveState === "restoring";
    const loadingLabel = loadingHistory
      ? "正在加载对话"
      : pendingAgent
        ? liveLabel
        : null;
    const sConnected =
      state.isHostConnected?.(s.hostId) ?? (s.hostId === hostId && connected);
    const activity = resolveSessionActivity(s);
    const mainActive = ["running", "waiting"].includes(s.status);
    const sideActive = hasActiveSideChat(s, sConnected);
    const taskStatusLabel =
      activity.kind === "unknown"
        ? statusNames.unknown
        : activity.kind === "running" && activity.reason === "sideChat"
          ? `${statusNames[s.status]} · 侧边聊天执行中`
          : activity.kind === "background"
            ? `${statusNames[s.status]} · 后台任务执行中`
            : activity.kind === "waiting" && activity.reason !== "main"
              ? `${statusNames[s.status]} · ${
                  activity.reason === "sideChat"
                    ? "侧边聊天等待确认"
                    : "后台任务已暂停"
                }`
              : statusNames[s.status];
    const row = (
      <SessionHoverCard
        disabled={!!reorder.drag || !!pinReorder.drag}
        title={s.title}
        project={sourceProject?.name ?? "项目"}
        host={sourceHost?.name ?? s.hostId}
        taskStatus={taskStatusLabel}
        agentState={liveState}
      >
        <button
          className={`session-row ${list === "pinned" ? "pinned-session" : list === "recent" ? "recent-session" : ""} ${state.modal !== "skills" && s.id === sessionId && s.hostId === hostId ? "active" : ""}`}
          aria-label={s.title}
          aria-description={`${sourceProject?.name ?? "项目"} · ${sourceHost?.name ?? s.hostId} · ${taskStatusLabel}${liveState === "closed" ? "" : ` · ${liveLabel}`}${list === "pinned" ? " · 拖动调整顺序，或按 Option + 上下方向键" : ""}`}
          onPointerDown={
            list === "pinned"
              ? (event) => pinReorder.start(event, s)
              : undefined
          }
          aria-keyshortcuts={
            list === "pinned" ? "Alt+ArrowUp Alt+ArrowDown" : undefined
          }
          onClick={() => {
            if (list === "project")
              setExpandedProjects((old) => ({
                ...old,
                [projectOrderKey({ hostId: s.hostId, id: s.project_id })]: true,
              }));
            state.openSession(s);
          }}
          onContextMenu={(e) => {
            e.preventDefault();
            e.currentTarget.focus();
            showMenu({ x: e.clientX, y: e.clientY });
          }}
          onKeyDown={(e) => {
            if (list === "pinned") pinReorder.keyboard(e, s);
            if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
              e.preventDefault();
              const rect = e.currentTarget.getBoundingClientRect();
              showMenu({ x: rect.left + 16, y: rect.bottom });
            }
          }}
        >
          <span className="session-label">
            <SessionTitle title={s.title} />
            {duplicateTitle && (
              <small>
                {sourceProject?.name} · {sourceHost?.name}
              </small>
            )}
          </span>
          <span className="row-status">
            {loadingLabel ? (
              <span
                className="session-history-loading"
                aria-label={loadingLabel}
                title={loadingLabel}
              >
                <WorkingStatus label="" animated />
              </span>
            ) : activity.kind === "unknown" ? (
              <StatusSignal status="unknown" />
            ) : activity.kind === "running" ? (
              <StatusSignal
                status="running"
                title={
                  activity.reason === "sideChat" ? "侧边聊天执行中" : undefined
                }
              />
            ) : activity.kind === "background" ? (
              <StatusSignal status="background" title="后台任务执行中" />
            ) : activity.kind === "waiting" ? (
              <StatusSignal
                status="waiting"
                title={
                  activity.reason === "sideChat"
                    ? "侧边聊天等待确认"
                    : activity.reason === "tasks"
                      ? "后台任务已暂停"
                      : undefined
                }
              />
            ) : s.status === "failed" && s.unread ? (
              <StatusSignal status="failed" />
            ) : s.status === "unknown" ? (
              <StatusSignal status="unknown" />
            ) : s.unread ? (
              <StatusSignal status="unread" />
            ) : null}
          </span>
        </button>
      </SessionHoverCard>
    );
    const menuOpen =
      sessionContext?.session.id === s.id &&
      sessionContext.session.hostId === s.hostId;
    const runAction = async (
      action: Parameters<Workbench["sessionAction"]>[1],
    ) => {
      setActionBusy(`${s.hostId}:${s.id}`);
      try {
        await state.sessionAction(s.hostId, action);
        recent.reload(s.hostId);
        if (sourceProject) await loadProjectSessions(sourceProject);
      } catch (error) {
        setError(message(error));
      } finally {
        setActionBusy(null);
      }
    };
    return (
      <div
        className="session-item"
        data-pinned-key={list === "pinned" ? pinnedOrderKey(s) : undefined}
        data-dragging={
          list === "pinned" && pinReorder.drag
            ? pinnedOrderKey(pinReorder.drag.item) === pinnedOrderKey(s)
            : undefined
        }
        data-menu-open={menuOpen}
        key={`${s.hostId}:${s.id}`}
      >
        {row}
        <div className="session-row-actions">
          <IconButton
            size="sm"
            active={menuOpen}
            label={`${s.title} 的更多操作`}
            title="更多操作"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            onClick={(e) => {
              e.currentTarget.focus();
              const rect = e.currentTarget.getBoundingClientRect();
              showMenu({ x: rect.left, y: rect.bottom });
            }}
          >
            <MoreHorizontal size={14} />
          </IconButton>
          <IconButton
            size="sm"
            label={`${s.pinned_at === null ? "置顶" : "取消置顶"} ${s.title}`}
            title={s.pinned_at === null ? "置顶" : "取消置顶"}
            disabled={!!actionBusy || s.archived}
            onClick={() =>
              void runAction({
                method: "pin_session",
                session_id: s.id,
                pinned: s.pinned_at === null,
              })
            }
          >
            {s.pinned_at === null ? <Pin size={14} /> : <PinOff size={14} />}
          </IconButton>
          <IconButton
            size="sm"
            label={`${s.archived ? "取消归档" : "归档"} ${s.title}`}
            title={
              mainActive
                ? "请先停止任务，再归档"
                : sideActive
                  ? "侧边聊天仍在执行，请等待完成或停止后再归档"
                  : s.archived
                    ? "取消归档"
                    : "归档"
            }
            disabled={!!actionBusy || mainActive || sideActive}
            onClick={() =>
              void runAction({
                method: "archive_session",
                session_id: s.id,
                archived: !s.archived,
              })
            }
          >
            {s.archived ? <ArchiveRestore size={14} /> : <Archive size={14} />}
          </IconButton>
        </div>
      </div>
    );
  };
  return (
    <aside
      id="project-sidebar"
      className="sidebar"
      hidden={!visible}
      data-tauri-drag-region="deep"
    >
      <div className="window-drag" data-tauri-drag-region>
        {statusCenter}
        <SidebarToggle open toggle={state.toggleSidebar} />
      </div>
      <div className="brand">
        <BrandLogo
          sessionKey={sessionId ? `${hostId}:${sessionId}` : undefined}
          status={sessions.find((s) => s.id === sessionId)?.status}
        />
        <span className="brand-name">Continue</span>
      </div>
      <button
        className="new-task"
        title={shortcutLabel("新任务（⌘ N）")}
        onClick={() => void createSession().catch((e) => setError(message(e)))}
      >
        <SquarePen size={16} />
        新任务<span>{shortcutLabel("⌘ N")}</span>
      </button>
      <button
        id="sidebar-skills"
        className="new-task sidebar-skills"
        aria-current={state.modal === "skills" ? "page" : undefined}
        onClick={() => {
          state.setSettingsReturnToProject(false);
          setModal("skills");
        }}
      >
        <Boxes size={16} />
        技能
      </button>
      <div className="sidebar-navigation">
        {state.pinned.length > 0 && (
          <section className="pinned-section" aria-label="置顶会话">
            <div className="section-heading">
              {sectionToggle("pinned", "置顶")}
            </div>
            <div
              id="sidebar-pinned"
              className="pinned-session-list"
              ref={pinReorder.list}
              onClickCapture={pinReorder.click}
              data-reordering={!!pinReorder.drag}
              hidden={!sections.pinned}
            >
              {state.pinned.map((s) => sessionRow(s, "pinned"))}
            </div>
          </section>
        )}
        <div className="section-heading">
          {sectionToggle("projects", "项目")}
          <IconButton
            size="sm"
            label="添加项目"
            title="添加项目"
            onClick={(event) => {
              event.currentTarget.focus();
              openProject();
            }}
          >
            <Plus size={15} />
          </IconButton>
        </div>
        <div
          id="sidebar-projects"
          className="project-list"
          ref={reorder.list}
          onClickCapture={reorder.click}
          data-reordering={!!reorder.drag}
          hidden={!sections.projects}
        >
          {projects.map((p) => {
            const key = `${p.hostId}:${p.id}`;
            const projectKey = projectOrderKey(p);
            const selected = p.id === projectId && p.hostId === hostId;
            const expanded = expandedProjects[projectKey] ?? false;
            const projectSessions = selected
              ? sessions
              : (sessionCache[key] ?? []);
            const listedSessions = projectSessions.filter(
              (s) =>
                !s.archived &&
                s.pinned_at === null &&
                !state.pinned.some(
                  (pinned) => pinned.hostId === p.hostId && pinned.id === s.id,
                ),
            );
            const showAll = showAllProjects[key] ?? false;
            const additionalSessionsId = `additional-sessions-${key}`;
            const allSessions = Array.from(
              new Map(
                [
                  ...state.pinned.filter(
                    (s) => s.hostId === p.hostId && s.project_id === p.id,
                  ),
                  ...projectSessions.map((s) => ({ ...s, hostId: p.hostId })),
                ].map((s) => [s.id, s]),
              ).values(),
            ).filter((s) => !s.archived);
            const hasSnapshot =
              (selected && connected) || sessionCache[key] !== undefined;
            const hostConnected =
              state.isHostConnected?.(p.hostId) ??
              (p.hostId === hostId && connected);
            const openStates = allSessions.map((s) => liveSessionState(s));
            const opened =
              hasSnapshot &&
              hostConnected &&
              allSessions.every((s) => s.agent_session_open !== undefined) &&
              openStates.every((s) => s === "open" || s === "closed")
                ? openStates.filter((s) => s === "open").length
                : null;
            const projectHost =
              hosts.find((h) => h.id === p.hostId)?.name ?? p.hostId;
            const connectionState = connectionStatus(p.hostId);
            const connectionLabel =
              connectionState === "connected"
                ? "已连接"
                : connectionState === "failed"
                  ? "连接失败"
                  : "正在连接";
            const noSessions =
              !projectSessions.some((s) => !s.archived) &&
              !state.pinned.some(
                (s) =>
                  s.hostId === p.hostId && s.project_id === p.id && !s.archived,
              );
            const empty =
              (selected ? connected : sessionCache[key] !== undefined) &&
              !loadingProjects[key] &&
              !projectErrors[key] &&
              noSessions;
            const listedActivities = listedSessions.map((s) =>
              resolveSessionActivity({ ...s, hostId: p.hostId }),
            );
            const running = listedActivities.some(
              (item) => item.kind === "running",
            );
            const backgroundRunning = listedActivities.some(
              (item) => item.kind === "background",
            );
            const waiting = listedActivities.some(
              (item) => item.kind === "waiting",
            );
            const unconfirmed = listedActivities.some(
              (item) => item.kind === "unknown",
            );
            const unreadCompleted = listedSessions.some(
              (s) =>
                (s.status === "completed" ||
                  s.status === "ready" ||
                  s.status === "stopped") &&
                s.unread,
            );
            const toggle = () => {
              setExpandedProjects((old) => ({
                ...old,
                [projectKey]: !expanded,
              }));
              if (!expanded && !selected) void loadProjectSessions(p);
            };
            const showProjectMenu = (point: { x: number; y: number }) => {
              setSessionContext(null);
              setContext({ project: p, point });
            };
            return (
              <div
                className="project-group"
                key={key}
                data-project-key={projectKey}
                data-dragging={
                  reorder.drag?.project.hostId === p.hostId &&
                  reorder.drag.project.id === p.id
                }
              >
                <div
                  className={`project-heading ${selected ? "selected" : ""} ${empty ? "empty" : ""}`}
                  data-menu-open={
                    context?.project.id === p.id &&
                    context.project.hostId === p.hostId
                  }
                  onContextMenu={(e) => {
                    e.preventDefault();
                    e.currentTarget
                      .querySelector<HTMLButtonElement>(".project-row")
                      ?.focus();
                    const rect = e.currentTarget.getBoundingClientRect();
                    showProjectMenu({
                      x: e.clientX || rect.left + 20,
                      y: e.clientY || rect.bottom,
                    });
                  }}
                  onKeyDown={(e) => {
                    if (
                      e.key === "ContextMenu" ||
                      (e.shiftKey && e.key === "F10")
                    ) {
                      e.preventDefault();
                      const rect = e.currentTarget.getBoundingClientRect();
                      showProjectMenu({
                        x: rect.left + 20,
                        y: rect.bottom,
                      });
                    }
                  }}
                >
                  <ProjectHoverCard
                    disabled={!!reorder.drag}
                    title={p.name}
                    path={p.path}
                    host={projectHost}
                    total={hasSnapshot ? allSessions.length : null}
                    opened={opened}
                  >
                    <button
                      className="project-row"
                      onPointerDown={(event) => reorder.start(event, p)}
                      onKeyDown={(event) => reorder.keyboard(event, p)}
                      aria-keyshortcuts="Alt+ArrowUp Alt+ArrowDown"
                      onClick={toggle}
                      aria-label={p.name}
                      aria-expanded={expanded}
                      aria-controls={`sessions-${key}`}
                      aria-description={`${p.path} · ${projectHost}${p.hostId !== "local" ? ` · ${connectionLabel}` : ""} · 拖动调整顺序，或按 Option + 上下方向键`}
                    >
                      <span className="project-folder">
                        {p.hostId !== "local" ? (
                          <RemoteProjectIcon
                            state={connectionState}
                            label={`${projectHost} ${connectionLabel}`}
                            title={`远程项目 · ${projectHost} · ${connectionLabel}${hostErrors[p.hostId] ? `：${hostErrors[p.hostId]}` : ""}`}
                          />
                        ) : expanded ? (
                          <FolderOpen size={15} />
                        ) : (
                          <Folder size={15} />
                        )}
                      </span>
                      <span className="project-name">{p.name}</span>
                      {p.hostId !== "local" && (
                        <small className="project-host">
                          <span className="project-host-name">
                            {projectHost}
                          </span>
                        </small>
                      )}
                      <span className="row-status">
                        {!expanded &&
                          (running ? (
                            <StatusSignal
                              status="running"
                              label="项目中有对话执行中"
                            />
                          ) : backgroundRunning ? (
                            <StatusSignal
                              status="background"
                              label="项目中有后台任务执行中"
                            />
                          ) : waiting ? (
                            <StatusSignal
                              status="waiting"
                              label="项目中有对话等待确认"
                            />
                          ) : unconfirmed ? (
                            <StatusSignal
                              status="unknown"
                              label="项目中有对话状态待确认"
                            />
                          ) : unreadCompleted ? (
                            <StatusSignal
                              status="unread"
                              label="项目中有未读完成回复"
                            />
                          ) : null)}
                      </span>
                    </button>
                  </ProjectHoverCard>
                  <div className="project-row-actions">
                    <IconButton
                      size="sm"
                      active={
                        context?.project.id === p.id &&
                        context.project.hostId === p.hostId
                      }
                      label={`${p.name} 的更多操作`}
                      title="更多操作"
                      aria-haspopup="menu"
                      aria-expanded={
                        context?.project.id === p.id &&
                        context.project.hostId === p.hostId
                      }
                      onClick={(e) => {
                        e.currentTarget.focus();
                        const rect = e.currentTarget.getBoundingClientRect();
                        showProjectMenu({ x: rect.left, y: rect.bottom });
                      }}
                    >
                      <MoreHorizontal size={14} />
                    </IconButton>
                    <IconButton
                      size="sm"
                      className="project-new-task"
                      label={`在 ${p.name} 中新建任务`}
                      title={`在 ${p.name} 中新建任务`}
                      onClick={() => {
                        setExpandedProjects((old) => ({
                          ...old,
                          [projectKey]: true,
                        }));
                        void createSession(p).catch((e) =>
                          setError(message(e)),
                        );
                      }}
                    >
                      <SquarePen size={14} />
                    </IconButton>
                  </div>
                </div>
                <div id={`sessions-${key}`} hidden={!expanded}>
                  {expanded && (
                    <div className="session-list">
                      {listedSessions
                        .slice(0, PROJECT_SESSION_LIMIT)
                        .map((s) => sessionRow({ ...s, hostId: p.hostId }))}
                      {listedSessions.length > PROJECT_SESSION_LIMIT && (
                        <>
                          <div id={additionalSessionsId} hidden={!showAll}>
                            {showAll &&
                              listedSessions
                                .slice(PROJECT_SESSION_LIMIT)
                                .map((s) =>
                                  sessionRow({ ...s, hostId: p.hostId }),
                                )}
                          </div>
                          <button
                            className="project-sessions-toggle"
                            aria-label={`${showAll ? "收起显示" : "展开显示"} ${p.name} 的对话`}
                            aria-expanded={showAll}
                            aria-controls={additionalSessionsId}
                            onClick={() =>
                              setShowAllProjects((old) => ({
                                ...old,
                                [key]: !showAll,
                              }))
                            }
                          >
                            {showAll ? "收起显示" : "展开显示"}
                          </button>
                        </>
                      )}
                      {noSessions &&
                        !projectErrors[key] &&
                        !loadingProjects[key] && (
                          <span className="no-sessions">还没有任务</span>
                        )}
                    </div>
                  )}
                </div>
              </div>
            );
          })}
          {projects.length === 0 && (
            <div className="sidebar-empty">
              <Folder size={22} />
              <p>把项目带到这里</p>
              <span>本地目录，或远程工作区</span>
            </div>
          )}
        </div>
        <span className="visually-hidden" role="status">
          {reorder.announcement} {pinReorder.announcement}
        </span>
        <section className="recent-section" aria-label="最近对话">
          <div className="section-heading">
            {sectionToggle("recent", "最近")}
          </div>
          <div id="sidebar-recent" hidden={!sections.recent}>
            {sections.recent && (
              <>
                {recentRows.map((session) => sessionRow(session, "recent"))}
                {recentRows.length === 0 &&
                  hosts.every(
                    (host) =>
                      connectionStatus(host.id) === "connected" &&
                      recent.hosts[host.id]?.loaded &&
                      !recent.hosts[host.id]?.error &&
                      !recent.hosts[host.id]?.next,
                  ) && <p className="recent-notice">暂无历史对话</p>}
                {hosts.map((host) => {
                  const data = recent.hosts[host.id];
                  const ready = connectionStatus(host.id) === "connected";
                  return (
                    <div key={host.id}>
                      {ready &&
                        data?.next &&
                        data.errorKind !== "unsupported" && (
                          <button
                            className="recent-notice"
                            disabled={data.loading}
                            onClick={() => recent.more(host.id)}
                          >
                            加载更早的对话
                            {hosts.length > 1 ? ` · ${host.name}` : ""}
                          </button>
                        )}
                    </div>
                  );
                })}
              </>
            )}
          </div>
        </section>
      </div>
      <div className="sidebar-footer">
        <button onClick={() => setModal("settings")}>
          <Settings2 size={16} />
          设置
        </button>
      </div>
      {reorder.drag &&
        createPortal(
          <>
            {reorder.drag.target && (
              <div
                className="project-drop-indicator"
                aria-hidden="true"
                style={{
                  left: reorder.drag.target.left,
                  top: reorder.drag.target.top,
                  width: reorder.drag.target.width,
                }}
              />
            )}
            <div
              className="project-drag-preview"
              aria-hidden="true"
              style={{
                left: reorder.drag.x,
                top: reorder.drag.y,
                width: reorder.drag.width,
              }}
            >
              {reorder.drag.project.hostId === "local" ? (
                <FolderOpen size={16} />
              ) : (
                <RemoteProjectIcon
                  state={connectionStatus(reorder.drag.project.hostId)}
                  label=""
                />
              )}
              <span>{reorder.drag.project.name}</span>
            </div>
          </>,
          document.body,
        )}
      {pinReorder.drag &&
        createPortal(
          <>
            {pinReorder.drag.target && (
              <div
                className="project-drop-indicator"
                aria-hidden="true"
                style={{
                  left: pinReorder.drag.target.left,
                  top: pinReorder.drag.target.top,
                  width: pinReorder.drag.target.width,
                }}
              />
            )}
            <div
              className="project-drag-preview"
              aria-hidden="true"
              style={{
                left: pinReorder.drag.x,
                top: pinReorder.drag.y,
                width: pinReorder.drag.width,
              }}
            >
              <Pin size={16} />
              <span>{pinReorder.drag.item.title}</span>
            </div>
          </>,
          document.body,
        )}
      {sessionContext && menuSession && (
        <SessionActions
          key={`${sessionContext.session.hostId}:${sessionContext.session.id}`}
          session={menuSession}
          agentState={liveSessionState(menuSession)}
          point={sessionContext.point}
          state={{
            ...state,
            sessionAction: async (hostId, action) => {
              const result = await state.sessionAction(hostId, action);
              recent.reload(hostId);
              return result;
            },
          }}
          close={() => setSessionContext(null)}
        />
      )}
      {context && (
        <ProjectActions
          key={`${context.project.hostId}:${context.project.id}:${context.point.x}:${context.point.y}`}
          project={context.project}
          point={context.point}
          state={{
            ...state,
            sessionAction: async (targetHostId, action) => {
              const result = await state.sessionAction(targetHostId, action);
              if (
                action.method === "close_agent_session" &&
                (result?.kind === "ok" || result?.kind === "side_chat_closed")
              ) {
                const cacheKey = `${targetHostId}:${context.project.id}`;
                setSessionCache((old) =>
                  old[cacheKey]
                    ? {
                        ...old,
                        [cacheKey]: old[cacheKey].map((s) =>
                          s.id === action.session_id
                            ? {
                                ...s,
                                agent_session_open: false,
                                agent_session_busy: false,
                              }
                            : s,
                        ),
                      }
                    : old,
                );
                recent.reload(targetHostId);
              }
              return result;
            },
            updateProject: async (targetHostId, id, name, path) => {
              const closed = await state.updateProject(
                targetHostId,
                id,
                name,
                path,
              );
              if (closed.length) {
                const closedSet = new Set(closed);
                const cacheKey = `${targetHostId}:${id}`;
                setSessionCache((old) =>
                  old[cacheKey]
                    ? {
                        ...old,
                        [cacheKey]: old[cacheKey].map((s) =>
                          closedSet.has(s.id)
                            ? {
                                ...s,
                                agent_session_open: false,
                                agent_session_busy: false,
                              }
                            : s,
                        ),
                      }
                    : old,
                );
                recent.reload(targetHostId);
              }
              return closed;
            },
          }}
          close={() => setContext(null)}
        />
      )}
    </aside>
  );
}
