import type { Session } from "./protocol";
import { setSideChatTitle, workspaceKey } from "./workspaceState";

type Listener = (hostId: string, parentId: string, session: Session) => void;
type RenameFence = {
  version: number;
  session: Session;
};

const listeners = new Set<Listener>();
const renameFences = new Map<string, RenameFence>();
const MAX_RENAME_FENCES = 128;
let nextRenameVersion = 0;

function sessionSyncKey(hostId: string, parentId: string, sideId: string) {
  return JSON.stringify([hostId, parentId, sideId]);
}

export function publishSideChatSession(
  hostId: string,
  parentId: string,
  session: Session,
) {
  const key = sessionSyncKey(hostId, parentId, session.id);
  nextRenameVersion += 1;
  renameFences.delete(key);
  renameFences.set(key, { version: nextRenameVersion, session });
  while (renameFences.size > MAX_RENAME_FENCES) {
    const oldest = renameFences.keys().next().value;
    if (oldest === undefined) break;
    renameFences.delete(oldest);
  }
  setSideChatTitle(
    workspaceKey(parentId),
    session.id,
    session.title,
    session.custom_title,
  );
  for (const listener of listeners) {
    listener(hostId, parentId, session);
  }
}

export function sideChatRenameState(
  hostId: string,
  parentId: string,
  sideId: string,
): RenameFence | undefined {
  return renameFences.get(sessionSyncKey(hostId, parentId, sideId));
}

export function subscribeSideChatSession(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
