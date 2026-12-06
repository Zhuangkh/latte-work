import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { Folder } from "lucide-react";
import { message, request } from "./api";
import type {
  CachedSessionSnapshot,
  Session,
  SessionSummaryItem,
  Status,
} from "./protocol";
import type {
  ComposerReference,
  SessionReferenceMeta,
} from "./pasteAttachments";
import type { Workbench } from "./useWorkbench";

const STATUS_LABELS: Record<Status, string> = {
  ready: "就绪",
  running: "运行中",
  waiting: "等待确认",
  completed: "已完成",
  failed: "失败",
  stopped: "已停止",
  unknown: "状态待确认",
};

export function sessionStatusLabel(status?: Status): string {
  return status ? (STATUS_LABELS[status] ?? status) : "历史会话";
}

export function sessionHostBadgeLabel(
  refHostId: string,
  refHostName: string,
  currentHostId: string,
): string | undefined {
  if (refHostId === currentHostId && refHostId === "local") {
    return undefined;
  }
  if (refHostId === "local") {
    return currentHostId === "local" ? undefined : "本机";
  }
  return refHostName || refHostId;
}

export interface SessionMentionsValue {
  /** Synchronous best-effort candidates from in-memory pinned, project, and cached catalogs. */
  instantSessions: (
    query: string,
    exclude?: { hostId: string; sessionId?: string },
    limit?: number,
  ) => SessionSummaryItem[];
  /** Live cross-host session lookup across all connected hosts (falls back to cache). */
  searchSessions: (
    query: string,
    exclude?: { hostId: string; sessionId?: string },
    limit?: number,
  ) => Promise<SessionSummaryItem[]>;
  /** Navigate to the referenced conversation on its owning host/project. */
  openSessionReference: (ref: SessionReferenceMeta) => Promise<void>;
  /** Stage redacted snapshots of cross-host `@` references onto `targetHostId` before Send. */
  stageSessionSnapshots: (
    targetHostId: string,
    references: ComposerReference[],
  ) => Promise<void>;
  /** Resolve fresher title/project/status metadata when available in memory. */
  resolveSessionMeta: (ref: SessionReferenceMeta) => SessionReferenceMeta;
}

export const SessionMentionsContext =
  createContext<SessionMentionsValue | null>(null);

export function useSessionMentions() {
  return useContext(SessionMentionsContext);
}

function filterAndRank(
  items: SessionSummaryItem[],
  query: string,
  exclude?: { hostId: string; sessionId?: string },
  limit = 8,
): SessionSummaryItem[] {
  const needle = query.trim().toLowerCase();
  const seen = new Set<string>();
  const filtered: SessionSummaryItem[] = [];
  for (const item of items) {
    if (
      exclude?.sessionId &&
      item.host_id === exclude.hostId &&
      item.session_id === exclude.sessionId
    ) {
      continue;
    }
    const key = `${item.host_id}\0${item.session_id}`;
    if (seen.has(key)) continue;
    if (needle) {
      const hay =
        `${item.title} ${item.host_name} ${item.project_name}`.toLowerCase();
      if (!hay.includes(needle)) continue;
    }
    seen.add(key);
    filtered.push(item);
  }
  filtered.sort((a, b) => {
    if (needle) {
      const aPrefix = Number(a.title.toLowerCase().startsWith(needle));
      const bPrefix = Number(b.title.toLowerCase().startsWith(needle));
      if (bPrefix !== aPrefix) return bPrefix - aPrefix;
    }
    return (
      b.updated_at - a.updated_at || b.session_id.localeCompare(a.session_id)
    );
  });
  return filtered.slice(0, limit);
}

export function SessionMentionsProvider({
  workbench,
  children,
}: {
  workbench: Workbench;
  children: ReactNode;
}) {
  const workbenchRef = useRef(workbench);
  workbenchRef.current = workbench;
  const catalogCache = useRef<Map<string, SessionSummaryItem[]>>(new Map());

  const hostConnected = useCallback((id: string) => {
    const wb = workbenchRef.current;
    if (typeof wb.hostConnectionStatus === "function") {
      return wb.hostConnectionStatus(id) === "connected";
    }
    if (typeof wb.isHostConnected === "function") {
      return wb.isHostConnected(id);
    }
    return id === wb.hostId && !!wb.connected;
  }, []);

  const collectKnownItems = useCallback((): SessionSummaryItem[] => {
    const wb = workbenchRef.current;
    const hosts = wb.hosts ?? [];
    const projects = wb.projects ?? [];
    const hostMap = new Map(hosts.map((h) => [h.id, h.name]));
    const projectMap = new Map(
      projects.map((p) => [`${p.hostId}\0${p.id}`, p]),
    );
    const merged = new Map<string, SessionSummaryItem>();

    for (const list of catalogCache.current.values()) {
      for (const item of list) {
        merged.set(`${item.host_id}\0${item.session_id}`, item);
      }
    }

    const upsertSession = (hostId: string, s: Session, updatedAt?: number) => {
      if (s.archived || s.parent_session_id) return;
      const key = `${hostId}\0${s.id}`;
      const existing = merged.get(key);
      const proj = projectMap.get(`${hostId}\0${s.project_id}`);
      const hostName =
        hostMap.get(hostId) ?? (hostId === "local" ? "本机" : hostId);
      merged.set(key, {
        host_id: hostId,
        host_name: hostName,
        project_id: s.project_id,
        project_name: proj?.name ?? existing?.project_name ?? "项目",
        project_path: proj?.path ?? existing?.project_path ?? "",
        session_id: s.id,
        title: s.title,
        agent: s.agent,
        status: s.status,
        updated_at: updatedAt ?? existing?.updated_at ?? s.created_at,
        created_at: s.created_at,
        archived: s.archived,
      });
    };

    for (const pinned of wb.pinned ?? []) {
      upsertSession(pinned.hostId, pinned);
    }
    if (wb.hostId && Array.isArray(wb.sessions)) {
      for (const s of wb.sessions) {
        upsertSession(wb.hostId, s);
      }
    }
    if (wb.hostId && wb.session) {
      upsertSession(wb.hostId, wb.session);
    }

    return Array.from(merged.values());
  }, []);

  const instantSessions = useCallback(
    (
      query: string,
      exclude?: { hostId: string; sessionId?: string },
      limit = 8,
    ) => filterAndRank(collectKnownItems(), query, exclude, limit),
    [collectKnownItems],
  );

  const searchSessions = useCallback(
    async (
      query: string,
      exclude?: { hostId: string; sessionId?: string },
      limit = 8,
    ) => {
      const wb = workbenchRef.current;
      const hosts = wb.hosts ?? [];
      const projects = wb.projects ?? [];
      const projectMap = new Map(
        projects.map((p) => [`${p.hostId}\0${p.id}`, p]),
      );
      const connectedHosts = hosts.filter((h) => hostConnected(h.id));

      await Promise.all(
        connectedHosts.map(async (h) => {
          const hostName = h.name || (h.id === "local" ? "本机" : h.id);
          try {
            const resp = await request(h.id, {
              method: "local_session_catalog",
              query: query.trim() ? query.trim() : null,
              limit: 40,
              include_archived: false,
            });
            if (resp.kind === "session_catalog") {
              const stamped = resp.sessions.map((item) => ({
                ...item,
                host_id: h.id,
                host_name: hostName,
              }));
              const prev = catalogCache.current.get(h.id) ?? [];
              const byId = new Map(prev.map((x) => [x.session_id, x]));
              for (const item of stamped) {
                byId.set(item.session_id, item);
              }
              catalogCache.current.set(h.id, Array.from(byId.values()));
              return;
            }
          } catch {
            // Fall back to `recent_sessions` when talking to an older host daemon.
          }
          try {
            const fallback = await request(h.id, {
              method: "recent_sessions",
              before: null,
            });
            if (fallback.kind === "recent_sessions") {
              const converted: SessionSummaryItem[] = fallback.sessions.map(
                ({ session: s, updated_at }) => {
                  const proj = projectMap.get(`${h.id}\0${s.project_id}`);
                  return {
                    host_id: h.id,
                    host_name: hostName,
                    project_id: s.project_id,
                    project_name: proj?.name ?? "项目",
                    project_path: proj?.path ?? "",
                    session_id: s.id,
                    title: s.title,
                    agent: s.agent,
                    status: s.status,
                    updated_at,
                    created_at: s.created_at,
                    archived: s.archived,
                  };
                },
              );
              catalogCache.current.set(h.id, converted);
            }
          } catch {
            // Keep existing cached entries for unreachable hosts.
          }
        }),
      );
      return filterAndRank(collectKnownItems(), query, exclude, limit);
    },
    [hostConnected, collectKnownItems],
  );

  const resolveSessionMeta = useCallback(
    (ref: SessionReferenceMeta): SessionReferenceMeta => {
      const known = collectKnownItems().find(
        (item) =>
          item.host_id === ref.hostId && item.session_id === ref.sessionId,
      );
      if (!known) return ref;
      return {
        ...ref,
        hostName: known.host_name || ref.hostName,
        projectId: known.project_id || ref.projectId,
        projectName: known.project_name || ref.projectName,
        projectPath: known.project_path || ref.projectPath,
        status: known.status ?? ref.status,
      };
    },
    [collectKnownItems],
  );

  const openSessionReference = useCallback(
    async (ref: SessionReferenceMeta) => {
      const wb = workbenchRef.current;
      if (typeof wb.openSession !== "function") return;
      const meta = resolveSessionMeta(ref);
      if (!hostConnected(meta.hostId)) {
        wb.setError?.(
          `主机「${meta.hostName}」当前未连接，请先连接后再打开该对话`,
        );
        return;
      }
      try {
        const resp = await request(meta.hostId, {
          method: "session",
          session_id: meta.sessionId,
        });
        if (resp.kind === "session") {
          wb.openSession({ ...resp.session, hostId: meta.hostId });
          return;
        }
      } catch (cause) {
        wb.setError?.(message(cause));
        return;
      }
      wb.setError?.("未能读取所引用的对话信息");
    },
    [hostConnected, resolveSessionMeta],
  );

  const stageSessionSnapshots = useCallback(
    async (targetHostId: string, references: ComposerReference[]) => {
      const crossRefs = references
        .map((entry) => entry.sessionRef)
        .filter(
          (ref): ref is SessionReferenceMeta =>
            !!ref && ref.hostId !== targetHostId,
        );
      if (!crossRefs.length || !hostConnected(targetHostId)) return;

      const unique = new Map<string, SessionReferenceMeta>();
      for (const ref of crossRefs) {
        unique.set(`${ref.hostId}\0${ref.sessionId}`, ref);
      }

      const snapshots: CachedSessionSnapshot[] = [];
      await Promise.all(
        Array.from(unique.values()).map(async (ref) => {
          if (!hostConnected(ref.hostId)) return;
          try {
            const resp = await Promise.race([
              request(ref.hostId, {
                method: "local_session_snapshot",
                session_id: ref.sessionId,
              }),
              new Promise<never>((_, reject) =>
                setTimeout(() => reject(new Error("timeout")), 3000),
              ),
            ]);
            if (resp.kind === "session_snapshot") {
              const snap: CachedSessionSnapshot = {
                ...resp.snapshot,
                meta: {
                  ...resp.snapshot.meta,
                  host_id: ref.hostId,
                  host_name: ref.hostName,
                },
              };
              snapshots.push(snap);
            }
          } catch {
            // Source host offline or legacy server: keep Send non-blocking.
          }
        }),
      );

      if (!snapshots.length) return;
      const capped = snapshots.slice(0, 20);
      const deadline = Date.now() + 3000;
      for (let i = 0; i < capped.length; i += 2) {
        const remaining = deadline - Date.now();
        if (remaining <= 0) break;
        const batch = capped.slice(i, i + 2);
        try {
          await Promise.race([
            request(targetHostId, {
              method: "stage_peer_session_snapshots",
              snapshots: batch,
            }),
            new Promise<never>((_, reject) =>
              setTimeout(() => reject(new Error("timeout")), remaining),
            ),
          ]);
        } catch {
          // Legacy target server or transient failure: keep Send non-blocking.
        }
      }
    },
    [hostConnected],
  );

  const value = useMemo<SessionMentionsValue>(
    () => ({
      instantSessions,
      searchSessions,
      openSessionReference,
      stageSessionSnapshots,
      resolveSessionMeta,
    }),
    [
      instantSessions,
      searchSessions,
      openSessionReference,
      stageSessionSnapshots,
      resolveSessionMeta,
    ],
  );

  return (
    <SessionMentionsContext.Provider value={value}>
      {children}
    </SessionMentionsContext.Provider>
  );
}

/** Anchored 350ms hover card for inline `@conversation` chips in Composer and transcripts. */
export function SessionChipTooltip({
  anchor,
  title,
  sessionRef,
  canOpen,
}: {
  anchor: HTMLElement;
  title: string;
  sessionRef: SessionReferenceMeta;
  canOpen: boolean;
}) {
  const id = useId();
  const cardRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: 0, top: 0 });

  useLayoutEffect(() => {
    const card = cardRef.current;
    if (!card || !anchor.isConnected) return;
    const box = anchor.getBoundingClientRect();
    const rect = card.getBoundingClientRect();
    const above = box.top - rect.height - 6;
    const top =
      above >= 8
        ? above
        : Math.min(window.innerHeight - rect.height - 8, box.bottom + 6);
    const left = Math.max(
      8,
      Math.min(box.left, window.innerWidth - rect.width - 8),
    );
    setPos({ left, top });
  }, [anchor, title, sessionRef]);

  useEffect(() => {
    anchor.setAttribute("aria-describedby", id);
    return () => {
      if (anchor.getAttribute("aria-describedby") === id) {
        anchor.removeAttribute("aria-describedby");
      }
    };
  }, [anchor, id]);

  const projectDisplay =
    sessionRef.projectName || sessionRef.projectPath || "对话项目";
  const hostDisplay =
    sessionRef.hostId === "local"
      ? "本机"
      : sessionRef.hostName || sessionRef.hostId;

  return createPortal(
    <div
      ref={cardRef}
      id={id}
      role="tooltip"
      className="sidebar-hover-card session-chip-hover-card"
      style={pos}
    >
      <div className="sidebar-hover-title">{title}</div>
      <div className="sidebar-hover-project">
        <Folder size={14} aria-hidden="true" />
        <span>{projectDisplay}</span>
      </div>
      <div className="sidebar-hover-details">
        <span>
          {hostDisplay} · {sessionStatusLabel(sessionRef.status)}
        </span>
        {canOpen && (
          <span className="sidebar-hover-status">点击打开原对话</span>
        )}
      </div>
    </div>,
    document.body,
  );
}
