import { useEffect, useRef, useState } from "react";
import { message, request } from "./api";
import { supportsIncrementalSync } from "./hostCapabilities";
import type { RecentCursor, RecentSession } from "./protocol";
import { sameSession } from "./sessionEquality";
import {
  applyStatesToRecentSessions,
  HOST_SESSION_STATES_EVENT,
  type HostSessionStatesDetail,
} from "./sessionStateSync";

function sameRecentSessions(
  a: readonly RecentSession[] | undefined,
  b: readonly RecentSession[],
): boolean {
  if (a === b) return true;
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (
      a[i].updated_at !== b[i].updated_at ||
      !sameSession(a[i].session, b[i].session)
    )
      return false;
  }
  return true;
}

function sameCursor(a: RecentCursor | null, b: RecentCursor | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.updated_at === b.updated_at && a.id === b.id;
}

class UnsupportedRecentHistory extends Error {}

export interface RecentHost {
  sessions: RecentSession[];
  next: RecentCursor | null;
  loaded: boolean;
  loading: boolean;
  error: string;
  errorKind: "initial" | "refresh" | "more" | "unsupported" | null;
}
export function useRecentSessions(
  readyHostIds: string[],
  active: boolean,
  connectionVersions: Record<string, number> = {},
  supportsIncremental?: (hostId: string) => boolean,
) {
  const [hosts, setHosts] = useState<Record<string, RecentHost>>({});
  const readers = useRef(new Map<string, (more?: boolean) => Promise<void>>());
  const depths = useRef(new Map<string, number>());
  const scope = JSON.stringify(
    readyHostIds.map((id) => [id, connectionVersions[id] ?? 0]),
  );
  useEffect(() => {
    if (!active) return;
    let disposed = false;
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const activeFrames = new Map<string, HostSessionStatesDetail["frame"][]>();
    const targets = (JSON.parse(scope) as [string, number][]).map(([id]) => id);
    for (const hostId of targets) {
      let pending = false;
      let reloadQueued = false;
      const read = async (more = false, fromTimer = false) => {
        if (disposed) return;
        if (fromTimer && document.visibilityState === "hidden") {
          timers.set(
            hostId,
            setTimeout(() => void read(false, true), 5000),
          );
          return;
        }
        if (pending) {
          if (!more && !fromTimer) reloadQueued = true;
          return;
        }
        pending = true;
        clearTimeout(timers.get(hostId));
        const depth = (depths.current.get(hostId) ?? 1) + (more ? 1 : 0);
        depths.current.set(hostId, depth);
        if (!fromTimer) {
          setHosts((previous) => ({
            ...previous,
            [hostId]: {
              ...(previous[hostId] ?? {
                sessions: [],
                next: null,
                loaded: false,
                error: "",
                errorKind: null,
              }),
              loading: true,
            },
          }));
        }
        let retryAutomatically = true;
        const inFlightFrames: HostSessionStatesDetail["frame"][] = [];
        activeFrames.set(hostId, inFlightFrames);
        try {
          let sessions: RecentSession[] = [];
          let next: RecentCursor | null = null;
          for (let page = 0; page < depth; page++) {
            const result = await request(hostId, {
              method: "recent_sessions",
              before: next,
            });
            if (disposed) return;
            if (result.kind !== "recent_sessions")
              throw new UnsupportedRecentHistory();
            if (
              result.next &&
              JSON.stringify(result.next) === JSON.stringify(next)
            )
              throw new Error("最近记录分页未前进，请重试");
            sessions.push(...result.sessions);
            next = result.next;
            if (!next) break;
          }
          for (const frame of inFlightFrames) {
            sessions = applyStatesToRecentSessions(sessions, frame);
          }
          depths.current.set(hostId, depth);
          setHosts((previous) => {
            const existing = previous[hostId];
            if (
              existing &&
              existing.loaded &&
              !existing.loading &&
              !existing.error &&
              existing.errorKind === null &&
              sameCursor(existing.next, next) &&
              sameRecentSessions(existing.sessions, sessions)
            ) {
              return previous;
            }
            return {
              ...previous,
              [hostId]: {
                sessions,
                next,
                loaded: true,
                loading: false,
                error: "",
                errorKind: null,
              },
            };
          });
        } catch (cause) {
          const detail = message(cause);
          const unsupported =
            cause instanceof UnsupportedRecentHistory ||
            detail.includes("unknown variant `recent_sessions`");
          retryAutomatically = !unsupported;
          if (!disposed)
            setHosts((previous) => ({
              ...previous,
              [hostId]: {
                ...(previous[hostId] ?? {
                  sessions: [],
                  next: null,
                  loaded: false,
                }),
                loading: false,
                error: unsupported
                  ? "此主机的 Server 不支持最近记录，请更新 Server 后重试"
                  : detail,
                errorKind: unsupported
                  ? "unsupported"
                  : more
                    ? "more"
                    : previous[hostId]?.loaded
                      ? "refresh"
                      : "initial",
              },
            }));
        } finally {
          if (activeFrames.get(hostId) === inFlightFrames) {
            activeFrames.delete(hostId);
          }
          pending = false;
          if (!disposed) {
            if (reloadQueued) {
              reloadQueued = false;
              void read();
            } else if (
              retryAutomatically &&
              !(
                supportsIncremental?.(hostId) === true ||
                supportsIncrementalSync(hostId)
              )
            )
              timers.set(
                hostId,
                setTimeout(() => void read(false, true), 5000),
              );
          }
        }
      };
      readers.current.set(hostId, read);
      void read();
    }
    const onHostStates = (event: globalThis.Event) => {
      const detail = (event as CustomEvent<HostSessionStatesDetail>).detail;
      if (!detail || !targets.includes(detail.hostId)) return;
      activeFrames.get(detail.hostId)?.push(detail.frame);
      setHosts((previous) => {
        const existing = previous[detail.hostId];
        if (!existing?.loaded) return previous;
        const updated = applyStatesToRecentSessions(
          existing.sessions,
          detail.frame,
        );
        if (updated === existing.sessions) return previous;
        return {
          ...previous,
          [detail.hostId]: {
            ...existing,
            sessions: updated,
          },
        };
      });
    };
    window.addEventListener(
      HOST_SESSION_STATES_EVENT,
      onHostStates as EventListener,
    );
    return () => {
      disposed = true;
      window.removeEventListener(
        HOST_SESSION_STATES_EVENT,
        onHostStates as EventListener,
      );
      timers.forEach(clearTimeout);
      targets.forEach((hostId) => readers.current.delete(hostId));
    };
  }, [scope, active]);
  return {
    hosts,
    reload: (hostId: string) => void readers.current.get(hostId)?.(),
    more: (hostId: string) => void readers.current.get(hostId)?.(true),
  };
}
