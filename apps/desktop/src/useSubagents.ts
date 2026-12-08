import { useCallback, useMemo, useRef, useState } from "react";
import { request } from "./api";
import { LIVE_POLL_MS, usePollingSnapshot } from "./usePollingSnapshot";
import type { BackgroundTask, Event, Session, Subagent } from "./protocol";

const empty = {
  tasks: [] as Subagent[],
  backgroundTasks: undefined as BackgroundTask[] | undefined,
  settledBackgroundTasks: undefined as BackgroundTask[] | undefined,
  truncated: false,
};

export interface LegacySessionHint {
  status?: Session["status"];
  agent_session_busy?: boolean;
  agent_session_open?: boolean;
}

function commandPreview(input: unknown): {
  title: string;
  command?: string;
  runInBackground: boolean;
  stopTargetId?: string;
} {
  if (!input || typeof input !== "object") {
    return { title: "后台命令", runInBackground: false };
  }
  const record = input as Record<string, unknown>;
  const rawCommand =
    typeof record.command === "string"
      ? record.command.trim()
      : Array.isArray(record.command)
        ? record.command
            .filter((item): item is string => typeof item === "string")
            .join(" ")
            .trim()
        : "";
  const description =
    typeof record.description === "string" ? record.description.trim() : "";
  const command = rawCommand ? rawCommand.slice(0, 512) : undefined;
  const title = (description || command || "后台命令").slice(0, 512);
  const runInBackground = record.run_in_background === true;
  const stopTargetId =
    typeof record.task_id === "string" && record.task_id.trim()
      ? record.task_id.trim()
      : typeof record.shell_id === "string" && record.shell_id.trim()
        ? record.shell_id.trim()
        : undefined;
  return { title, command, runInBackground, stopTargetId };
}

function toolResultText(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .map((item) =>
        item &&
        typeof item === "object" &&
        typeof (item as { text?: unknown }).text === "string"
          ? (item as { text: string }).text
          : "",
      )
      .filter(Boolean)
      .join("\n");
  }
  return "";
}

function extractBackgroundIdFromText(text: string): string | undefined {
  const match = text.match(
    /(?:Command )?running in background with ID:\s*([A-Za-z0-9_-]+)/i,
  );
  return match?.[1];
}

/**
 * Fallback extractor for legacy remote/local servers that omit `background_tasks`
 * on `Response::Subagents` Page 1. Updated servers always return an explicit array
 * (`[]` when idle), so this fallback never runs against updated daemons.
 */
export function legacyBackgroundTasksFromEvents(
  events: readonly Event[],
  sessionId: string | undefined,
  session?: LegacySessionHint,
): BackgroundTask[] {
  if (!sessionId) return [];
  if (
    session &&
    session.status !== "running" &&
    session.status !== "waiting" &&
    (session.agent_session_open === false ||
      session.agent_session_busy === false)
  ) {
    return [];
  }

  const tools = new Map<
    string,
    {
      name: string;
      title: string;
      command?: string;
      runInBackground: boolean;
      stopTargetId?: string;
      at: number;
    }
  >();
  const active = new Map<string, BackgroundTask>();
  let lastToolId: string | undefined;

  for (const entry of events) {
    if (entry.session_id !== sessionId) continue;
    const ev = entry.event;
    if (ev.kind === "tool") {
      const meta = commandPreview(ev.input);
      tools.set(ev.id, { name: ev.name, ...meta, at: entry.at });
      lastToolId = ev.id;
    } else if (ev.kind === "notice") {
      if (
        !/^命令已(?:在后台运行|转入后台(?:继续运行)?)，结果待确认/.test(ev.text)
      ) {
        continue;
      }
      const toolMatch = ev.text.match(/工具 ID：([^，）\s]+)/);
      const procMatch = ev.text.match(/(?:进程|Shell) ID：([^，）\s]+)/);
      const toolId = toolMatch?.[1] ?? lastToolId ?? null;
      const id =
        toolId ?? (procMatch?.[1] ? `proc:${procMatch[1]}` : `bg:${entry.seq}`);
      const meta = toolId ? tools.get(toolId) : undefined;
      active.set(id, {
        id,
        native_id: procMatch?.[1] ?? id,
        tool_use_id: toolId,
        title: meta?.title ?? "后台命令",
        command: meta?.command,
        status: "running",
        summary: null,
        started_at: meta?.at ?? entry.at,
        updated_at: entry.at,
      });
    } else if (ev.kind === "tool_result") {
      const meta = tools.get(ev.id);
      const text = toolResultText(ev.content);
      const bgId = extractBackgroundIdFromText(text);
      const isClaudeBgLaunch =
        !ev.is_error &&
        ((Boolean(bgId) &&
          (meta?.name === "Bash" || meta?.name === "Monitor")) ||
          meta?.name === "Monitor" ||
          (meta?.name === "Bash" && meta.runInBackground));

      if (isClaudeBgLaunch) {
        const id = bgId ?? `tool:${ev.id}`;
        active.set(id, {
          id,
          native_id: id,
          tool_use_id: ev.id,
          title: meta?.title ?? "后台命令",
          command: meta?.command,
          status: "running",
          summary: null,
          started_at: meta?.at ?? entry.at,
          updated_at: entry.at,
        });
      } else if (
        (meta?.name === "TaskStop" || meta?.name === "KillShell") &&
        meta.stopTargetId &&
        (!ev.is_error || text.includes("is not running"))
      ) {
        const target = meta.stopTargetId;
        active.delete(target);
        for (const [key, item] of active.entries()) {
          if (item.native_id === target || item.tool_use_id === target) {
            active.delete(key);
          }
        }
      } else {
        active.delete(ev.id);
      }
      if (lastToolId === ev.id) lastToolId = undefined;
    } else if (
      ev.kind === "state" &&
      (ev.status === "stopped" ||
        ev.status === "failed" ||
        ev.status === "unknown")
    ) {
      active.clear();
    }
  }

  return [...active.values()].sort((a, b) => b.updated_at - a.updated_at);
}

export interface SubagentsState {
  connectionVersion?: number;
  serverId?: string;
  tasks: Subagent[];
  backgroundTasks?: BackgroundTask[];
  settledBackgroundTasks?: BackgroundTask[];
  loading: boolean;
  error: string;
  truncated: boolean;
  reload?: () => void;
}
export function useSubagents(
  hostId: string,
  sessionId: string | undefined,
  connected: boolean,
  events: Event[],
  connectionVersion = 0,
  visible = false,
  serverId?: string,
  pollWhenActive = false,
  sessionHint?: LegacySessionHint,
): SubagentsState {
  const [reloadVersion, setReloadVersion] = useState(0);
  const reload = () => setReloadVersion((value) => value + 1);
  const scope = JSON.stringify([hostId, sessionId]);
  const revision = events
    .filter(
      (e) =>
        e.session_id === sessionId &&
        (e.event.kind === "subagent" ||
          e.event.kind === "tool" ||
          e.event.kind === "tool_result" ||
          e.event.kind === "notice" ||
          e.event.kind === "state"),
    )
    .at(-1)?.seq;
  const read = useCallback(async () => {
    const byId = new Map<string, Subagent>();
    let serverBackgroundTasks: BackgroundTask[] | undefined;
    let serverSettledBackgroundTasks: BackgroundTask[] | undefined;
    let offset: number | undefined;
    let resets = 0;
    let truncated = false;
    for (;;) {
      const response = await request(
        hostId,
        offset === undefined
          ? { method: "subagents", session_id: sessionId! }
          : { method: "subagents", session_id: sessionId!, offset },
      );
      if (response.kind !== "subagents")
        throw new Error("此 Server 不支持子智能体列表，请更新 Server");
      const restarted = offset !== undefined && response.reset === true;
      if (restarted) {
        resets += 1;
        if (resets > 4) {
          truncated = true;
          break;
        }
        byId.clear();
      }
      if (
        (offset === undefined || restarted) &&
        response.background_tasks !== undefined
      ) {
        serverBackgroundTasks = response.background_tasks;
      }
      if (
        (offset === undefined || restarted) &&
        response.settled_background_tasks !== undefined
      ) {
        serverSettledBackgroundTasks = response.settled_background_tasks;
      }
      for (const item of response.tasks) {
        byId.set(item.id, item);
      }
      truncated = response.truncated;
      const nextOffset = response.next_offset;
      if (
        nextOffset === null ||
        nextOffset === undefined ||
        (!restarted && nextOffset <= (offset ?? 0)) ||
        response.tasks.length === 0
      ) {
        break;
      }
      offset = nextOffset;
    }
    const isActive = (item: { status: Subagent["status"] }) =>
      item.status === "running" || item.status === "paused" ? 1 : 0;
    const tasks = [...byId.values()].sort(
      (a, b) => isActive(b) - isActive(a) || b.updated_at - a.updated_at,
    );
    const backgroundTasks = serverBackgroundTasks
      ? [...serverBackgroundTasks].sort(
          (a, b) => isActive(b) - isActive(a) || b.updated_at - a.updated_at,
        )
      : undefined;
    const settledBackgroundTasks = serverSettledBackgroundTasks
      ? [...serverSettledBackgroundTasks].sort(
          (a, b) => b.updated_at - a.updated_at,
        )
      : undefined;
    return { tasks, backgroundTasks, settledBackgroundTasks, truncated };
  }, [hostId, sessionId]);
  const [liveScope, setLiveScope] = useState<string | null>(null);
  const [legacyScope, setLegacyScope] = useState<string | null>(null);
  const latestScope = useRef(scope);
  latestScope.current = scope;
  const legacyBackgroundTasks = useMemo(
    () =>
      legacyBackgroundTasksFromEvents(events, sessionId, {
        status: sessionHint?.status,
        agent_session_busy: sessionHint?.agent_session_busy,
        agent_session_open: sessionHint?.agent_session_open,
      }),
    [
      events,
      sessionId,
      sessionHint?.status,
      sessionHint?.agent_session_busy,
      sessionHint?.agent_session_open,
    ],
  );
  const readWithLive = useCallback(async () => {
    const result = await read();
    if (latestScope.current !== scope) return result;
    const live =
      result.tasks.some(
        (task) => task.status === "running" || task.status === "paused",
      ) ||
      (result.backgroundTasks ?? []).some(
        (task) => task.status === "running" || task.status === "paused",
      );
    setLiveScope(live ? scope : null);
    setLegacyScope(result.backgroundTasks === undefined ? scope : null);
    return result;
  }, [read, scope]);
  const hasLiveItems =
    liveScope === scope ||
    (legacyScope === scope &&
      legacyBackgroundTasks.some(
        (task) => task.status === "running" || task.status === "paused",
      ));
  const snapshot = usePollingSnapshot(
    scope,
    !!sessionId && connected,
    readWithLive,
    empty,
    JSON.stringify([
      revision,
      reloadVersion,
      sessionHint?.agent_session_busy,
      sessionHint?.agent_session_open,
    ]),
    visible || (pollWhenActive && hasLiveItems) ? LIVE_POLL_MS : 0,
    connectionVersion,
  );
  const state = {
    ...snapshot.data,
    loading: snapshot.loading,
    error: snapshot.error,
  };
  const useLegacyFallback =
    snapshot.confirmed && state.backgroundTasks === undefined;
  const baseBackgroundTasks =
    state.backgroundTasks ?? (useLegacyFallback ? legacyBackgroundTasks : []);
  const confirmedLive = connected && snapshot.confirmed;
  return {
    ...state,
    connectionVersion,
    serverId,
    reload,
    tasks:
      connected && snapshot.confirmed
        ? state.tasks
        : state.tasks.map((task) =>
            ["running", "paused"].includes(task.status)
              ? { ...task, status: "unknown" as const }
              : task,
          ),
    backgroundTasks: confirmedLive
      ? baseBackgroundTasks
      : baseBackgroundTasks.map((task) =>
          ["running", "paused"].includes(task.status)
            ? { ...task, status: "unknown" as const }
            : task,
        ),
    settledBackgroundTasks: confirmedLive
      ? state.settledBackgroundTasks
      : undefined,
  };
}
