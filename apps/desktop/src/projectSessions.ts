import { request, message, ServerRequestError } from "./api";
import type { Response, Session } from "./protocol";
export type CloseProjectResult = {
  closed: string[];
  failed: { session: Session; error: string }[];
};
export async function openProjectSessions(
  host: string,
  project: string,
): Promise<Session[]> {
  const sessions = new Map<string, Session>();
  const deadline = Date.now() + 30_000;
  let after: string | null = null;
  do {
    if (Date.now() >= deadline) throw new Error("读取项目全部会话超时，请重试");
    const page: Response = await request(host, {
      method: "project_agent_sessions",
      project_id: project,
      after,
    }).catch((cause) => {
      if (
        cause instanceof ServerRequestError &&
        cause.code === "invalid_request"
      )
        throw new Error("请更新 Server 后读取项目全部运行会话");
      throw cause;
    });
    if (page.kind !== "project_agent_sessions")
      throw new Error("无法读取项目运行会话状态");
    if (
      page.next !== null &&
      (!page.sessions.length ||
        page.next !== page.sessions.at(-1)?.id ||
        (after !== null && page.next <= after))
    )
      throw new Error("项目运行会话分页未前进");
    for (const side of page.sessions) sessions.set(side.id, side);
    after = page.next;
  } while (after !== null);
  const all = [...sessions.values()];
  if (all.some((s) => s.project_id !== project))
    throw new Error("会话不属于此项目");
  if (all.some((s) => s.agent_session_open === undefined))
    throw new Error("当前 Server 未提供会话状态，请更新 Server 后重试");
  return all;
}
export const INACTIVE_SESSION_THRESHOLDS = [
  { hours: 2, ms: 2 * 60 * 60 * 1000, label: "2 小时以上" },
  { hours: 12, ms: 12 * 60 * 60 * 1000, label: "12 小时以上" },
  { hours: 24, ms: 24 * 60 * 60 * 1000, label: "24 小时以上" },
] as const;

export function supportsInactiveSessions(
  sessions: readonly Session[],
): boolean {
  return sessions.every(
    (s) =>
      typeof s.idle_ms === "number" &&
      Number.isFinite(s.idle_ms) &&
      s.idle_ms >= 0,
  );
}

export function inactiveProjectSessions(
  sessions: readonly Session[],
  minIdleMs: number,
): Session[] {
  if (!supportsInactiveSessions(sessions)) return [];
  const childrenByParent = new Map<string, Session[]>();
  for (const session of sessions) {
    if (!session.parent_session_id) continue;
    const list = childrenByParent.get(session.parent_session_id) ?? [];
    list.push(session);
    childrenByParent.set(session.parent_session_id, list);
  }
  return sessions.filter((session) => {
    if (needsCloseConfirmation([session])) return false;
    if (
      session.side_chat_status === "running" ||
      session.side_chat_status === "waiting"
    )
      return false;
    const children = childrenByParent.get(session.id) ?? [];
    if (children.length && needsCloseConfirmation(children)) return false;
    let effectiveIdleMs = session.idle_ms!;
    for (const child of children) {
      if (child.idle_ms! < effectiveIdleMs) effectiveIdleMs = child.idle_ms!;
    }
    return effectiveIdleMs >= minIdleMs;
  });
}

export function needsCloseConfirmation(sessions: Session[]): boolean {
  return sessions.some(
    (s) =>
      s.agent_session_busy !== false ||
      ["running", "waiting", "unknown"].includes(s.status),
  );
}
export async function closeProjectSessions(
  host: string,
  project: string,
  sessions: Session[],
  close: (host: string, id: string) => Promise<Response | void>,
): Promise<CloseProjectResult> {
  const result: CloseProjectResult = {
    closed: [],
    failed: [],
  };
  for (const session of sessions) {
    if (session.project_id !== project) throw new Error("会话不属于此项目");
    if (
      result.closed.includes(session.id) ||
      result.failed.some((item) => item.session.id === session.id)
    )
      continue;
    try {
      await close(host, session.id);
      result.closed.push(session.id);
    } catch (error) {
      result.failed.push({ session, error: message(error) });
    }
  }
  return result;
}
