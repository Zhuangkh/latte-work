import type { Session } from "./protocol";

export function sameSession(a: Session, b: Session): boolean {
  if (a === b) return true;
  const aKeys = Object.keys(a) as (keyof Session)[];
  const bKeys = Object.keys(b) as (keyof Session)[];
  for (let i = 0; i < aKeys.length; i++) {
    const key = aKeys[i];
    if (a[key] !== b[key]) return false;
  }
  for (let i = 0; i < bKeys.length; i++) {
    const key = bKeys[i];
    if (b[key] !== undefined && a[key] !== b[key]) return false;
  }
  return true;
}

export function sameSessionList(
  a: readonly Session[] | undefined,
  b: readonly Session[],
): boolean {
  if (a === b) return true;
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (!sameSession(a[i], b[i])) return false;
  }
  return true;
}

export const SESSION_POLL_WAKE_EVENT = "latte-work:wake-session-poll";

export function wakeSessionPoll(hostId: string, sessionId: string) {
  if (!sessionId || typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent<{ hostId: string; sessionId: string }>(
      SESSION_POLL_WAKE_EVENT,
      { detail: { hostId, sessionId } },
    ),
  );
}

export function replaceSessionIfChanged(
  list: Session[],
  updated: Session,
): Session[] {
  let changed = false;
  const next = list.map((item) => {
    if (item.id !== updated.id) return item;
    if (sameSession(item, updated)) return item;
    changed = true;
    return updated;
  });
  return changed ? next : list;
}
