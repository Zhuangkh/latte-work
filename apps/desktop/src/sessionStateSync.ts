import type {
  RecentSession,
  Response,
  Session,
  SessionStatePatch,
} from "./protocol";
import { sameSession } from "./sessionEquality";

export const HOST_SESSION_STATES_EVENT = "latte-work:host-session-states";
/** Matches server `sync_session_states` reset baseline `LIMIT 200`. */
export const SESSION_STATES_RESET_LIMIT = 200;

export interface HostSessionStatesDetail {
  hostId: string;
  frame: Extract<Response, { kind: "session_states" }>;
  /**
   * Set when a reset snapshot was truncated (`>= SESSION_STATES_RESET_LIMIT`)
   * or stale relative to prior watermarks, so background project views must
   * re-fetch `sessions` to reconcile archived or removed items.
   */
  reconcileProjects?: boolean;
}

export function applySessionPatch(
  existing: Session,
  patch: SessionStatePatch,
): Session {
  const next: Session = {
    ...existing,
    project_id: patch.project_id,
    status: patch.status,
    unread: patch.unread,
    archived: patch.archived,
    pinned_at: patch.pinned_at ?? null,
    native_id:
      patch.native_id !== undefined ? patch.native_id : existing.native_id,
    parent_session_id: patch.parent_session_id,
    side_chat_status: patch.side_chat_status,
    agent_session_open: patch.agent_session_open,
    agent_session_busy: patch.agent_session_busy,
    side_write_pending: patch.side_write_pending,
    agent_close_pending: patch.agent_close_pending,
    idle_ms: patch.idle_ms,
  };
  return sameSession(existing, next) ? existing : next;
}

export function applyStatesToProjectSessions(
  current: readonly Session[],
  projectId: string,
  frame: Extract<Response, { kind: "session_states" }>,
  keepSelectedId?: string,
): Session[] {
  if (frame.reset) {
    const fresh = frame.upserts
      .map((u) => u.session)
      .filter(
        (s) =>
          s.project_id === projectId && !s.parent_session_id && !s.archived,
      );
    if (current.length === 0) return fresh;
    // Only preserve absent unarchived sessions when the reset baseline hit the
    // server's global top-200 cap; otherwise the snapshot is complete for the
    // host and any missing non-selected session was archived or removed.
    const freshIds = new Set(fresh.map((s) => s.id));
    const mayBeTruncated = frame.upserts.length >= SESSION_STATES_RESET_LIMIT;
    for (const old of current) {
      if (freshIds.has(old.id)) continue;
      if (old.id === keepSelectedId || (mayBeTruncated && !old.archived)) {
        fresh.push(old);
      }
    }
    return fresh;
  }

  let next: Session[] | null = null;
  const ensureMutable = () => {
    if (!next) next = [...current];
    return next;
  };

  for (const upsert of frame.upserts) {
    const s = upsert.session;
    if (s.parent_session_id) continue;
    const idx = (next ?? current).findIndex((item) => item.id === s.id);
    if (s.project_id !== projectId || (s.archived && s.id !== keepSelectedId)) {
      if (idx >= 0) {
        ensureMutable().splice(idx, 1);
      }
      continue;
    }
    if (idx >= 0) {
      if (!sameSession((next ?? current)[idx], s)) {
        ensureMutable()[idx] = s;
      }
    } else {
      ensureMutable().unshift(s);
    }
  }

  for (const patch of frame.patches) {
    if (patch.parent_session_id) continue;
    const list = next ?? current;
    const idx = list.findIndex((item) => item.id === patch.id);
    if (idx < 0) continue;
    if (
      patch.project_id !== projectId ||
      (patch.archived && patch.id !== keepSelectedId)
    ) {
      ensureMutable().splice(idx, 1);
      continue;
    }
    const updated = applySessionPatch(list[idx], patch);
    if (updated !== list[idx]) {
      ensureMutable()[idx] = updated;
    }
  }

  return next ?? (current as Session[]);
}

export function applyStatesToPinnedSessions(
  current: readonly Session[] | undefined,
  frame: Extract<Response, { kind: "session_states" }>,
): Session[] {
  const base = current ?? [];
  if (frame.reset) {
    return frame.upserts
      .map((u) => u.session)
      .filter(
        (s) => s.pinned_at !== null && !s.archived && !s.parent_session_id,
      )
      .sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0));
  }

  let next: Session[] | null = null;
  const ensureMutable = () => {
    if (!next) next = [...base];
    return next;
  };

  for (const upsert of frame.upserts) {
    const s = upsert.session;
    const list = next ?? base;
    const idx = list.findIndex((item) => item.id === s.id);
    const isPinned =
      s.pinned_at !== null && !s.archived && !s.parent_session_id;
    if (!isPinned) {
      if (idx >= 0) ensureMutable().splice(idx, 1);
    } else if (idx >= 0) {
      if (!sameSession(list[idx], s)) ensureMutable()[idx] = s;
    } else {
      const arr = ensureMutable();
      arr.push(s);
      arr.sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0));
    }
  }

  for (const patch of frame.patches) {
    const list = next ?? base;
    const idx = list.findIndex((item) => item.id === patch.id);
    const isPinned =
      patch.pinned_at != null && !patch.archived && !patch.parent_session_id;
    if (!isPinned) {
      if (idx >= 0) ensureMutable().splice(idx, 1);
    } else if (idx >= 0) {
      const updated = applySessionPatch(list[idx], patch);
      if (updated !== list[idx]) {
        const arr = ensureMutable();
        arr[idx] = updated;
        arr.sort((a, b) => (b.pinned_at ?? 0) - (a.pinned_at ?? 0));
      }
    }
  }

  return next ?? (base as Session[]);
}

export function applyStatesToRecentSessions(
  current: readonly RecentSession[],
  frame: Extract<Response, { kind: "session_states" }>,
): RecentSession[] {
  if (frame.reset) {
    return frame.upserts
      .filter((u) => !u.session.archived && !u.session.parent_session_id)
      .map((u) => ({ session: u.session, updated_at: u.updated_at }))
      .sort(
        (a, b) =>
          b.updated_at - a.updated_at ||
          b.session.id.localeCompare(a.session.id),
      );
  }

  let changed = false;
  const map = new Map<string, RecentSession>();
  for (const entry of current) {
    map.set(entry.session.id, entry);
  }

  for (const upsert of frame.upserts) {
    const s = upsert.session;
    if (s.archived || s.parent_session_id) {
      if (map.delete(s.id)) changed = true;
      continue;
    }
    const prev = map.get(s.id);
    if (
      !prev ||
      prev.updated_at !== upsert.updated_at ||
      !sameSession(prev.session, s)
    ) {
      map.set(s.id, { session: s, updated_at: upsert.updated_at });
      changed = true;
    }
  }

  for (const patch of frame.patches) {
    if (patch.archived || patch.parent_session_id) {
      if (map.delete(patch.id)) changed = true;
      continue;
    }
    const prev = map.get(patch.id);
    if (!prev) continue;
    const updatedSession = applySessionPatch(prev.session, patch);
    if (
      updatedSession !== prev.session ||
      prev.updated_at !== patch.updated_at
    ) {
      map.set(patch.id, {
        session: updatedSession,
        updated_at: patch.updated_at,
      });
      changed = true;
    }
  }

  if (!changed) return current as RecentSession[];
  return Array.from(map.values()).sort(
    (a, b) =>
      b.updated_at - a.updated_at || b.session.id.localeCompare(a.session.id),
  );
}
