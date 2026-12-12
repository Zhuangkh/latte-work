import {
  HOST_DISCONNECTED_EVENT,
  HostConnectionError,
} from "./connectionErrors";
import { readStorageItem } from "./storageMigration";
import {
  clampWorkspaceWidth,
  clampWorkspaceWidthInStage,
  clearSideChatFocusRequests,
  CONVERSATION_MIN_WIDTH,
  copyWorkspace,
  openSideChatTab,
  openSubagents,
  pruneDraftWorkspaces,
  readWorkspace,
  removeWorkspace,
  SIDEBAR_HANDLE_WIDTH,
  sideChatId,
  STAGE_ISLAND_INSET,
  stageAvailableWidth,
  syncProjectInWorkspaces,
  updateWorkspace,
  useWorkspaceState,
  WORKSPACE_HANDLE_WIDTH,
  workspaceKey,
} from "./workspaceState";
import { resolveSideChatNavigation } from "./sideChatNavigation";
import { settledSideChatTitle } from "./SideChatHistory";
import type { StandaloneSideChatTarget } from "./SideChatRecoveryDialog";
import { requestSideWriteConfirmation } from "./sideWritePrompts";
import { useEffect, useRef, useState } from "react";
import {
  isSubagentPanelCommand,
  appCommandAction,
  supportsSideChatAgent,
  hasCommandArguments,
  subagentPanelArgumentNotice,
} from "./composerActions";
import {
  connect,
  disconnect,
  loadHosts,
  saveHosts,
  request,
  subscribeHostEvents,
  localHost,
  native,
  message,
  ServerRequestError,
  type Host,
} from "./api";
import type {
  AgentInfo,
  ComposerPredictionSnapshot,
  Effort,
  Event,
  Project,
  ProviderSelection,
  Session,
  ServerEvent,
  Request,
  Response,
} from "./protocol";
import { appendEvents } from "./transcript";
import { LIVE_POLL_MS } from "./usePollingSnapshot";
import {
  replaceSessionIfChanged,
  SESSION_POLL_WAKE_EVENT,
  sameSession,
  sameSessionList,
  wakeSessionPoll,
} from "./sessionEquality";
import { HistoryCache } from "./historyCache";
import {
  applySessionPatch,
  applyStatesToPinnedSessions,
  applyStatesToProjectSessions,
  HOST_SESSION_STATES_EVENT,
  SESSION_STATES_RESET_LIMIT,
} from "./sessionStateSync";
import {
  clearSubagentHostCache,
  clearSubagentSessionCache,
} from "./subagentTranscriptCache";
import {
  agentSessionKey,
  agentSessionState,
  type AgentSessionTransition,
} from "./agentSessionState";
import { sessionAfterRefresh } from "./sessionSelection";
import {
  hostedProjects,
  readCatalog,
  writeCatalog,
  type HostedProject,
} from "./projectCatalog";
import {
  orderProjects,
  readProjectOrder,
  writeProjectOrder,
  moveProjectOrder,
} from "./projectOrder";

import {
  orderPinnedSessions,
  readPinnedOrder,
  writePinnedOrder,
  movePinnedOrder,
} from "./pinnedOrder";

import {
  pinnedSessions,
  readPinnedCache,
  type HostedSession,
} from "./sessionNavigation";

import {
  beginPredictionSend,
  capturePredictionAttempt,
  consumePredictionSnapshot,
  observePredictionSource,
  predictionAfterSend,
  retirePredictionSend,
  type PredictionSend,
  type PredictionSource,
} from "./predictionSource";

type PasswordChallenge = {
  host: Host;
  promise: Promise<Response>;
  resolve: (response: Response) => void;
  reject: (error: Error) => void;
};

type HostInitialization = {
  hello: Extract<Response, { kind: "hello" }>;
  projects: Project[];
  reused: boolean;
};

type HostSyncWatermark = {
  serverId: string;
  stateSeq: number;
  runtimeSeq: number;
  resetStateSeq: number;
  resetRuntimeSeq: number;
  resetComplete: boolean;
};

type SessionSyncWatermark = {
  stateSeq: number;
  runtimeSeq: number;
  order?: number;
  archived?: boolean;
  projectId?: string;
  unreadSeq?: number;
  backgroundUnreadSeq?: number;
  session?: Session;
  patch?: Extract<Response, { kind: "session_states" }>["patches"][number];
};

type SessionReadSnapshot = {
  serverId: string | undefined;
  stateSeq: number;
  observedStateSeq: number;
  runtimeSeq: number;
  lastEventSeq: number;
  hasLastEventSeq: boolean;
  knownLastEventSeq: number;
  hasKnownLastEventSeq: boolean;
  unreadGenerationSeq: number | undefined;
  unreadSideIds: ReadonlySet<string>;
  backgroundUnreadSeq: number | undefined;
  status: Session["status"] | undefined;
  sideChatStatus: Session["side_chat_status"] | undefined;
  localMutationGen: number;
  unreadEpoch: number;
  hadHostWatermark: boolean;
};

type DeferredUnreadState = {
  sideIds: Set<string>;
  anySideChat: boolean;
  background: boolean;
  backgroundProtected: boolean;
  backgroundUnreadSeq?: number;
  manual: boolean;
  mainHidden: boolean;
};

type DeferredUnreadSignature = {
  sideIds: Set<string>;
  anySideChat: boolean;
  background: boolean;
  mainHidden: boolean;
};

type KnownSideChatMeta = {
  parentId: string;
  status: Session["status"];
  unread: boolean;
  unreadSeq?: number;
  dismissed: boolean;
};

type SessionsFetchSnapshot = {
  serverId: string | undefined;
  stateSeq: number;
  runtimeSeq: number;
  localMutationSeq: number;
  fetchGen: number;
};

type HostCompensationOptions = {
  afterStateSeq?: number;
  afterRuntimeSeq?: number;
};

type KnownSessionMeta = {
  lastEventSeq?: number;
  unreadSeq?: number;
  backgroundUnreadSeq?: number;
  active: boolean;
  unread: boolean;
};

type FocusedStreamHandler = {
  onSessionEvents: (
    frame: Extract<ServerEvent, { kind: "session_events" }>,
  ) => void;
  onStateHint: (remoteSeq: number, remoteActive: boolean) => void;
  onResyncRequired: () => void;
};

const HOST_STATE_COMPENSATION_VISIBLE_MS = 30_000;
const HOST_STATE_COMPENSATION_HIDDEN_MS = 60_000;
const FOCUSED_EVENTS_COMPENSATION_MS = 10_000;
const FOCUSED_PUSH_GRACE_MS = 1_500;
const EVENT_STREAM_RECONNECT_INITIAL_MS = 1_500;
const EVENT_STREAM_RECONNECT_MAX_MS = 15_000;
const MAX_READING_POSITIONS = 64;
const MAX_PREDICTION_SCOPES = 64;
const MAX_SESSION_META_ENTRIES = 512;
const MAX_EVIDENCE_ENTRIES = 256;

class BoundedMap<K, V> extends Map<K, V> {
  constructor(
    private readonly maxEntries: number,
    entries?: Iterable<readonly [K, V]>,
  ) {
    super();
    if (entries) {
      for (const [key, value] of entries) {
        this.set(key, value);
      }
    }
  }
  override set(key: K, value: V): this {
    super.delete(key);
    super.set(key, value);
    while (this.size > this.maxEntries) {
      const oldest = this.keys().next().value;
      if (oldest === undefined) break;
      super.delete(oldest);
    }
    return this;
  }
}

function isSessionStatusActive(
  value: Pick<Session, "status" | "agent_session_busy">,
): boolean {
  return (
    value.status === "running" ||
    value.status === "waiting" ||
    value.agent_session_busy === true
  );
}

function readSidebarPreference(): { open: boolean; width: number } {
  try {
    const value = JSON.parse(readStorageItem("continue.sidebar.v1") ?? "null");
    return {
      open: typeof value?.open === "boolean" ? value.open : true,
      width:
        typeof value?.width === "number" && Number.isFinite(value.width)
          ? Math.max(200, Math.min(320, value.width))
          : 244,
    };
  } catch {
    return { open: true, width: 244 };
  }
}

/** Coordinates host transport and durable projections; UI components render this state. */
export function useWorkbench() {
  const [hosts, setHosts] = useState<Host[]>([localHost]);
  const [passwordPrompt, setPasswordPrompt] = useState<Host | null>(null);
  const passwordPromptRef = useRef(passwordPrompt);
  passwordPromptRef.current = passwordPrompt;
  const passwordChallenges = useRef<PasswordChallenge[]>([]);
  function requestPassword(target: Host): Promise<Response> {
    const existing = passwordChallenges.current.find(
      (challenge) => challenge.host.id === target.id,
    );
    if (existing) return existing.promise;
    let resolve!: (response: Response) => void;
    let reject!: (error: Error) => void;
    const promise = new Promise<Response>((yes, no) => {
      resolve = yes;
      reject = no;
    });
    passwordChallenges.current.push({ host: target, promise, resolve, reject });
    if (passwordChallenges.current.length === 1) setPasswordPrompt(target);
    return promise;
  }
  function finishPasswordPrompt() {
    passwordChallenges.current.shift();
    setPasswordPrompt(passwordChallenges.current[0]?.host ?? null);
  }
  async function submitPassword(password: string) {
    const challenge = passwordChallenges.current[0];
    if (!challenge) return;
    const result = await connect(challenge.host, password);
    if (result.kind !== "hello")
      throw new Error(result.kind === "error" ? result.message : "连接失败");
    finishPasswordPrompt();
    challenge.resolve(result);
  }
  function cancelPasswordPrompt() {
    const challenge = passwordChallenges.current[0];
    if (!challenge) return;
    finishPasswordPrompt();
    challenge.reject(new Error("已取消 SSH 密码输入"));
  }
  function cachedHello(target: Host) {
    return liveHosts.current.has(target.id) &&
      helloTargets.current.get(target.id) === JSON.stringify(target)
      ? hostHellos.current.get(target.id)
      : undefined;
  }
  async function connectWithPrompt(
    target: Host,
    reuse = false,
    password?: string,
  ): Promise<Response> {
    const existing = reuse ? cachedHello(target) : undefined;
    if (existing) return existing;
    let result: Response;
    try {
      result = await connect(target, password);
    } catch (error) {
      const raw = error instanceof Error ? error.message : String(error);
      if (target.auth === "password" && raw === "SSH_PASSWORD_REQUIRED")
        result = await requestPassword(target);
      else throw error;
    }
    if (result.kind === "hello") {
      hostHellos.current.set(target.id, result);
      helloTargets.current.set(target.id, JSON.stringify(target));
    }
    return result;
  }
  const [hostId, setHostId] = useState("local");
  const [standaloneSideChat, setStandaloneSideChat] =
    useState<StandaloneSideChatTarget | null>(null);
  const standaloneSideChatRef = useRef(standaloneSideChat);
  standaloneSideChatRef.current = standaloneSideChat;
  const [retry, setRetry] = useState(0);
  const lastConnectionRetry = useRef(retry);
  const hostHellos = useRef(
    new Map<string, Extract<Response, { kind: "hello" }>>(),
  );
  const helloTargets = useRef(new Map<string, string>());
  const initializingHosts = useRef(
    new Map<string, Promise<HostInitialization>>(),
  );
  const refreshedHosts = useRef(new Set<string>());
  const historyCache = useRef(new HistoryCache()).current;
  const [connected, setConnected] = useState(false);
  const connectedHosts = useRef(new Set<string>());
  const liveHosts = useRef(new Set<string>());
  const lostHosts = useRef(new Set<string>());
  const seenServers = useRef(new Map<string, string>());
  const [restoreVersions, setRestoreVersions] = useState<
    Record<string, number>
  >({});
  const closedVersions = useRef(
    new BoundedMap<string, number>(MAX_EVIDENCE_ENTRIES),
  );
  const readingPositions = useRef(
    new BoundedMap<string, { top: number; follow: boolean }>(
      MAX_READING_POSITIONS,
    ),
  );
  const [connecting, setConnecting] = useState(false);
  const [conversationFocusRequest, setConversationFocusRequest] = useState(0);
  const [serverId, setServerId] = useState("");
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [draftAgents, setDraftAgents] = useState<Record<string, string>>({});
  const [catalog, setCatalog] = useState(readCatalog);
  const catalogRef = useRef(catalog);
  catalogRef.current = catalog;
  const [projectOrder, setProjectOrder] = useState(readProjectOrder);
  useEffect(() => writeProjectOrder(projectOrder), [projectOrder]);
  const [hostErrors, setHostErrors] = useState<Record<string, string>>({});
  const connectionVersions = useRef(new Map<string, number>());
  const [hostConnectionVersions, setHostConnectionVersions] = useState<
    Record<string, number>
  >({});
  const currentHostConnectionVersions = useRef<Record<string, number>>({});
  const projects = orderProjects(
    hostedProjects(
      catalog,
      hosts.map((h) => h.id),
    ),
    projectOrder,
  );
  function moveProject(source: string, target: string, after: boolean) {
    setProjectOrder((old) =>
      moveProjectOrder(old, projects, source, target, after),
    );
  }
  const [projectId, setProjectId] = useState("");
  const [sessions, setSessions] = useState<Session[]>([]);
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const pinCacheRef = useRef<Record<string, Session[]>>({});
  const [sessionId, setSessionId] = useState("");
  const [draftWorkspaceId, setDraftWorkspaceId] = useState(() =>
    crypto.randomUUID(),
  );
  const workspaceId = workspaceKey(sessionId || `draft:${draftWorkspaceId}`);
  const [workspace, setWorkspace] = useWorkspaceState(workspaceId);
  const workspaceRef = useRef(workspace);
  workspaceRef.current = workspace;
  useEffect(() => {
    pruneDraftWorkspaces(workspaceId);
    // Clean up orphaned draft:* workspace keys from prior app runs once on mount.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const draft = useRef(true);
  const navigationRevision = useRef(0);
  const [viewRevision, setViewRevision] = useState(0);
  const sending = useRef(false);
  function resetConversationView() {
    invalidatePrediction();
    navigationRevision.current += 1;
    setViewRevision(navigationRevision.current);
  }
  const selectedSessionId = useRef(sessionId);
  selectedSessionId.current = sessionId;
  const activeEventsRef = useRef<{ scope: string; events: Event[] }>({
    scope: "",
    events: [],
  });
  const activeEarlierRef = useRef<{
    scope: string;
    hasEarlier: boolean;
    before: number | null;
  } | null>(null);
  const foregroundCursors = useRef(new Map<string, number>());
  const hostSyncWatermarks = useRef(new Map<string, HostSyncWatermark>());
  const hostCrossedWatermarks = useRef(new Map<string, string>());
  const sessionSyncWatermarks = useRef(
    new BoundedMap<string, SessionSyncWatermark>(MAX_SESSION_META_ENTRIES),
  );
  const localMutationSeq = useRef(0);
  const appliedSessionOrder = useRef(0);
  const localSessionMutations = useRef(
    new BoundedMap<string, { gen: number; order: number; session: Session }>(
      MAX_SESSION_META_ENTRIES,
    ),
  );
  const sessionsFetchGen = useRef(new Map<string, number>());
  const knownSessionMeta = useRef(
    new BoundedMap<string, KnownSessionMeta>(MAX_SESSION_META_ENTRIES),
  );
  const lastSyncedConnectionVersions = useRef(
    new BoundedMap<string, number>(MAX_SESSION_META_ENTRIES),
  );
  const deferredUnreadReasons = useRef(
    new BoundedMap<string, DeferredUnreadState>(MAX_SESSION_META_ENTRIES),
  );
  const knownSideChats = useRef(
    new BoundedMap<string, KnownSideChatMeta>(MAX_SESSION_META_ENTRIES),
  );
  const unreadEpochSeq = useRef(0);
  const lastObservedUnread = useRef(
    new BoundedMap<string, boolean>(MAX_SESSION_META_ENTRIES),
  );
  const unreadEpochs = useRef(
    new BoundedMap<string, number>(MAX_SESSION_META_ENTRIES),
  );
  const readReceiptsInFlight = useRef(new Set<string>());
  const completedReadEpochs = useRef(
    new BoundedMap<string, number>(MAX_SESSION_META_ENTRIES),
  );
  const readCatchUpPending = useRef(
    new BoundedMap<string, true>(MAX_SESSION_META_ENTRIES),
  );
  const [readCatchUpTick, setReadCatchUpTick] = useState(0);
  const lastReadEffectSelection = useRef<string | null>(null);
  function observeUnreadEpoch(key: string, unread: boolean, forceBump = false) {
    const prev = lastObservedUnread.current.get(key) ?? false;
    lastObservedUnread.current.set(key, unread);
    if (unread && (!prev || forceBump)) {
      unreadEpochSeq.current += 1;
      unreadEpochs.current.set(key, unreadEpochSeq.current);
    }
  }
  const focusedStreamHandlers = useRef(new Map<string, FocusedStreamHandler>());
  const hostCompensationTriggers = useRef(
    new Map<string, (options?: HostCompensationOptions) => void>(),
  );
  const focusQueues = useRef(new Map<string, Promise<void>>());
  const reconnectTriggers = useRef(
    new Map<string, (immediate: boolean) => void>(),
  );
  function clearHostHistory(targetHostId: string) {
    historyCache.clearHost(targetHostId);
    const prefix = `[${JSON.stringify(targetHostId)},`;
    if (activeEventsRef.current.scope.startsWith(prefix)) {
      activeEventsRef.current = { scope: "", events: [] };
    }
    if (activeEarlierRef.current?.scope.startsWith(prefix)) {
      activeEarlierRef.current = null;
    }
  }
  function clearHostSessionMeta(
    targetHostId: string,
    clearSyncedVersions = true,
  ) {
    const prefix = `[${JSON.stringify(targetHostId)},`;
    for (const key of Array.from(knownSessionMeta.current.keys())) {
      if (key.startsWith(prefix)) knownSessionMeta.current.delete(key);
    }
    for (const key of Array.from(sessionSyncWatermarks.current.keys())) {
      if (key.startsWith(prefix)) sessionSyncWatermarks.current.delete(key);
    }
    for (const key of Array.from(localSessionMutations.current.keys())) {
      if (key.startsWith(prefix)) localSessionMutations.current.delete(key);
    }
    for (const key of Array.from(deferredUnreadReasons.current.keys())) {
      if (key.startsWith(prefix)) deferredUnreadReasons.current.delete(key);
    }
    for (const key of Array.from(knownSideChats.current.keys())) {
      if (key.startsWith(prefix)) knownSideChats.current.delete(key);
    }
    for (const key of Array.from(lastObservedUnread.current.keys())) {
      if (key.startsWith(prefix)) lastObservedUnread.current.delete(key);
    }
    for (const key of Array.from(unreadEpochs.current.keys())) {
      if (key.startsWith(prefix)) unreadEpochs.current.delete(key);
    }
    if (clearSyncedVersions) {
      for (const key of Array.from(
        lastSyncedConnectionVersions.current.keys(),
      )) {
        if (key.startsWith(prefix))
          lastSyncedConnectionVersions.current.delete(key);
      }
    }
  }
  function queueFocusSession(
    targetHostId: string,
    targetSessionId: string | null,
    afterSeq: number | null,
  ) {
    if (!liveHosts.current.has(targetHostId)) return;
    if (hostHellos.current.get(targetHostId)?.event_stream !== true) return;
    const prev = focusQueues.current.get(targetHostId) ?? Promise.resolve();
    const next = prev
      .catch(() => undefined)
      .then(async () => {
        if (!liveHosts.current.has(targetHostId)) return;
        const currentTarget =
          selection.current.hostId === targetHostId && selectedSessionId.current
            ? selectedSessionId.current
            : null;
        if (currentTarget !== targetSessionId) return;
        try {
          await request(targetHostId, {
            method: "set_focus_session",
            session_id: targetSessionId,
            ...(afterSeq !== null ? { after_seq: afterSeq } : {}),
          });
        } catch (cause) {
          if (
            targetSessionId !== null &&
            !(cause instanceof HostConnectionError) &&
            liveHosts.current.has(targetHostId) &&
            selection.current.hostId === targetHostId &&
            selectedSessionId.current === targetSessionId
          ) {
            focusedStreamHandlers.current
              .get(JSON.stringify([targetHostId, targetSessionId]))
              ?.onResyncRequired();
          }
        }
      });
    focusQueues.current.set(targetHostId, next);
  }
  function beginProjectSessionsFetch(
    targetHostId: string,
    pid: string,
  ): SessionsFetchSnapshot {
    const fetchKey = JSON.stringify([targetHostId, pid]);
    const fetchGen = (sessionsFetchGen.current.get(fetchKey) ?? 0) + 1;
    sessionsFetchGen.current.set(fetchKey, fetchGen);
    const wm = hostSyncWatermarks.current.get(targetHostId);
    return {
      serverId: hostHellos.current.get(targetHostId)?.server_id,
      stateSeq: wm?.stateSeq ?? 0,
      runtimeSeq: wm?.runtimeSeq ?? 0,
      localMutationSeq: localMutationSeq.current,
      fetchGen,
    };
  }
  function isProjectSessionsFetchCurrent(
    targetHostId: string,
    pid: string,
    snap: SessionsFetchSnapshot,
  ): boolean {
    if (!liveHosts.current.has(targetHostId)) return false;
    if (
      snap.serverId &&
      hostHellos.current.get(targetHostId)?.server_id !== snap.serverId
    ) {
      return false;
    }
    if (
      selection.current.hostId !== targetHostId ||
      selection.current.projectId !== pid
    ) {
      return false;
    }
    return (
      sessionsFetchGen.current.get(JSON.stringify([targetHostId, pid])) ===
      snap.fetchGen
    );
  }
  function mergeFetchedProjectSessions(
    targetHostId: string,
    pid: string,
    fetched: readonly Session[],
    snap: SessionsFetchSnapshot,
    old: readonly Session[],
    keepSelectedId?: string,
  ): Session[] {
    const oldById = new Map(old.map((s) => [s.id, s]));
    const curHostWm = hostSyncWatermarks.current.get(targetHostId);
    const completeResetAfterStart =
      curHostWm !== undefined &&
      curHostWm.resetComplete &&
      (curHostWm.resetStateSeq > snap.stateSeq ||
        curHostWm.resetRuntimeSeq > snap.runtimeSeq);
    const merged: Session[] = [];
    for (const freshSession of fetched) {
      const key = JSON.stringify([targetHostId, freshSession.id]);
      const existing = oldById.get(freshSession.id);
      const sWm = sessionSyncWatermarks.current.get(key);
      const syncedAfterStart =
        sWm !== undefined &&
        (sWm.stateSeq > snap.stateSeq || sWm.runtimeSeq > snap.runtimeSeq);
      const localMut = localSessionMutations.current.get(key);
      const mutatedLocallyAfterStart =
        localMut !== undefined && localMut.gen > snap.localMutationSeq;
      if (syncedAfterStart) {
        const hiddenFromProject =
          sWm.archived === true ||
          (sWm.projectId !== undefined && sWm.projectId !== pid);
        if (hiddenFromProject && freshSession.id !== keepSelectedId) {
          continue;
        }
        if (existing) {
          merged.push(existing);
        } else if (sWm.session) {
          merged.push(sWm.session);
        } else if (sWm.patch) {
          merged.push(applySessionPatch(freshSession, sWm.patch));
        } else {
          merged.push(freshSession);
        }
        continue;
      }
      if (mutatedLocallyAfterStart) {
        const hiddenFromProject =
          localMut.session.archived || localMut.session.project_id !== pid;
        if (hiddenFromProject && freshSession.id !== keepSelectedId) {
          continue;
        }
        merged.push(existing ?? localMut.session);
        continue;
      }
      if (
        completeResetAfterStart &&
        !existing &&
        freshSession.id !== keepSelectedId
      ) {
        continue;
      }
      merged.push(freshSession);
    }
    const mergedIds = new Set(merged.map((s) => s.id));
    for (const existing of old) {
      if (mergedIds.has(existing.id)) continue;
      const key = JSON.stringify([targetHostId, existing.id]);
      const sWm = sessionSyncWatermarks.current.get(key);
      const syncedAfterStart =
        sWm !== undefined &&
        (sWm.stateSeq > snap.stateSeq || sWm.runtimeSeq > snap.runtimeSeq);
      const localMut = localSessionMutations.current.get(key);
      const mutatedLocallyAfterStart =
        localMut !== undefined && localMut.gen > snap.localMutationSeq;
      if (
        existing.id === keepSelectedId ||
        ((syncedAfterStart || mutatedLocallyAfterStart) &&
          !existing.archived &&
          existing.project_id === pid)
      ) {
        merged.push(existing);
      }
    }
    return sameSessionList(old, merged) ? (old as Session[]) : merged;
  }
  function applyHostStateFrame(
    targetHostId: string,
    frame: Extract<Response, { kind: "session_states" }>,
  ) {
    const expectedServer = hostHellos.current.get(targetHostId)?.server_id;
    if (expectedServer && frame.server_id !== expectedServer) return;
    const prevSelectedBeforeFrame =
      selection.current.hostId === targetHostId && selectedSessionId.current
        ? findCurrentKnownSession(targetHostId, selectedSessionId.current)
        : undefined;
    const prevSelectedKey = prevSelectedBeforeFrame
      ? JSON.stringify([targetHostId, prevSelectedBeforeFrame.id])
      : undefined;
    const prevSelectedKnownLastEventSeq = prevSelectedKey
      ? Math.max(
          knownSessionMeta.current.get(prevSelectedKey)?.lastEventSeq ?? 0,
          foregroundCursors.current.get(prevSelectedKey) ?? 0,
        )
      : 0;
    const prev = hostSyncWatermarks.current.get(targetHostId);
    const triggerUnifiedResync = (
      afterStateSeq: number,
      afterRuntimeSeq: number,
    ) => {
      if (!prev) return;
      const key = `${frame.server_id}:${prev.stateSeq}:${prev.runtimeSeq}->${frame.state_seq}:${frame.runtime_seq}@${afterStateSeq}:${afterRuntimeSeq}`;
      if (hostCrossedWatermarks.current.get(targetHostId) === key) return;
      hostCrossedWatermarks.current.set(targetHostId, key);
      hostCompensationTriggers.current.get(targetHostId)?.({
        afterStateSeq,
        afterRuntimeSeq,
      });
    };
    const sameServer = prev !== undefined && prev.serverId === frame.server_id;
    const isStaleReset =
      frame.reset &&
      sameServer &&
      (frame.state_seq < prev.stateSeq || frame.runtime_seq < prev.runtimeSeq);
    const shouldReconcileProjects =
      frame.reset &&
      prev !== undefined &&
      (isStaleReset || frame.upserts.length >= SESSION_STATES_RESET_LIMIT);
    let effectiveFrame = frame;
    const reconcileProjectAfterReset = () => {
      if (
        !shouldReconcileProjects ||
        selection.current.hostId !== targetHostId ||
        !selection.current.projectId
      ) {
        return;
      }
      const pid = selection.current.projectId;
      const snap = beginProjectSessionsFetch(targetHostId, pid);
      void request(targetHostId, { method: "sessions", project_id: pid })
        .then((r) => {
          if (
            r.kind !== "sessions" ||
            !isProjectSessionsFetchCurrent(targetHostId, pid, snap)
          ) {
            return;
          }
          setSessions((old) =>
            mergeFetchedProjectSessions(
              targetHostId,
              pid,
              r.sessions,
              snap,
              old,
              selectedSessionId.current || undefined,
            ),
          );
        })
        .catch(() => {
          /* Subsequent compensation cycles will reconcile if this refresh fails. */
        });
    };
    if ((frame.reset && !isStaleReset) || !sameServer) {
      if (prev && prev.serverId !== frame.server_id) {
        clearHostHistory(targetHostId);
      }
      clearHostSessionMeta(targetHostId, prev !== undefined);
      hostCrossedWatermarks.current.delete(targetHostId);
      hostSyncWatermarks.current.set(targetHostId, {
        serverId: frame.server_id,
        stateSeq: frame.state_seq,
        runtimeSeq: frame.runtime_seq,
        resetStateSeq: frame.state_seq,
        resetRuntimeSeq: frame.runtime_seq,
        resetComplete:
          frame.reset && frame.upserts.length < SESSION_STATES_RESET_LIMIT,
      });
      for (const upsert of frame.upserts) {
        appliedSessionOrder.current += 1;
        sessionSyncWatermarks.current.set(
          JSON.stringify([targetHostId, upsert.session.id]),
          {
            stateSeq: frame.state_seq,
            runtimeSeq: frame.runtime_seq,
            order: appliedSessionOrder.current,
            archived: upsert.session.archived,
            projectId: upsert.session.project_id,
            unreadSeq: upsert.unread_seq,
            backgroundUnreadSeq: upsert.background_unread_seq,
            session: upsert.session,
          },
        );
      }
      for (const patch of frame.patches) {
        appliedSessionOrder.current += 1;
        sessionSyncWatermarks.current.set(
          JSON.stringify([targetHostId, patch.id]),
          {
            stateSeq: frame.state_seq,
            runtimeSeq: frame.runtime_seq,
            order: appliedSessionOrder.current,
            archived: patch.archived,
            projectId: patch.project_id,
            unreadSeq: patch.unread_seq,
            backgroundUnreadSeq: patch.background_unread_seq,
            patch,
          },
        );
      }
    } else {
      // Compare each session against its own last-applied watermark rather than
      // dropping the whole frame on host-level `prev`: a newer push for session B
      // advances host `stateSeq`, so a concurrent compensation frame carrying an
      // earlier completion for session A must still apply A while filtering out B.
      let resyncStateSeq = Math.min(prev.stateSeq, frame.state_seq);
      let resyncRuntimeSeq = Math.min(prev.runtimeSeq, frame.runtime_seq);
      let sawBehindKnownEvents = false;
      const classifySession = (
        sessionId: string,
        itemLastEventSeq: number,
      ): "apply" | "stale" | "crossed" => {
        const key = JSON.stringify([targetHostId, sessionId]);
        const wm = sessionSyncWatermarks.current.get(key) ?? {
          stateSeq: prev.resetStateSeq,
          runtimeSeq: prev.resetRuntimeSeq,
        };
        if (
          frame.state_seq <= wm.stateSeq &&
          frame.runtime_seq <= wm.runtimeSeq
        ) {
          return "stale";
        }
        if (
          frame.state_seq < wm.stateSeq ||
          frame.runtime_seq < wm.runtimeSeq
        ) {
          resyncStateSeq = Math.min(resyncStateSeq, wm.stateSeq);
          resyncRuntimeSeq = Math.min(resyncRuntimeSeq, wm.runtimeSeq);
          return "crossed";
        }
        const knownEventSeq = Math.max(
          knownSessionMeta.current.get(key)?.lastEventSeq ?? 0,
          foregroundCursors.current.get(key) ?? 0,
        );
        if (itemLastEventSeq > 0 && itemLastEventSeq < knownEventSeq) {
          sawBehindKnownEvents = true;
          return "stale";
        }
        return "apply";
      };
      let sawCrossed = false;
      const keptUpserts = frame.upserts.filter((upsert) => {
        const verdict = classifySession(
          upsert.session.id,
          upsert.last_event_seq,
        );
        if (verdict === "crossed") sawCrossed = true;
        return verdict === "apply";
      });
      const keptPatches = frame.patches.filter((patch) => {
        const verdict = classifySession(patch.id, patch.last_event_seq);
        if (verdict === "crossed") sawCrossed = true;
        return verdict === "apply";
      });
      for (const upsert of keptUpserts) {
        appliedSessionOrder.current += 1;
        sessionSyncWatermarks.current.set(
          JSON.stringify([targetHostId, upsert.session.id]),
          {
            stateSeq: frame.state_seq,
            runtimeSeq: frame.runtime_seq,
            order: appliedSessionOrder.current,
            archived: upsert.session.archived,
            projectId: upsert.session.project_id,
            unreadSeq: upsert.unread_seq,
            backgroundUnreadSeq: upsert.background_unread_seq,
            session: upsert.session,
          },
        );
      }
      for (const patch of keptPatches) {
        const key = JSON.stringify([targetHostId, patch.id]);
        const prevWm = sessionSyncWatermarks.current.get(key);
        appliedSessionOrder.current += 1;
        sessionSyncWatermarks.current.set(key, {
          stateSeq: frame.state_seq,
          runtimeSeq: frame.runtime_seq,
          order: appliedSessionOrder.current,
          archived: patch.archived,
          projectId: patch.project_id,
          unreadSeq: patch.unread_seq ?? prevWm?.unreadSeq,
          backgroundUnreadSeq:
            patch.background_unread_seq ?? prevWm?.backgroundUnreadSeq,
          ...(prevWm?.session
            ? { session: applySessionPatch(prevWm.session, patch) }
            : {}),
          patch,
        });
      }
      const hostCrossed =
        (frame.state_seq < prev.stateSeq &&
          frame.runtime_seq > prev.runtimeSeq) ||
        (frame.runtime_seq < prev.runtimeSeq &&
          frame.state_seq > prev.stateSeq);
      if (sawCrossed || hostCrossed) {
        triggerUnifiedResync(resyncStateSeq, resyncRuntimeSeq);
      } else if (sawBehindKnownEvents) {
        hostCompensationTriggers.current.get(targetHostId)?.();
      }
      if (
        frame.state_seq >= prev.stateSeq &&
        frame.runtime_seq >= prev.runtimeSeq &&
        (frame.state_seq > prev.stateSeq || frame.runtime_seq > prev.runtimeSeq)
      ) {
        hostCrossedWatermarks.current.delete(targetHostId);
        hostSyncWatermarks.current.set(targetHostId, {
          ...prev,
          stateSeq: frame.state_seq,
          runtimeSeq: frame.runtime_seq,
        });
      }
      if (keptUpserts.length === 0 && keptPatches.length === 0) {
        reconcileProjectAfterReset();
        if (shouldReconcileProjects) {
          window.dispatchEvent(
            new CustomEvent(HOST_SESSION_STATES_EVENT, {
              detail: {
                hostId: targetHostId,
                frame: {
                  ...frame,
                  reset: false,
                  upserts: [],
                  patches: [],
                },
                reconcileProjects: true,
              },
            }),
          );
        }
        return;
      }
      effectiveFrame = {
        ...frame,
        reset: false,
        upserts: keptUpserts,
        patches: keptPatches,
      };
    }
    reconcileProjectAfterReset();
    const settledSideIdsByParent = new Map<string, string[]>();
    const recordChildSideChat = (
      childId: string,
      parentId: string | null | undefined,
      childStatus: Session["status"],
      childUnread: boolean,
      childUnreadSeq?: number,
    ) => {
      if (!parentId) return;
      const childKey = JSON.stringify([targetHostId, childId]);
      const prevChild = knownSideChats.current.get(childKey);
      const childActive =
        childStatus === "running" || childStatus === "waiting";
      const generationAdvanced =
        childUnreadSeq !== undefined &&
        prevChild?.unreadSeq !== undefined &&
        childUnreadSeq > prevChild.unreadSeq;
      const dismissed =
        !childUnread || childActive || generationAdvanced
          ? false
          : (prevChild?.dismissed ?? false);
      knownSideChats.current.set(childKey, {
        parentId,
        status: childStatus,
        unread: childUnread,
        unreadSeq: childUnreadSeq ?? prevChild?.unreadSeq,
        dismissed,
      });
      const childSettledUnread =
        childUnread &&
        !childActive &&
        (!prevChild ||
          prevChild.status === "running" ||
          prevChild.status === "waiting" ||
          !prevChild.unread ||
          generationAdvanced);
      if (childSettledUnread) {
        const list = settledSideIdsByParent.get(parentId) ?? [];
        list.push(childId);
        settledSideIdsByParent.set(parentId, list);
      }
    };
    for (const upsert of effectiveFrame.upserts) {
      recordChildSideChat(
        upsert.session.id,
        upsert.session.parent_session_id,
        upsert.session.status,
        upsert.session.unread,
        upsert.unread_seq,
      );
    }
    for (const patch of effectiveFrame.patches) {
      recordChildSideChat(
        patch.id,
        patch.parent_session_id,
        patch.status,
        patch.unread,
        patch.unread_seq,
      );
    }
    let observedSelectedInFrame = false;
    for (const upsert of effectiveFrame.upserts) {
      const upsertKey = JSON.stringify([targetHostId, upsert.session.id]);
      const previousUnreadSeq =
        knownSessionMeta.current.get(upsertKey)?.unreadSeq;
      const previousBackgroundUnreadSeq =
        knownSessionMeta.current.get(upsertKey)?.backgroundUnreadSeq;
      const backgroundGenerationAdvanced =
        previousBackgroundUnreadSeq !== undefined &&
        upsert.background_unread_seq !== undefined &&
        upsert.background_unread_seq > previousBackgroundUnreadSeq;
      const isSelected =
        prevSelectedBeforeFrame !== undefined &&
        upsert.session.id === prevSelectedBeforeFrame.id;
      if (!isSelected) {
        acknowledgeBackgroundUnread(
          upsertKey,
          upsert.session.unread,
          upsert.background_unread_seq,
        );
      }
      if (
        backgroundGenerationAdvanced &&
        !isSelected &&
        upsert.session.unread
      ) {
        protectBackgroundUnread(upsertKey, upsert.background_unread_seq);
      }
      observeUnreadEpoch(upsertKey, upsert.session.unread);
      if (isSelected && prevSelectedBeforeFrame) {
        observedSelectedInFrame = true;
        observeForegroundUnreadTransition(
          targetHostId,
          prevSelectedBeforeFrame,
          upsert.session,
          {
            fromStateSync: true,
            itemLastEventSeq: upsert.last_event_seq,
            prevKnownLastEventSeq: prevSelectedKnownLastEventSeq,
            backgroundGenerationAdvanced,
            backgroundUnreadSeq: upsert.background_unread_seq,
            settledSideIds: settledSideIdsByParent.get(upsert.session.id),
          },
        );
      }
      knownSessionMeta.current.set(upsertKey, {
        lastEventSeq: upsert.last_event_seq,
        unreadSeq: upsert.unread_seq ?? previousUnreadSeq,
        backgroundUnreadSeq:
          upsert.background_unread_seq ?? previousBackgroundUnreadSeq,
        active: isSessionStatusActive(upsert.session),
        unread: upsert.session.unread,
      });
    }
    for (const patch of effectiveFrame.patches) {
      const patchKey = JSON.stringify([targetHostId, patch.id]);
      const previousUnreadSeq =
        knownSessionMeta.current.get(patchKey)?.unreadSeq;
      const previousBackgroundUnreadSeq =
        knownSessionMeta.current.get(patchKey)?.backgroundUnreadSeq;
      const backgroundGenerationAdvanced =
        previousBackgroundUnreadSeq !== undefined &&
        patch.background_unread_seq !== undefined &&
        patch.background_unread_seq > previousBackgroundUnreadSeq;
      const isSelected =
        prevSelectedBeforeFrame !== undefined &&
        patch.id === prevSelectedBeforeFrame.id;
      if (!isSelected) {
        acknowledgeBackgroundUnread(
          patchKey,
          patch.unread,
          patch.background_unread_seq,
        );
      }
      if (backgroundGenerationAdvanced && !isSelected && patch.unread) {
        protectBackgroundUnread(patchKey, patch.background_unread_seq);
      }
      observeUnreadEpoch(patchKey, patch.unread);
      if (isSelected && prevSelectedBeforeFrame) {
        observedSelectedInFrame = true;
        observeForegroundUnreadTransition(
          targetHostId,
          prevSelectedBeforeFrame,
          applySessionPatch(prevSelectedBeforeFrame, patch),
          {
            fromStateSync: true,
            itemLastEventSeq: patch.last_event_seq,
            prevKnownLastEventSeq: prevSelectedKnownLastEventSeq,
            backgroundGenerationAdvanced,
            backgroundUnreadSeq: patch.background_unread_seq,
            settledSideIds: settledSideIdsByParent.get(patch.id),
          },
        );
      }
      knownSessionMeta.current.set(patchKey, {
        lastEventSeq: patch.last_event_seq,
        unreadSeq: patch.unread_seq ?? previousUnreadSeq,
        backgroundUnreadSeq:
          patch.background_unread_seq ?? previousBackgroundUnreadSeq,
        active:
          patch.status === "running" ||
          patch.status === "waiting" ||
          patch.agent_session_busy === true,
        unread: patch.unread,
      });
    }
    if (prevSelectedBeforeFrame && !observedSelectedInFrame) {
      const settledForSelected = settledSideIdsByParent.get(
        prevSelectedBeforeFrame.id,
      );
      if (settledForSelected && settledForSelected.length > 0) {
        observeForegroundUnreadTransition(
          targetHostId,
          prevSelectedBeforeFrame,
          { ...prevSelectedBeforeFrame, unread: true },
          {
            fromStateSync: true,
            itemLastEventSeq: prevSelectedKnownLastEventSeq,
            prevKnownLastEventSeq: prevSelectedKnownLastEventSeq,
            settledSideIds: settledForSelected,
          },
        );
      }
    }
    setPinCache((old) => {
      const updated = applyStatesToPinnedSessions(
        old[targetHostId],
        effectiveFrame,
      );
      return sameSessionList(old[targetHostId], updated)
        ? old
        : { ...old, [targetHostId]: updated };
    });
    if (
      selection.current.hostId === targetHostId &&
      selection.current.projectId
    ) {
      const pid = selection.current.projectId;
      setSessions((old) => {
        const updated = applyStatesToProjectSessions(
          old,
          pid,
          effectiveFrame,
          selectedSessionId.current || undefined,
        );
        return sameSessionList(old, updated) ? old : updated;
      });
    }
    if (
      selection.current.hostId === targetHostId &&
      selectedSessionId.current
    ) {
      const sid = selectedSessionId.current;
      const scope = JSON.stringify([targetHostId, sid]);
      const knownSeq = foregroundCursors.current.get(scope) ?? 0;
      const matchedPatch = effectiveFrame.patches.find((p) => p.id === sid);
      const matchedUpsert = effectiveFrame.upserts.find(
        (u) => u.session.id === sid,
      );
      const remoteSeq =
        matchedPatch?.last_event_seq ?? matchedUpsert?.last_event_seq ?? 0;
      const remoteActive =
        matchedPatch?.status === "running" ||
        matchedPatch?.status === "waiting" ||
        matchedUpsert?.session.status === "running" ||
        matchedUpsert?.session.status === "waiting" ||
        matchedPatch?.agent_session_busy === true ||
        matchedUpsert?.session.agent_session_busy === true;
      if (hostHellos.current.get(targetHostId)?.event_stream === true) {
        if (remoteSeq > knownSeq || remoteActive) {
          focusedStreamHandlers.current
            .get(scope)
            ?.onStateHint(remoteSeq, remoteActive);
        }
      } else if (
        remoteSeq > knownSeq ||
        remoteActive ||
        (!effectiveFrame.reset && (matchedPatch || matchedUpsert))
      ) {
        wakeSessionPoll(targetHostId, sid);
      }
    }
    window.dispatchEvent(
      new CustomEvent(HOST_SESSION_STATES_EVENT, {
        detail: {
          hostId: targetHostId,
          frame: effectiveFrame,
          ...(shouldReconcileProjects ? { reconcileProjects: true } : {}),
        },
      }),
    );
  }
  const applyHostStateFrameRef = useRef(applyHostStateFrame);
  applyHostStateFrameRef.current = applyHostStateFrame;
  useEffect(() => {
    if (!native) return;
    return subscribeHostEvents((payload) => {
      const {
        host_id: targetHostId,
        server_id: payloadServerId,
        event,
      } = payload;
      if (!liveHosts.current.has(targetHostId)) return;
      const hello = hostHellos.current.get(targetHostId);
      if (!hello || hello.server_id !== payloadServerId) return;
      if (event.kind === "session_states") {
        applyHostStateFrameRef.current(targetHostId, {
          kind: "session_states",
          server_id: event.server_id,
          state_seq: event.state_seq,
          runtime_seq: event.runtime_seq,
          reset: event.reset,
          patches: event.patches,
          upserts: event.upserts,
        });
        return;
      }
      if (event.kind === "session_resync_required") {
        if (!event.session_id) {
          // Preserve the pre-drop cursor (clamped to any in-flight sync) so the
          // server serves an incremental delta that includes archived sessions
          // rather than dropping to a baseline snapshot that omits archived rows.
          hostCompensationTriggers.current.get(targetHostId)?.();
          if (
            selection.current.hostId === targetHostId &&
            selectedSessionId.current
          ) {
            focusedStreamHandlers.current
              .get(JSON.stringify([targetHostId, selectedSessionId.current]))
              ?.onResyncRequired();
          }
        } else {
          focusedStreamHandlers.current
            .get(JSON.stringify([targetHostId, event.session_id]))
            ?.onResyncRequired();
        }
        return;
      }
      if (event.kind === "session_events") {
        focusedStreamHandlers.current
          .get(JSON.stringify([targetHostId, event.session_id]))
          ?.onSessionEvents(event);
      }
    });
  }, []);
  const [pinCache, setPinCache] = useState(readPinnedCache);
  pinCacheRef.current = pinCache;
  const pendingSession = useRef<{
    hostId: string;
    projectId: string;
    id: string;
  } | null>(null);
  const [pinnedOrder, setPinnedOrder] = useState(readPinnedOrder);
  useEffect(() => writePinnedOrder(pinnedOrder), [pinnedOrder]);
  const pinned = orderPinnedSessions(
    pinnedSessions(pinCache, projects, hostId, sessions),
    pinnedOrder,
  );
  function movePinnedSession(source: string, target: string, after: boolean) {
    setPinnedOrder((old) =>
      movePinnedOrder(old, pinned, source, target, after),
    );
  }
  const pinnedHosts = JSON.stringify(
    hosts
      .filter(
        (target) => liveHosts.current.has(target.id) && !hostErrors[target.id],
      )
      .map((target) => ({
        id: target.id,
        version: hostConnectionVersions[target.id] ?? 0,
      })),
  );
  useEffect(() => {
    try {
      localStorage.setItem(
        "continue.pinned-sessions.v1",
        JSON.stringify(pinCache),
      );
    } catch {
      /* Display cache only. */
    }
  }, [pinCache]);
  useEffect(() => {
    if (!native) return;
    let disposed = false;
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const targets: { id: string }[] = JSON.parse(pinnedHosts);
    const eventStreamTargetIds: string[] = [];
    for (const target of targets) {
      const hello = hostHellos.current.get(target.id);
      if (hello?.event_stream === true) {
        eventStreamTargetIds.push(target.id);
        let syncInFlight = false;
        let inFlightAfter: SessionSyncWatermark | null = null;
        let queuedAfter: SessionSyncWatermark | null = null;
        let subscribed = false;
        const mergeQueuedAfter = (next: SessionSyncWatermark) => {
          if (queuedAfter === null) {
            queuedAfter = next;
          } else {
            queuedAfter = {
              stateSeq: Math.min(queuedAfter.stateSeq, next.stateSeq),
              runtimeSeq: Math.min(queuedAfter.runtimeSeq, next.runtimeSeq),
            };
          }
        };
        const resolveAfter = (
          options?: HostCompensationOptions,
        ): SessionSyncWatermark => {
          const wm = hostSyncWatermarks.current.get(target.id);
          const current: SessionSyncWatermark =
            wm && wm.serverId === hello.server_id
              ? { stateSeq: wm.stateSeq, runtimeSeq: wm.runtimeSeq }
              : { stateSeq: 0, runtimeSeq: 0 };
          let stateSeq =
            options?.afterStateSeq !== undefined
              ? Math.min(current.stateSeq, options.afterStateSeq)
              : current.stateSeq;
          let runtimeSeq =
            options?.afterRuntimeSeq !== undefined
              ? Math.min(current.runtimeSeq, options.afterRuntimeSeq)
              : current.runtimeSeq;
          if (inFlightAfter !== null) {
            stateSeq = Math.min(inFlightAfter.stateSeq, stateSeq);
            runtimeSeq = Math.min(inFlightAfter.runtimeSeq, runtimeSeq);
          }
          return { stateSeq, runtimeSeq };
        };
        const scheduleCompensation = (
          delayMs?: number,
          explicitAfter?: SessionSyncWatermark,
        ) => {
          if (disposed) return;
          if (explicitAfter) {
            mergeQueuedAfter(explicitAfter);
          }
          clearTimeout(timers.get(target.id));
          const ms =
            delayMs ??
            (document.visibilityState === "hidden"
              ? HOST_STATE_COMPENSATION_HIDDEN_MS
              : HOST_STATE_COMPENSATION_VISIBLE_MS);
          timers.set(
            target.id,
            setTimeout(() => void runCompensationSync(), ms),
          );
        };
        const runCompensationSync = async (
          explicitAfter?: SessionSyncWatermark,
        ) => {
          if (explicitAfter) {
            mergeQueuedAfter(explicitAfter);
          }
          if (disposed || syncInFlight) return;
          if (!subscribed) {
            await subscribeHost();
            return;
          }
          const after =
            queuedAfter !== null
              ? (() => {
                  const next = queuedAfter;
                  queuedAfter = null;
                  return next;
                })()
              : resolveAfter();
          syncInFlight = true;
          inFlightAfter = after;
          clearTimeout(timers.get(target.id));
          let nextDelay: number | undefined;
          let retryAfter: SessionSyncWatermark | undefined;
          try {
            const activeSid =
              selection.current.hostId === target.id &&
              selectedSessionId.current
                ? selectedSessionId.current
                : undefined;
            const result = await request(target.id, {
              method: "sync_session_states",
              server_id: hello.server_id,
              after_state_seq: after.stateSeq,
              after_runtime_seq: after.runtimeSeq,
              ...(activeSid ? { active_session_id: activeSid } : {}),
            });
            if (!disposed && result.kind === "session_states") {
              applyHostStateFrameRef.current(target.id, result);
            }
          } catch (cause) {
            if (!(cause instanceof HostConnectionError)) {
              nextDelay = 10_000;
              retryAfter = after;
            }
          } finally {
            syncInFlight = false;
            inFlightAfter = null;
            const hadQueued = queuedAfter !== null;
            if (retryAfter) {
              mergeQueuedAfter(retryAfter);
            }
            if (!disposed && liveHosts.current.has(target.id)) {
              if (hadQueued) {
                scheduleCompensation(0);
              } else {
                scheduleCompensation(nextDelay);
              }
            }
          }
        };
        const subscribeHost = async () => {
          if (disposed || syncInFlight) return;
          const wm = hostSyncWatermarks.current.get(target.id);
          const sameServer = wm && wm.serverId === hello.server_id;
          const after: SessionSyncWatermark = sameServer
            ? { stateSeq: wm.stateSeq, runtimeSeq: wm.runtimeSeq }
            : { stateSeq: 0, runtimeSeq: 0 };
          syncInFlight = true;
          inFlightAfter = after;
          clearTimeout(timers.get(target.id));
          try {
            const result = await request(target.id, {
              method: "subscribe_host",
              server_id: sameServer ? wm.serverId : hello.server_id,
              after_state_seq: after.stateSeq,
              after_runtime_seq: after.runtimeSeq,
            });
            if (!disposed && result.kind === "session_states") {
              subscribed = true;
              applyHostStateFrameRef.current(target.id, result);
            }
          } catch (cause) {
            if (!disposed && !(cause instanceof HostConnectionError)) {
              timers.set(
                target.id,
                setTimeout(() => void subscribeHost(), 5000),
              );
            }
          } finally {
            syncInFlight = false;
            inFlightAfter = null;
            if (!disposed && subscribed && liveHosts.current.has(target.id)) {
              if (queuedAfter !== null) {
                scheduleCompensation(0);
              } else {
                scheduleCompensation();
              }
            }
          }
        };
        hostCompensationTriggers.current.set(target.id, (options) => {
          const after = resolveAfter(options);
          if (syncInFlight) {
            mergeQueuedAfter(after);
            return;
          }
          void runCompensationSync(after);
        });
        void subscribeHost();
        continue;
      }
      if (hello?.incremental_sync === true) {
        let srvId = hello.server_id;
        let stateSeq = 0;
        let runtimeSeq = 0;
        const syncStates = async () => {
          if (disposed) return;
          const activeSid =
            selection.current.hostId === target.id && selectedSessionId.current
              ? selectedSessionId.current
              : undefined;
          const waitMs =
            stateSeq > 0 && hello.long_poll === true
              ? document.visibilityState === "hidden"
                ? 8000
                : 4000
              : undefined;
          let nextDelay =
            hello.long_poll === true
              ? document.visibilityState === "hidden"
                ? 1500
                : 250
              : 3000;
          try {
            const result = await request(target.id, {
              method: "sync_session_states",
              server_id: srvId,
              after_state_seq: stateSeq,
              after_runtime_seq: runtimeSeq,
              ...(activeSid ? { active_session_id: activeSid } : {}),
              ...(waitMs !== undefined ? { wait_ms: waitMs } : {}),
            });
            if (disposed) return;
            if (result.kind === "session_states") {
              srvId = result.server_id;
              stateSeq = result.state_seq;
              runtimeSeq = result.runtime_seq;
              applyHostStateFrameRef.current(target.id, result);
            }
          } catch {
            nextDelay = 5000;
          }
          if (!disposed) {
            timers.set(
              target.id,
              setTimeout(() => void syncStates(), nextDelay),
            );
          }
        };
        void syncStates();
        continue;
      }
      const pollPins = async () => {
        try {
          const result = await request(target.id, {
            method: "pinned_sessions",
          });
          if (!disposed && result.kind === "sessions") {
            setPinCache((old) =>
              sameSessionList(old[target.id], result.sessions)
                ? old
                : { ...old, [target.id]: result.sessions },
            );
          }
        } catch {
          /* Host discovery/reconnect handles offline hosts. Keep cached shortcuts. */
        }
        if (!disposed)
          timers.set(
            target.id,
            setTimeout(() => void pollPins(), 5000),
          );
      };
      void pollPins();
    }
    const triggerAllCompensations = () => {
      if (disposed) return;
      for (const id of eventStreamTargetIds) {
        hostCompensationTriggers.current.get(id)?.();
      }
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") triggerAllCompensations();
    };
    if (eventStreamTargetIds.length > 0) {
      window.addEventListener("online", triggerAllCompensations);
      document.addEventListener("visibilitychange", onVisibility);
    }
    return () => {
      disposed = true;
      timers.forEach((timer) => clearTimeout(timer));
      for (const id of eventStreamTargetIds) {
        hostCompensationTriggers.current.delete(id);
      }
      if (eventStreamTargetIds.length > 0) {
        window.removeEventListener("online", triggerAllCompensations);
        document.removeEventListener("visibilitychange", onVisibility);
      }
    };
  }, [pinnedHosts]);
  const [events, setEvents] = useState<Event[]>([]);
  const [predictionVisible, setPredictionVisible] = useState(true);
  const predictionVisibility = useRef(predictionVisible);
  predictionVisibility.current = predictionVisible;
  const predictionEpoch = useRef(0);
  const predictionSources = useRef(
    new BoundedMap<string, PredictionSource>(MAX_PREDICTION_SCOPES),
  );
  const predictionSends = useRef(
    new BoundedMap<string, PredictionSend>(MAX_PREDICTION_SCOPES),
  );
  const [prediction, setPrediction] = useState<{
    scope: string;
    sendScope: string;
    epoch: number;
    value: Extract<Response, { kind: "composer_prediction" }> &
      ComposerPredictionSnapshot;
  } | null>(null);
  function invalidatePrediction() {
    predictionEpoch.current++;
    setPrediction(null);
  }
  function harvestPredictionSend(
    scope: string,
    incoming: Event[],
    targetSession: string,
  ) {
    const observed = predictionAfterSend(
      predictionSends.current.get(scope),
      incoming,
      null,
      targetSession,
    );
    storePredictionSend(scope, observed.send, targetSession);
  }
  function storePredictionSend(
    scope: string,
    send: PredictionSend | undefined,
    targetSession: string,
  ) {
    if (send) predictionSends.current.set(scope, send);
    // Facts may invalidate a visible suggestion independently of this frame's
    // publication eligibility. Read the latest facts when React applies the update.
    setPrediction((old) =>
      old?.sendScope === scope &&
      !predictionAfterSend(
        predictionSends.current.get(scope),
        [],
        old.value,
        targetSession,
      ).allowed
        ? null
        : old,
    );
  }
  const [hasEarlierHistory, setHasEarlierHistory] = useState(false);
  const [earlierHistoryLoading, setEarlierHistoryLoading] = useState(false);
  const earlierLoads = useRef(new Set<string>());
  const [historyReadyScope, setHistoryReadyScope] = useState<string | null>(
    null,
  );
  const [error, setError] = useState("");
  const [admissionNotice, setAdmissionNotice] = useState<{
    host: string;
    session: string;
    text: string;
  }>();
  const [agentSessionTransitions, setAgentSessionTransitions] = useState<
    Record<string, AgentSessionTransition>
  >({});
  const unmounted = useRef(false);
  useEffect(() => {
    unmounted.current = false;
    return () => {
      unmounted.current = true;
    };
  }, []);
  const inFlightAgentOpens = useRef(
    new Map<string, { token: string; promise: Promise<void> }>(),
  );
  const openSessionChecks = useRef(new Set<string>());
  const [openCheckTick, setOpenCheckTick] = useState(0);
  const [fenceRestoreTick, setFenceRestoreTick] = useState(0);
  const [deferredUnreadTick, setDeferredUnreadTick] = useState(0);
  function captureSessionReadSnapshot(
    targetHostId: string,
    targetSessionId: string,
  ): SessionReadSnapshot {
    const key = JSON.stringify([targetHostId, targetSessionId]);
    const hostWm = hostSyncWatermarks.current.get(targetHostId);
    const sWm = sessionSyncWatermarks.current.get(key);
    const meta = knownSessionMeta.current.get(key);
    const fgCursor = foregroundCursors.current.get(key) ?? 0;
    const hasLastEventSeq = foregroundCursors.current.has(key);
    const current = findCurrentKnownSession(targetHostId, targetSessionId);
    const serverId = hostHellos.current.get(targetHostId)?.server_id;
    const unreadSideIds = new Set<string>();
    let unreadGenerationSeq = sWm?.unreadSeq ?? meta?.unreadSeq;
    const childPrefix = `[${JSON.stringify(targetHostId)},`;
    for (const [childKey, child] of knownSideChats.current.entries()) {
      if (
        !childKey.startsWith(childPrefix) ||
        child.parentId !== targetSessionId ||
        !child.unread
      ) {
        continue;
      }
      unreadSideIds.add((JSON.parse(childKey) as [string, string])[1]);
      if (child.unreadSeq !== undefined) {
        unreadGenerationSeq = Math.max(
          unreadGenerationSeq ?? 0,
          child.unreadSeq,
        );
      }
    }
    const observedStateSeq = hostWm
      ? hostWm.serverId === serverId
        ? Math.max(hostWm.stateSeq, sWm?.stateSeq ?? 0)
        : 0
      : (sWm?.stateSeq ?? 0);
    return {
      serverId,
      stateSeq: sWm?.stateSeq ?? hostWm?.resetStateSeq ?? 0,
      observedStateSeq,
      runtimeSeq: sWm?.runtimeSeq ?? hostWm?.resetRuntimeSeq ?? 0,
      lastEventSeq: fgCursor,
      hasLastEventSeq,
      knownLastEventSeq: Math.max(meta?.lastEventSeq ?? 0, fgCursor),
      hasKnownLastEventSeq:
        meta !== undefined || foregroundCursors.current.has(key),
      unreadGenerationSeq,
      unreadSideIds,
      backgroundUnreadSeq:
        sWm?.backgroundUnreadSeq ?? meta?.backgroundUnreadSeq,
      status: current?.status,
      sideChatStatus: current?.side_chat_status,
      localMutationGen: localSessionMutations.current.get(key)?.gen ?? 0,
      unreadEpoch: unreadEpochs.current.get(key) ?? 0,
      hadHostWatermark: hostWm !== undefined,
    };
  }
  function isReadCatchUpReady(snap: SessionReadSnapshot) {
    return snap.hasLastEventSeq && snap.lastEventSeq >= snap.knownLastEventSeq;
  }
  function readReceiptFrontier(snap: SessionReadSnapshot) {
    return {
      ...(snap.hasLastEventSeq
        ? { expected_last_event_seq: snap.lastEventSeq }
        : {}),
      ...(snap.observedStateSeq > 0
        ? { expected_state_seq: snap.observedStateSeq }
        : {}),
    };
  }
  async function refreshObservedStateFrontier(
    targetHostId: string,
    targetSessionId: string,
  ): Promise<boolean> {
    const hello = hostHellos.current.get(targetHostId);
    if (hello?.incremental_sync !== true) return false;
    const serverId = hello.server_id;
    const hostWm = hostSyncWatermarks.current.get(targetHostId);
    const wm = hostWm?.serverId === serverId ? hostWm : undefined;
    const sessionWm = sessionSyncWatermarks.current.get(
      JSON.stringify([targetHostId, targetSessionId]),
    );
    const stateSeq = Math.min(
      wm?.stateSeq ?? sessionWm?.stateSeq ?? 0,
      sessionWm?.stateSeq ?? wm?.stateSeq ?? 0,
    );
    const runtimeSeq = Math.min(
      wm?.runtimeSeq ?? sessionWm?.runtimeSeq ?? 0,
      sessionWm?.runtimeSeq ?? wm?.runtimeSeq ?? 0,
    );
    try {
      const result = await request(targetHostId, {
        method: "sync_session_states",
        server_id: serverId,
        after_state_seq: stateSeq,
        after_runtime_seq: runtimeSeq,
      });
      if (result.kind !== "session_states" || result.server_id !== serverId) {
        return false;
      }
      applyHostStateFrameRef.current(targetHostId, result);
      return true;
    } catch {
      return false;
    }
  }
  async function requestReadReceiptWithRecovery(
    targetHostId: string,
    targetSessionId: string,
    snap: SessionReadSnapshot,
    canRetry: () => boolean,
  ): Promise<{ response: Response; snapshot: SessionReadSnapshot }> {
    const send = (current: SessionReadSnapshot) =>
      request(targetHostId, {
        method: "mark_session_unread",
        session_id: targetSessionId,
        unread: false,
        ...readReceiptFrontier(current),
      });
    let snapshot = snap;
    const deferredKey = JSON.stringify([targetHostId, targetSessionId]);
    const deferredBefore = deferredUnreadSignature(deferredKey);
    let response = await send(snapshot);
    if (response.kind === "session" && response.session.unread && canRetry()) {
      const previous = snapshot;
      const refreshed = await refreshObservedStateFrontier(
        targetHostId,
        targetSessionId,
      );
      if (refreshed && canRetry()) {
        const next = captureSessionReadSnapshot(targetHostId, targetSessionId);
        const stateAdvanced =
          next.observedStateSeq > previous.observedStateSeq ||
          next.stateSeq > previous.stateSeq;
        const eventsDiscovered =
          next.hasKnownLastEventSeq &&
          (!previous.hasKnownLastEventSeq ||
            next.knownLastEventSeq > previous.knownLastEventSeq);
        const backgroundGenerationAdvanced =
          previous.backgroundUnreadSeq !== undefined &&
          next.backgroundUnreadSeq !== undefined &&
          next.backgroundUnreadSeq > previous.backgroundUnreadSeq;
        const unreadGenerationAdvanced =
          (previous.unreadGenerationSeq !== undefined &&
            next.unreadGenerationSeq !== undefined &&
            next.unreadGenerationSeq > previous.unreadGenerationSeq) ||
          [...next.unreadSideIds].some(
            (sideId) => !previous.unreadSideIds.has(sideId),
          );
        if (backgroundGenerationAdvanced) {
          // The server can advance the unread generation for a background
          // completion without adding a transcript event. Preserve that unseen
          // pane even when the state frame carried no patch to observe.
          protectBackgroundUnread(deferredKey, next.backgroundUnreadSeq);
        }
        const newDeferredReason = hasNewDeferredUnreadReason(
          deferredKey,
          deferredBefore,
        );
        if (
          stateAdvanced &&
          !eventsDiscovered &&
          !newDeferredReason &&
          !unreadGenerationAdvanced &&
          !backgroundGenerationAdvanced
        ) {
          // Sync can discover newer transcript metadata without delivering the
          // events themselves. Keep the original observed event frontier so a
          // retry cannot claim those unseen events were already read.
          snapshot = {
            ...next,
            lastEventSeq: previous.lastEventSeq,
            hasLastEventSeq: previous.hasLastEventSeq,
          };
          response = await send(snapshot);
        }
      }
    }
    return { response, snapshot };
  }
  function inspectSessionReadAdvance(
    targetHostId: string,
    targetSessionId: string,
    snap: SessionReadSnapshot,
  ) {
    const key = JSON.stringify([targetHostId, targetSessionId]);
    const hostWm = hostSyncWatermarks.current.get(targetHostId);
    const sWm = sessionSyncWatermarks.current.get(key);
    const meta = knownSessionMeta.current.get(key);
    const fgCursor = foregroundCursors.current.get(key) ?? 0;
    const localMut = localSessionMutations.current.get(key);
    const curLastEventSeq = Math.max(meta?.lastEventSeq ?? 0, fgCursor);
    const stateAdvanced =
      sWm !== undefined &&
      (snap.hadHostWatermark
        ? sWm.stateSeq > snap.stateSeq
        : hostWm !== undefined && sWm.stateSeq > hostWm.resetStateSeq);
    const runtimeAdvanced =
      sWm !== undefined &&
      (snap.hadHostWatermark
        ? sWm.runtimeSeq > snap.runtimeSeq
        : hostWm !== undefined && sWm.runtimeSeq > hostWm.resetRuntimeSeq);
    const baselineSettledDuringRead =
      !snap.hadHostWatermark &&
      sWm !== undefined &&
      ((sWm.session !== undefined && !isSessionStatusActive(sWm.session)) ||
        (sWm.patch !== undefined &&
          sWm.patch.status !== "running" &&
          sWm.patch.status !== "waiting" &&
          sWm.patch.agent_session_busy !== true));
    const eventsAdvanced =
      snap.hadHostWatermark && curLastEventSeq > snap.knownLastEventSeq;
    const localMutAdvanced = (localMut?.gen ?? 0) > snap.localMutationGen;
    const unreadAdvanced =
      (unreadEpochs.current.get(key) ?? 0) > snap.unreadEpoch;
    return {
      stateAdvanced,
      runtimeAdvanced,
      baselineSettledDuringRead,
      eventsAdvanced,
      localMutAdvanced,
      unreadAdvanced,
      anyAdvanced:
        stateAdvanced ||
        runtimeAdvanced ||
        eventsAdvanced ||
        localMutAdvanced ||
        unreadAdvanced,
      curLastEventSeq,
    };
  }
  function isSettledReadAckSession(
    targetHostId: string,
    targetSessionId: string,
  ): boolean {
    const current = findCurrentKnownSession(targetHostId, targetSessionId);
    return (
      current !== undefined &&
      current.status !== "running" &&
      current.status !== "waiting"
    );
  }
  function isSameReadAckConnection(
    targetHostId: string,
    serverId: string | undefined,
    connectionVersion: number | undefined,
    currentConnectionVersion: number | undefined,
  ): boolean {
    return (
      liveHosts.current.has(targetHostId) &&
      connectionVersions.current.get(targetHostId) === connectionVersion &&
      currentHostConnectionVersions.current[targetHostId] ===
        currentConnectionVersion &&
      hostHellos.current.get(targetHostId)?.server_id === serverId
    );
  }
  function resolveLatestSession(
    targetHostId: string,
    fallback: Session,
  ): Session {
    const key = JSON.stringify([targetHostId, fallback.id]);
    const inSessions =
      selection.current.hostId === targetHostId &&
      selection.current.projectId === fallback.project_id
        ? sessionsRef.current.find((s) => s.id === fallback.id)
        : undefined;
    const inPinned = (pinCacheRef.current[targetHostId] ?? []).find(
      (s) => s.id === fallback.id,
    );
    let latest = inSessions ?? inPinned ?? fallback;
    const sWm = sessionSyncWatermarks.current.get(key);
    const localMut = localSessionMutations.current.get(key);
    const syncOrder = sWm?.order ?? 0;
    const mutOrder = localMut?.order ?? 0;
    if (mutOrder > syncOrder && localMut) {
      latest = localMut.session;
    } else if (syncOrder > 0 && sWm) {
      if (sWm.session) {
        latest = sWm.session;
      } else if (sWm.patch) {
        latest = applySessionPatch(latest, sWm.patch);
      }
    }
    return latest;
  }
  function findCurrentKnownSession(
    targetHostId: string,
    targetSessionId: string,
  ): Session | undefined {
    const base =
      (selection.current.hostId === targetHostId
        ? sessionsRef.current.find((s) => s.id === targetSessionId)
        : undefined) ??
      (pinCacheRef.current[targetHostId] ?? []).find(
        (s) => s.id === targetSessionId,
      ) ??
      localSessionMutations.current.get(
        JSON.stringify([targetHostId, targetSessionId]),
      )?.session;
    return base ? resolveLatestSession(targetHostId, base) : undefined;
  }
  function isWorkspacePaneOpenForKind(kind: "sideChat" | "subagents"): boolean {
    const ws = workspaceRef.current;
    if (foregroundPage.current !== null || standaloneSideChatRef.current) {
      return false;
    }
    if (!ws.visible || (ws.expanded && ws.conversationActive)) {
      return false;
    }
    return ws.tabs.some((tab) => tab.id === ws.current && tab.kind === kind);
  }
  function activeVisibleSideChatId(): string | null {
    const ws = workspaceRef.current;
    if (foregroundPage.current !== null || standaloneSideChatRef.current) {
      return null;
    }
    if (!ws.visible || (ws.expanded && ws.conversationActive)) {
      return null;
    }
    const tab = ws.tabs.find((item) => item.id === ws.current);
    return tab?.kind === "sideChat" ? (sideChatId(tab.id) ?? null) : null;
  }
  function isMainConversationVisible(): boolean {
    if (
      foregroundPage.current !== null ||
      standaloneSideChatRef.current ||
      passwordPromptRef.current
    ) {
      return false;
    }
    const ws = workspaceRef.current;
    return !(ws.visible && ws.expanded && !ws.conversationActive);
  }
  function hasActiveDeferredUnread(key: string): boolean {
    const entry = deferredUnreadReasons.current.get(key);
    if (!entry) return false;
    return (
      entry.sideIds.size > 0 ||
      entry.anySideChat ||
      entry.background ||
      entry.manual ||
      entry.mainHidden
    );
  }
  function deferredUnreadSignature(key: string): DeferredUnreadSignature {
    const entry = deferredUnreadReasons.current.get(key);
    return {
      sideIds: new Set(entry?.sideIds),
      anySideChat: entry?.anySideChat ?? false,
      background: entry?.background ?? false,
      mainHidden: entry?.mainHidden ?? false,
    };
  }
  function hasNewDeferredUnreadReason(
    key: string,
    previous: DeferredUnreadSignature,
  ): boolean {
    const entry = deferredUnreadReasons.current.get(key);
    if (!entry) return false;
    if (
      (entry.anySideChat && !previous.anySideChat) ||
      (entry.background && !previous.background) ||
      (entry.mainHidden && !previous.mainHidden)
    ) {
      return true;
    }
    for (const sideId of entry.sideIds) {
      if (!previous.sideIds.has(sideId)) return true;
    }
    return false;
  }
  function ensureDeferredUnread(key: string): DeferredUnreadState {
    let entry = deferredUnreadReasons.current.get(key);
    if (!entry) {
      entry = {
        sideIds: new Set<string>(),
        anySideChat: false,
        background: false,
        backgroundProtected: false,
        manual: false,
        mainHidden: false,
      };
      deferredUnreadReasons.current.set(key, entry);
    }
    setDeferredUnreadTick((tick) => tick + 1);
    return entry;
  }
  function protectBackgroundUnread(key: string, unreadSeq?: number) {
    const entry = ensureDeferredUnread(key);
    entry.background = true;
    entry.backgroundProtected = true;
    if (unreadSeq !== undefined) entry.backgroundUnreadSeq = unreadSeq;
  }
  function acknowledgeBackgroundUnread(
    key: string,
    sessionUnread: boolean,
    unreadSeq: number | undefined,
  ) {
    if (sessionUnread) return;
    const entry = deferredUnreadReasons.current.get(key);
    if (!entry?.background) return;
    if (
      entry.backgroundUnreadSeq !== undefined &&
      unreadSeq !== undefined &&
      unreadSeq < entry.backgroundUnreadSeq
    ) {
      return;
    }
    entry.background = false;
    entry.backgroundProtected = false;
    entry.backgroundUnreadSeq = undefined;
    completedReadEpochs.current.delete(key);
    pruneEmptyDeferredUnread(key);
    setDeferredUnreadTick((tick) => tick + 1);
  }
  function pruneEmptyDeferredUnread(key: string) {
    if (!hasActiveDeferredUnread(key)) {
      deferredUnreadReasons.current.delete(key);
    }
  }
  function consumeViewedDeferredUnread(key: string): boolean {
    const visibleSide = activeVisibleSideChatId();
    if (visibleSide !== null) {
      const [targetHostId] = JSON.parse(key) as [string, string];
      const childKey = JSON.stringify([targetHostId, visibleSide]);
      const child = knownSideChats.current.get(childKey);
      if (child && !child.dismissed) {
        knownSideChats.current.set(childKey, { ...child, dismissed: true });
      }
    }
    const entry = deferredUnreadReasons.current.get(key);
    if (!entry) return false;
    let changed = false;
    if (entry.mainHidden && isMainConversationVisible()) {
      entry.mainHidden = false;
      changed = true;
    }
    if (visibleSide !== null) {
      if (entry.sideIds.delete(visibleSide)) changed = true;
      if (entry.anySideChat) {
        entry.anySideChat = false;
        changed = true;
      }
      if (changed) completedReadEpochs.current.delete(key);
    }
    if (entry.background && isWorkspacePaneOpenForKind("subagents")) {
      entry.background = false;
      entry.backgroundProtected = false;
      entry.backgroundUnreadSeq = undefined;
      changed = true;
      completedReadEpochs.current.delete(key);
    }
    if (!hasActiveDeferredUnread(key)) {
      deferredUnreadReasons.current.delete(key);
      return changed;
    }
    return changed;
  }
  function activeKnownSideIdsForParent(
    targetHostId: string,
    parentId: string,
  ): string[] {
    const prefix = `[${JSON.stringify(targetHostId)},`;
    const ids: string[] = [];
    for (const [childKey, meta] of knownSideChats.current.entries()) {
      if (
        childKey.startsWith(prefix) &&
        meta.parentId === parentId &&
        (meta.status === "running" || meta.status === "waiting")
      ) {
        const parsed = JSON.parse(childKey) as [string, string];
        ids.push(parsed[1]);
      }
    }
    return ids;
  }
  function reconcileKnownSideUnreadReasons(
    targetHostId: string,
    parentId: string,
  ) {
    const parentKey = JSON.stringify([targetHostId, parentId]);
    const prefix = `[${JSON.stringify(targetHostId)},`;
    const existing = deferredUnreadReasons.current.get(parentKey);
    for (const [childKey, meta] of knownSideChats.current.entries()) {
      if (!childKey.startsWith(prefix) || meta.parentId !== parentId) continue;
      const sideId = (JSON.parse(childKey) as [string, string])[1];
      if (!meta.unread) {
        existing?.sideIds.delete(sideId);
        continue;
      }
      if (meta.status !== "running" && meta.status !== "waiting") {
        if (!meta.dismissed)
          ensureDeferredUnread(parentKey).sideIds.add(sideId);
      }
    }
    pruneEmptyDeferredUnread(parentKey);
  }
  function observeForegroundUnreadTransition(
    targetHostId: string,
    prev: Session | undefined,
    next: Session,
    options?: {
      events?: readonly Event[];
      sideChatSettled?: boolean;
      settledSideIds?: readonly string[];
      fromStateSync?: boolean;
      itemLastEventSeq?: number;
      prevKnownLastEventSeq?: number;
      backgroundGenerationAdvanced?: boolean;
      backgroundUnreadSeq?: number;
    },
  ) {
    if (
      selection.current.hostId !== targetHostId ||
      selectedSessionId.current !== next.id
    ) {
      return;
    }
    const key = JSON.stringify([targetHostId, next.id]);
    if (
      !next.unread ||
      next.status === "running" ||
      next.status === "waiting"
    ) {
      deferredUnreadReasons.current.delete(key);
      return;
    }
    const backgroundGenerationAdvanced =
      options?.backgroundGenerationAdvanced === true;
    if (backgroundGenerationAdvanced) {
      // Preserve an independently hidden task result even when this frame also
      // contains visible main content or a settled side chat.
      protectBackgroundUnread(key, options?.backgroundUnreadSeq);
    }
    const incomingEvents = options?.events;
    const hasMainTurnState =
      incomingEvents !== undefined &&
      incomingEvents.some((e) => e.event.kind === "state");
    const hasMainForegroundContent =
      hasMainTurnState ||
      (incomingEvents !== undefined &&
        incomingEvents.some(
          (e) =>
            e.event.kind === "user" ||
            e.event.kind === "queued_message_sent" ||
            e.event.kind === "text" ||
            e.event.kind === "notice",
        ));
    if (hasMainForegroundContent) {
      const mainVisible = isMainConversationVisible();
      if (!mainVisible) {
        ensureDeferredUnread(key).mainHidden = true;
      }
      const existing = deferredUnreadReasons.current.get(key);
      if (existing) {
        if (!existing.backgroundProtected) existing.background = false;
        if (mainVisible) existing.mainHidden = false;
        if (hasMainTurnState) existing.manual = false;
        pruneEmptyDeferredUnread(key);
      }
      return;
    }
    const settledSideIds = options?.settledSideIds;
    if (settledSideIds && settledSideIds.length > 0) {
      const existing = deferredUnreadReasons.current.get(key);
      if (existing?.anySideChat) {
        existing.anySideChat = false;
      }
      for (const sid of settledSideIds) {
        // Record even the visible side. The read-ack effect consumes it on the
        // next render while leaving every other side ID protected.
        ensureDeferredUnread(key).sideIds.add(sid);
      }
      return;
    }
    const mainEventAdvancedFromSync =
      options?.fromStateSync === true &&
      (options.itemLastEventSeq ?? 0) > (options.prevKnownLastEventSeq ?? 0);
    if (mainEventAdvancedFromSync && !isMainConversationVisible()) {
      ensureDeferredUnread(key).mainHidden = true;
    }
    if (
      prev &&
      (prev.status === "running" || prev.status === "waiting") &&
      !isMainConversationVisible()
    ) {
      // A state-only completion patch may arrive without the final transcript
      // events. It is still unseen while the main conversation is hidden.
      ensureDeferredUnread(key).mainHidden = true;
    }
    if (
      !prev ||
      prev.unread ||
      prev.status === "running" ||
      prev.status === "waiting"
    ) {
      return;
    }
    const wasSideActive =
      options?.sideChatSettled === true ||
      prev.side_chat_status === "running" ||
      prev.side_chat_status === "waiting";
    const nowSideActive =
      next.side_chat_status === "running" ||
      next.side_chat_status === "waiting";
    if (wasSideActive && !nowSideActive) {
      const candidateSideIds = activeKnownSideIdsForParent(
        targetHostId,
        next.id,
      );
      const visibleSide = activeVisibleSideChatId();
      if (candidateSideIds.length > 0) {
        for (const sid of candidateSideIds) {
          ensureDeferredUnread(key).sideIds.add(sid);
        }
        pruneEmptyDeferredUnread(key);
      } else if (visibleSide === null) {
        ensureDeferredUnread(key).anySideChat = true;
      } else {
        const existing = deferredUnreadReasons.current.get(key);
        if (existing) {
          existing.anySideChat = false;
          pruneEmptyDeferredUnread(key);
        }
      }
      return;
    }
    if (mainEventAdvancedFromSync) {
      return;
    }
    const isBackgroundEvents =
      incomingEvents === undefined ||
      incomingEvents.length === 0 ||
      incomingEvents.every((e) => e.event.kind === "subagent") ||
      (Boolean(prev.agent_session_busy) && !next.agent_session_busy);
    if (isBackgroundEvents) {
      // Record the reason even while the tasks pane is open. The read-ack
      // effect consumes it only after confirming that pane is still visible.
      ensureDeferredUnread(key).background = true;
    }
  }
  function consumeOpenSessionCheck(targetHostId: string, value: Session) {
    const key = agentSessionKey(targetHostId, value.id);
    if (
      openSessionChecks.current.delete(key) &&
      value.agent !== "cursor" &&
      value.agent_session_open === false &&
      !value.archived &&
      !value.agent_close_pending
    ) {
      setOpenCheckTick((tick) => tick + 1);
    }
  }
  function clearAgentSessionTransition(key: string, pendingOnly = false) {
    setAgentSessionTransitions((old) => {
      const current = old[key];
      if (!current) return old;
      if (
        pendingOnly &&
        current.phase !== "opening" &&
        current.phase !== "restoring"
      ) {
        return old;
      }
      const next = { ...old };
      delete next[key];
      return next;
    });
  }
  // Native-open evidence is reserved for a live Agent process. Cursor Open
  // prepares only its Host actor; idle per-turn sessions have no native process.
  const openedEvidence = useRef(
    new BoundedMap<string, string>(MAX_EVIDENCE_ENTRIES),
  );
  const preparedEvidence = useRef(
    new BoundedMap<string, string>(MAX_EVIDENCE_ENTRIES),
  );
  const currentRestoreVersions = useRef(restoreVersions);
  currentRestoreVersions.current = restoreVersions;
  const [modal, setModal] = useState<"project" | "settings" | "skills" | null>(
    null,
  );
  const [settingsTab, setSettingsTab] = useState<
    | "environments"
    | "agents"
    | "providers"
    | "skills"
    | "browser"
    | "ssh"
    | "archived"
    | "appearance"
    | "shortcuts"
    | "about"
  >("environments");
  const foregroundPage = useRef(modal);
  foregroundPage.current = modal;
  const [settingsReturnToProject, setSettingsReturnToProject] = useState(false);
  const [busy, setBusy] = useState(false);
  const [projectPath, setProjectPath] = useState("");
  const [projectName, setProjectName] = useState("");
  const [projectHostId, setProjectHostId] = useState("local");
  const panel = workspace.visible;
  const setPanel = (value: boolean | ((current: boolean) => boolean)) =>
    setWorkspace((state) => ({
      visible: typeof value === "function" ? value(state.visible) : value,
    }));
  const [sidebarOpen, setSidebarOpen] = useState(
    () => readSidebarPreference().open,
  );
  const [leftWidth, setLeftWidth] = useState(
    () => readSidebarPreference().width,
  );
  useEffect(() => {
    try {
      localStorage.setItem(
        "continue.sidebar.v1",
        JSON.stringify({ open: sidebarOpen, width: leftWidth }),
      );
    } catch {
      /* Nonessential layout preference. */
    }
  }, [sidebarOpen, leftWidth]);
  function toggleSidebar() {
    setSidebarOpen((open) => !open);
  }
  const [windowWidth, setWindowWidth] = useState(() => window.innerWidth);
  useEffect(() => {
    const update = () => setWindowWidth(window.innerWidth);
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, []);
  const rightWidth = clampWorkspaceWidth(
    workspace.width,
    windowWidth,
    sidebarOpen ? leftWidth : 0,
  );
  function restoreWorkspace() {
    const sidebarWidth = sidebarOpen ? leftWidth : 0;
    const stageWidth = stageAvailableWidth(window.innerWidth, sidebarWidth);
    setWorkspace({
      visible: true,
      expanded: false,
      width: clampWorkspaceWidthInStage(
        stageWidth - CONVERSATION_MIN_WIDTH - WORKSPACE_HANDLE_WIDTH,
        stageWidth,
      ),
    });
  }
  const host = hosts.find((h) => h.id === hostId) ?? localHost;
  const project = projects.find(
    (p) => p.id === projectId && p.hostId === hostId,
  );
  const session = sessions.find((s) => s.id === sessionId);
  const projectAgentScopeKey = projectId
    ? JSON.stringify([hostId, projectId])
    : "";
  const storedProjectAgent = (() => {
    if (!projectId) return null;
    try {
      const raw = readStorageItem(
        `continue.project-agent.v1:${projectAgentScopeKey}`,
      );
      return raw && raw.length <= 64 && /^[a-z0-9_-]+$/i.test(raw) ? raw : null;
    } catch {
      return null;
    }
  })();
  const preferredDraftAgentId = projectId
    ? (draftAgents[projectAgentScopeKey] ??
      storedProjectAgent ??
      draftAgents[hostId])
    : draftAgents[hostId];
  const agent = session
    ? agents.find((a) => a.id === session.agent)
    : (agents.find(
        (a) => a.id === preferredDraftAgentId && a.available !== false,
      ) ??
      agents.find((a) => a.available) ??
      agents.find((a) => a.id === preferredDraftAgentId) ??
      agents[0]);
  function selectAgent(id: string) {
    if (
      session ||
      sending.current ||
      !connected ||
      !agents.some((a) => a.id === id && a.available)
    )
      return;
    navigationRevision.current++;
    if (projectId) {
      const key = JSON.stringify([hostId, projectId]);
      setDraftAgents((old) => ({ ...old, [key]: id }));
      try {
        localStorage.setItem(`continue.project-agent.v1:${key}`, id);
      } catch {
        /* Nonessential per-project preference. */
      }
    } else {
      setDraftAgents((old) => ({ ...old, [hostId]: id }));
    }
    setError("");
  }
  const selection = useRef({ hostId, projectId });
  selection.current = { hostId, projectId };
  useEffect(() => {
    const disconnected = (event: globalThis.Event) => {
      const failure = (event as unknown as CustomEvent<HostConnectionError>)
        .detail;
      lostHosts.current.add(failure.hostId);
      liveHosts.current.delete(failure.hostId);
      setHostErrors((old) => ({ ...old, [failure.hostId]: failure.message }));
      if (selection.current.hostId === failure.hostId) {
        invalidatePrediction();
        setError(failure.message);
        setConnected(false);
      }
      if (hostHellos.current.get(failure.hostId)?.event_stream === true) {
        reconnectTriggers.current.get(failure.hostId)?.(false);
      }
    };
    window.addEventListener(
      HOST_DISCONNECTED_EVENT,
      disconnected as EventListener,
    );
    return () =>
      window.removeEventListener(
        HOST_DISCONNECTED_EVENT,
        disconnected as EventListener,
      );
  }, []);
  const pendingSend = useRef<
    | {
        id: string;
        host: string;
        session: string;
        text: string;
        model: string | null;
        effort: Effort | null;
        permission_mode: string | null;
      }
    | undefined
  >(undefined);
  useEffect(() => {
    if (native)
      void loadHosts()
        .then(setHosts)
        .catch((e) => setError(message(e)));
  }, []);
  useEffect(() => writeCatalog(catalog), [catalog]);
  function updateProjects(id: string, values: Project[]) {
    setCatalog((old) => ({ ...old, [id]: values }));
  }
  function reconcileConnectedHost(targetId: string, nextServerId: string) {
    const oldServer = seenServers.current.get(targetId);
    const serverChanged = Boolean(oldServer && oldServer !== nextServerId);
    if (serverChanged) {
      clearHostHistory(targetId);
      clearSubagentHostCache(targetId, nextServerId);
      clearHostSessionMeta(targetId);
    }
    if (lostHosts.current.delete(targetId) || serverChanged) {
      const nextRestore = (currentRestoreVersions.current[targetId] ?? 0) + 1;
      currentRestoreVersions.current = {
        ...currentRestoreVersions.current,
        [targetId]: nextRestore,
      };
      setRestoreVersions((old) => ({
        ...old,
        [targetId]: nextRestore,
      }));
    }
    seenServers.current.set(targetId, nextServerId);
  }
  function initializeHost(target: Host, force = false, password?: string) {
    const hello = !force && cachedHello(target);
    if (hello)
      return Promise.resolve({
        hello,
        projects: catalog[target.id] ?? [],
        reused: true,
      });
    const key = JSON.stringify(target);
    const pending = initializingHosts.current.get(key);
    if (pending && !force) return pending;
    // Fence the old transport immediately, before its pending requests reject.
    // Publish the generation only after the replacement is initialized.
    currentHostConnectionVersions.current = Object.fromEntries(
      Object.entries(currentHostConnectionVersions.current).filter(
        ([id]) => id !== target.id,
      ),
    );
    let replacedTransport = false;
    const promise = (async (): Promise<HostInitialization> => {
      const hello = await connectWithPrompt(target, !force, password);
      if (hello.kind !== "hello")
        throw new Error(hello.kind === "error" ? hello.message : "连接失败");
      replacedTransport = true;
      const result = await request(target.id, { method: "projects" });
      if (result.kind !== "projects") throw new Error("无法加载主机项目");
      // Publish both identities synchronously before React commits the new version.
      const version = (connectionVersions.current.get(target.id) ?? 0) + 1;
      connectionVersions.current.set(target.id, version);
      currentHostConnectionVersions.current = {
        ...currentHostConnectionVersions.current,
        [target.id]: version,
      };
      if (selection.current.hostId === target.id) invalidatePrediction();
      setHostConnectionVersions((old) => ({ ...old, [target.id]: version }));
      return { hello, projects: result.projects, reused: false };
    })()
      .catch((error) => {
        if (replacedTransport) {
          liveHosts.current.delete(target.id);
          lostHosts.current.add(target.id);
          if (selection.current.hostId === target.id) {
            setConnected(false);
          }
        }
        throw error;
      })
      .finally(() => {
        if (initializingHosts.current.get(key) === promise)
          initializingHosts.current.delete(key);
      });
    initializingHosts.current.set(key, promise);
    return promise;
  }
  async function refreshHost(target: Host, force = true) {
    try {
      const result = await initializeHost(target, force);
      reconcileConnectedHost(target.id, result.hello.server_id);
      connectedHosts.current.add(target.id);
      liveHosts.current.add(target.id);
      updateProjects(target.id, result.projects);
      setHostErrors((old) => ({ ...old, [target.id]: "" }));
      if (target.id === selection.current.hostId) {
        refreshedHosts.current.add(target.id);
        setRetry((v) => v + 1);
      }
    } catch (e) {
      liveHosts.current.delete(target.id);
      lostHosts.current.add(target.id);
      currentHostConnectionVersions.current = Object.fromEntries(
        Object.entries(currentHostConnectionVersions.current).filter(
          ([id]) => id !== target.id,
        ),
      );
      setHostErrors((old) => ({ ...old, [target.id]: message(e) }));
      if (target.id === selection.current.hostId) {
        setConnected(false);
        setError(message(e));
      }
    }
  }
  // Discover each saved host independently; one offline host cannot hide the others.
  useEffect(() => {
    if (!native) return;
    let disposed = false;
    for (const target of hosts) {
      if (cachedHello(target)) continue;
      void initializeHost(target)
        .then((result) => {
          if (!disposed) {
            reconcileConnectedHost(target.id, result.hello.server_id);
            connectedHosts.current.add(target.id);
            liveHosts.current.add(target.id);
            updateProjects(target.id, result.projects);
            setHostErrors((old) => ({ ...old, [target.id]: "" }));
          }
        })
        .catch((e) => {
          if (!disposed)
            setHostErrors((old) => ({ ...old, [target.id]: message(e) }));
        });
    }
    return () => {
      disposed = true;
    };
  }, [hosts]);
  useEffect(() => {
    if (!native) {
      setError("请通过 make dev 启动桌面应用。浏览器预览不连接主机。");
      return;
    }
    let disposed = false;
    const force =
      lastConnectionRetry.current !== retry &&
      !refreshedHosts.current.delete(hostId);
    lastConnectionRetry.current = retry;
    const reuseConnection = !force && !!cachedHello(host);
    setConnecting(!reuseConnection);
    setConnected(reuseConnection);
    void initializeHost(host, force)
      .then(({ hello: r, projects: hostProjects, reused }) => {
        if (disposed) return;
        reconcileConnectedHost(host.id, r.server_id);
        setServerId(r.server_id);
        setAgents(r.agents);
        let missingProject = false;
        if (!reused) updateProjects(host.id, hostProjects);
        missingProject =
          selection.current.hostId === host.id &&
          !!selection.current.projectId &&
          !hostProjects.some((p) => p.id === selection.current.projectId);
        setProjectId((id) =>
          id
            ? hostProjects.some((p) => p.id === id)
              ? id
              : ""
            : (hostProjects[0]?.id ?? ""),
        );
        connectedHosts.current.add(host.id);
        liveHosts.current.add(host.id);
        setConnected(true);
        setHostErrors((old) => ({ ...old, [host.id]: "" }));
        setError(
          missingProject ? "所选项目已不在该主机上，请重新选择项目" : "",
        );
      })
      .catch((e) => {
        if (!disposed) {
          liveHosts.current.delete(host.id);
          setHostErrors((old) => ({ ...old, [host.id]: message(e) }));
          setError(message(e));
        }
      })
      .finally(() => {
        if (!disposed) setConnecting(false);
      });
    return () => {
      disposed = true;
    };
    // Host changes are keyed by immutable id; retry reconnects without dropping history.
  }, [hostId, retry]);
  useEffect(() => {
    if (!native) return;
    let disposed = false;
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const backoffs = new Map<string, number>();
    for (const target of hosts) {
      const schedule = (delayMs: number) => {
        if (disposed) return;
        clearTimeout(timers.get(target.id));
        timers.set(
          target.id,
          setTimeout(() => void recover(), delayMs),
        );
      };
      const recover = async () => {
        if (disposed) return;
        const usesEventStream =
          hostHellos.current.get(target.id)?.event_stream === true;
        if (
          !cachedHello(target) &&
          !initializingHosts.current.has(JSON.stringify(target)) &&
          !passwordChallenges.current.some((c) => c.host.id === target.id)
        ) {
          await refreshHost(target, false);
        }
        if (disposed) return;
        if (cachedHello(target)) {
          backoffs.delete(target.id);
          schedule(5000);
        } else if (usesEventStream) {
          const prev =
            backoffs.get(target.id) ?? EVENT_STREAM_RECONNECT_INITIAL_MS;
          const next = Math.min(prev * 2, EVENT_STREAM_RECONNECT_MAX_MS);
          backoffs.set(target.id, next);
          schedule(prev);
        } else {
          schedule(5000);
        }
      };
      reconnectTriggers.current.set(target.id, (immediate) => {
        if (disposed) return;
        backoffs.set(target.id, EVENT_STREAM_RECONNECT_INITIAL_MS);
        schedule(immediate ? 0 : EVENT_STREAM_RECONNECT_INITIAL_MS);
      });
      schedule(5000);
    }
    const onNetworkWake = () => {
      if (disposed) return;
      for (const target of hosts) {
        if (!cachedHello(target)) {
          reconnectTriggers.current.get(target.id)?.(true);
        }
      }
    };
    const onVisibilityWake = () => {
      if (document.visibilityState === "visible") onNetworkWake();
    };
    window.addEventListener("online", onNetworkWake);
    document.addEventListener("visibilitychange", onVisibilityWake);
    return () => {
      disposed = true;
      window.removeEventListener("online", onNetworkWake);
      document.removeEventListener("visibilitychange", onVisibilityWake);
      timers.forEach((timer) => clearTimeout(timer));
      for (const target of hosts) {
        reconnectTriggers.current.delete(target.id);
      }
    };
  }, [hosts]);
  useEffect(() => {
    if (!projectId || !connected) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      const snap = beginProjectSessionsFetch(hostId, projectId);
      try {
        const r = await request(hostId, {
          method: "sessions",
          project_id: projectId,
        });
        if (
          !disposed &&
          r.kind === "sessions" &&
          isProjectSessionsFetchCurrent(hostId, projectId, snap)
        ) {
          const pending = pendingSession.current;
          const desired =
            pending?.hostId === hostId && pending.projectId === projectId
              ? pending.id
              : null;
          if (desired && !r.sessions.some((s) => s.id === desired)) {
            const detail = await request(hostId, {
              method: "poll",
              session_id: desired,
              after: Number.MAX_SAFE_INTEGER,
            });
            if (
              disposed ||
              !isProjectSessionsFetchCurrent(hostId, projectId, snap)
            )
              return;
            if (
              detail.kind === "events" &&
              detail.session.project_id === projectId
            )
              r.sessions.push(detail.session);
          }
          if (desired) pendingSession.current = null;
          setSessions((old) =>
            mergeFetchedProjectSessions(
              hostId,
              projectId,
              r.sessions,
              snap,
              old,
              selectedSessionId.current || desired || undefined,
            ),
          );
          setSessionId((id) => sessionAfterRefresh(id, desired, draft.current));
        }
      } catch (e) {
        if (!disposed && !(e instanceof HostConnectionError))
          setError(message(e));
      }
      if (
        !disposed &&
        hostHellos.current.get(hostId)?.incremental_sync !== true
      )
        timer = setTimeout(() => void refresh(), 5000);
    };
    void refresh();
    return () => {
      disposed = true;
      clearTimeout(timer);
    };
  }, [projectId, hostId, connected]);
  useEffect(() => {
    if (!sessionId || !connected) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let graceTimer: ReturnType<typeof setTimeout> | undefined;
    let pendingGraceSeq = 0;
    const scope = JSON.stringify([hostId, sessionId]);
    const cached = historyCache.get(scope);
    const cachedHasEarlier = historyCache.hasEarlier(scope);
    const cachedBefore = historyCache.before(scope);
    let cursor = cached?.at(-1)?.seq ?? 0;
    foregroundCursors.current.set(scope, cursor);
    let lastSessionRev: string | undefined;
    let lastPredictionKey: string | undefined;
    let lastObservedSession: Session | undefined;
    let lastObservedActive = false;
    let markingRead = false;
    let replaying = cached === undefined;
    let replay: Event[] = [];
    activeEventsRef.current = { scope, events: cached ?? [] };
    activeEarlierRef.current = cached
      ? { scope, hasEarlier: cachedHasEarlier, before: cachedBefore }
      : null;
    setPrediction(null);
    setHistoryReadyScope(cached ? scope : null);
    setEvents(cached ?? []);
    setHasEarlierHistory(cachedHasEarlier);
    setEarlierHistoryLoading(false);
    const activeHostHello = cachedHello(host) ?? hostHellos.current.get(hostId);
    const windowed = activeHostHello?.history_window === true;
    const useEventStream = activeHostHello?.event_stream === true;
    let initialWindow = replaying && windowed;
    let before: number | null = null;
    let idlePolls = 0;
    let inFlight = false;
    let catchingUp = false;
    let deferredPushSeq = 0;
    let deferredPushDirty = false;
    const connectionVersion = hostConnectionVersions[hostId] ?? 0;
    const currentConnectionVersion =
      currentHostConnectionVersions.current[hostId];
    const sourceServer = hostHellos.current.get(hostId)?.server_id;
    const predictionScope = JSON.stringify([
      hostId,
      projectId,
      sessionId,
      connectionVersion,
    ]);
    // Durable identity outlives a same-server transport replacement.
    const predictionSendScope = JSON.stringify([
      hostId,
      projectId,
      sessionId,
      sourceServer,
    ]);
    function currentPredictionFrame(
      frame: Extract<Response, { kind: "history" | "events" }>,
    ) {
      return (
        !disposed &&
        liveHosts.current.has(hostId) &&
        connectionVersions.current.get(hostId) === connectionVersion &&
        currentHostConnectionVersions.current[hostId] === connectionVersion &&
        hostHellos.current.get(hostId)?.server_id === sourceServer &&
        selection.current.hostId === hostId &&
        selection.current.projectId === projectId &&
        selectedSessionId.current === sessionId &&
        frame.session.id === sessionId &&
        frame.session.project_id === projectId
      );
    }
    function consumePrediction(
      frame: Extract<Response, { kind: "history" | "events" }>,
      epoch: number,
    ) {
      if (!currentPredictionFrame(frame)) return;
      harvestPredictionSend(predictionSendScope, frame.events, sessionId);
      const previous = predictionSources.current.get(predictionScope) ?? null;
      const observed = observePredictionSource(
        previous,
        frame.events,
        sessionId,
      );
      // These durable User facts advance the transcript cursor even if Send has
      // superseded this request's publication epoch. Never discard their frontier.
      if (observed) predictionSources.current.set(predictionScope, observed);
      if (observed !== previous)
        setPrediction((old) => (old?.scope === predictionScope ? null : old));
      if (epoch !== predictionEpoch.current) return;
      if (
        frame.kind === "events" &&
        frame.prediction_unchanged === true &&
        frame.events.length === 0
      ) {
        return;
      }
      const afterSend = predictionAfterSend(
        predictionSends.current.get(predictionSendScope),
        frame.events,
        frame.composer_prediction,
        sessionId,
      );
      storePredictionSend(predictionSendScope, afterSend.send, sessionId);
      const candidate = consumePredictionSnapshot(
        observed,
        frame.composer_prediction,
      );
      const consumed =
        afterSend.allowed || candidate.snapshot === undefined
          ? candidate
          : { frontier: observed, snapshot: null };
      if (consumed.frontier)
        predictionSources.current.set(predictionScope, consumed.frontier);
      if (consumed.frontier !== observed)
        setPrediction((old) => (old?.scope === predictionScope ? null : old));
      publishPrediction(frame.session, epoch, consumed.snapshot);
    }
    function publishPrediction(
      current: Session,
      epoch: number,
      value: ComposerPredictionSnapshot | null | undefined,
    ) {
      if (value === undefined) return;
      if (
        !value ||
        sending.current ||
        current.status !== "completed" ||
        current.archived ||
        current.agent === "opencode" ||
        !predictionVisibility.current ||
        foregroundPage.current === "settings" ||
        foregroundPage.current === "skills" ||
        document.visibilityState === "hidden"
      ) {
        setPrediction((old) => (old?.scope === predictionScope ? null : old));
        return;
      }
      setPrediction({
        scope: predictionScope,
        sendScope: predictionSendScope,
        epoch,
        value: { ...value, kind: "composer_prediction", session_id: sessionId },
      });
    }
    function clearGraceTimer() {
      clearTimeout(graceTimer);
      graceTimer = undefined;
      pendingGraceSeq = 0;
    }
    function scheduleGraceCompensation(delayMs = FOCUSED_PUSH_GRACE_MS) {
      if (disposed || graceTimer !== undefined) return;
      graceTimer = setTimeout(() => {
        graceTimer = undefined;
        pendingGraceSeq = 0;
        if (!disposed) void poll();
      }, delayMs);
    }
    function scheduleActiveCompensation(
      delayMs = FOCUSED_EVENTS_COMPENSATION_MS,
    ) {
      clearTimeout(timer);
      timer = undefined;
      if (disposed) return;
      timer = setTimeout(() => {
        timer = undefined;
        if (!disposed) void poll();
      }, delayMs);
    }
    async function maybeAcknowledgeRead(
      currentSession: Session,
      hasMore: boolean,
    ): Promise<{ session: Session; updated: boolean }> {
      if (
        !markingRead &&
        currentSession.unread &&
        !hasMore &&
        !["running", "waiting"].includes(currentSession.status) &&
        document.visibilityState === "visible" &&
        document.hasFocus() &&
        isMainConversationVisible()
      ) {
        consumeViewedDeferredUnread(scope);
      }
      if (
        !markingRead &&
        !readReceiptsInFlight.current.has(scope) &&
        currentSession.unread &&
        !hasMore &&
        !["running", "waiting"].includes(currentSession.status) &&
        !hasActiveDeferredUnread(scope) &&
        document.visibilityState === "visible" &&
        document.hasFocus() &&
        isMainConversationVisible()
      ) {
        markingRead = true;
        const ackSnap = captureSessionReadSnapshot(hostId, sessionId);
        if (completedReadEpochs.current.get(scope) === ackSnap.unreadEpoch) {
          markingRead = false;
          return {
            session: resolveLatestSession(hostId, currentSession),
            updated: false,
          };
        }
        readReceiptsInFlight.current.add(scope);
        try {
          const { response: read, snapshot: usedSnap } =
            await requestReadReceiptWithRecovery(
              hostId,
              sessionId,
              ackSnap,
              () =>
                !disposed &&
                isSameReadAckConnection(
                  hostId,
                  sourceServer,
                  connectionVersion,
                  currentConnectionVersion,
                ) &&
                selection.current.hostId === hostId &&
                selectedSessionId.current === sessionId &&
                document.visibilityState === "visible" &&
                document.hasFocus() &&
                isMainConversationVisible() &&
                !hasActiveDeferredUnread(scope) &&
                isSettledReadAckSession(hostId, sessionId),
            );
          if (!disposed && read.kind === "session") {
            const adv = inspectSessionReadAdvance(hostId, sessionId, usedSnap);
            if (
              !read.session.unread &&
              !adv.anyAdvanced &&
              !hasActiveDeferredUnread(scope)
            ) {
              completedReadEpochs.current.set(scope, ackSnap.unreadEpoch);
              return { session: read.session, updated: true };
            }
            const latest = resolveLatestSession(hostId, read.session);
            if (
              !read.session.unread &&
              !adv.stateAdvanced &&
              !adv.eventsAdvanced &&
              !adv.unreadAdvanced &&
              !hasActiveDeferredUnread(scope) &&
              !["running", "waiting"].includes(latest.status)
            ) {
              return {
                session: latest.unread ? { ...latest, unread: false } : latest,
                updated: latest.unread,
              };
            }
            return { session: latest, updated: false };
          }
        } catch {
          // Retry ordinary acknowledgement errors; transport failures notify the host owner.
        } finally {
          markingRead = false;
          readReceiptsInFlight.current.delete(scope);
        }
      }
      return {
        session: resolveLatestSession(hostId, currentSession),
        updated: false,
      };
    }
    function recordKnownMeta(currentSession: Session, seq: number) {
      observeUnreadEpoch(scope, currentSession.unread);
      const prev = knownSessionMeta.current.get(scope);
      if (prev?.lastEventSeq !== undefined && seq > prev.lastEventSeq) {
        completedReadEpochs.current.delete(scope);
      }
      knownSessionMeta.current.set(scope, {
        lastEventSeq: Math.max(prev?.lastEventSeq ?? 0, seq),
        unreadSeq: prev?.unreadSeq,
        backgroundUnreadSeq: prev?.backgroundUnreadSeq,
        active: isSessionStatusActive(currentSession),
        unread: currentSession.unread,
      });
    }
    function isEventsSessionStale(
      frameSession: Session,
      frameMaxEventSeq: number,
      fromPush: boolean,
      readSnap?: SessionReadSnapshot,
    ): boolean {
      if (fromPush) {
        const curKnownSeq = Math.max(
          knownSessionMeta.current.get(scope)?.lastEventSeq ?? 0,
          cursor,
        );
        return (
          frameMaxEventSeq > 0 &&
          curKnownSeq > Math.max(cursor, frameMaxEventSeq)
        );
      }
      if (!readSnap) return false;
      const adv = inspectSessionReadAdvance(hostId, sessionId, readSnap);
      if (
        adv.baselineSettledDuringRead &&
        isSessionStatusActive(frameSession)
      ) {
        return true;
      }
      if (!adv.anyAdvanced) return false;
      return !(frameMaxEventSeq > adv.curLastEventSeq && !adv.localMutAdvanced);
    }
    async function applyEventsFrame(
      r: Extract<Response, { kind: "events" }>,
      epoch: number,
      fromPush: boolean,
      usePollSync: boolean,
      activeHello: Extract<Response, { kind: "hello" }> | undefined,
      readSnap?: SessionReadSnapshot,
    ) {
      if (!currentPredictionFrame(r)) return;
      const frameMaxEventSeq = r.events.at(-1)?.seq ?? 0;
      const staleSessionFrame = isEventsSessionStale(
        r.session,
        frameMaxEventSeq,
        fromPush,
        readSnap,
      );
      consumePrediction(
        staleSessionFrame
          ? { ...r, session: resolveLatestSession(hostId, r.session) }
          : r,
        epoch,
      );
      cursor = Math.max(cursor, frameMaxEventSeq || cursor);
      foregroundCursors.current.set(scope, cursor);
      lastSyncedConnectionVersions.current.set(scope, connectionVersion);
      if (r.session_rev && !staleSessionFrame) lastSessionRev = r.session_rev;
      if (!r.prediction_unchanged && !staleSessionFrame) {
        lastPredictionKey = r.composer_prediction
          ? `${r.composer_prediction.status}:${r.composer_prediction.source_request_id ?? ""}:${r.composer_prediction.generation_id ?? ""}`
          : undefined;
      }
      if (replaying) {
        replay = appendEvents(replay, r.events);
        if (!r.has_more) {
          activeEventsRef.current = { scope, events: replay };
          activeEarlierRef.current = {
            scope,
            hasEarlier: false,
            before: null,
          };
          historyCache.set(scope, replay);
          setEvents(replay);
          setHasEarlierHistory(false);
          replay = [];
          replaying = false;
          setHistoryReadyScope(scope);
        }
      } else if (r.events.length > 0) {
        const baseEvents =
          activeEventsRef.current.scope === scope
            ? activeEventsRef.current.events
            : (historyCache.get(scope) ?? []);
        const updated = appendEvents(baseEvents, r.events);
        const earlier =
          activeEarlierRef.current?.scope === scope
            ? activeEarlierRef.current
            : {
                hasEarlier: historyCache.hasEarlier(scope),
                before: historyCache.before(scope),
              };
        activeEventsRef.current = { scope, events: updated };
        activeEarlierRef.current = {
          scope,
          hasEarlier: earlier.hasEarlier,
          before: earlier.before,
        };
        historyCache.set(scope, updated, earlier.hasEarlier, earlier.before);
        const incoming = r.events;
        setEvents((previous) => {
          const current =
            previous.length === 0 || previous[0].session_id === sessionId
              ? previous
              : [];
          return appendEvents(current, incoming);
        });
      }
      if (fromPush && cursor >= pendingGraceSeq) {
        clearGraceTimer();
      }
      let nextSession: Session;
      if (staleSessionFrame) {
        if (fromPush) {
          scheduleGraceCompensation(FOCUSED_PUSH_GRACE_MS);
        }
        nextSession = resolveLatestSession(hostId, r.session);
        lastObservedSession = nextSession;
      } else {
        // Publish incoming state immediately before acknowledging read so
        // streaming output renders with zero extra round-trip latency and a slow
        // read acknowledgement never clobbers newer concurrent session updates.
        const prevKnown =
          r.events.length > 0
            ? (lastObservedSession ??
              findCurrentKnownSession(hostId, sessionId))
            : (findCurrentKnownSession(hostId, sessionId) ??
              lastObservedSession);
        observeForegroundUnreadTransition(hostId, prevKnown, r.session, {
          events: r.events,
        });
        lastObservedSession = r.session;
        recordKnownMeta(r.session, cursor);
        updateSession(hostId, r.session);
        const ack = await maybeAcknowledgeRead(r.session, r.has_more);
        if (disposed) return;
        nextSession = ack.session;
        lastObservedSession = nextSession;
        if (ack.updated) {
          recordKnownMeta(nextSession, cursor);
          updateSession(hostId, nextSession);
        }
      }
      consumeOpenSessionCheck(hostId, nextSession);
      const predictionPending =
        r.composer_prediction?.status === "pending" ||
        (r.prediction_unchanged === true &&
          (lastPredictionKey?.startsWith("pending:") ?? false));
      const sessionActive =
        nextSession.status === "running" ||
        nextSession.status === "waiting" ||
        !!nextSession.agent_session_busy ||
        predictionPending ||
        sending.current;
      lastObservedActive = sessionActive;
      if (useEventStream) {
        if (r.has_more) {
          if (fromPush) {
            scheduleGraceCompensation(FOCUSED_PUSH_GRACE_MS);
          } else {
            catchingUp = true;
            idlePolls = 0;
            clearTimeout(timer);
            timer = setTimeout(() => void poll(), 0);
          }
        } else {
          if (!fromPush) {
            catchingUp = false;
            queueFocusSession(hostId, sessionId, cursor);
          }
          if (sessionActive) {
            idlePolls = 0;
            scheduleActiveCompensation(FOCUSED_EVENTS_COMPENSATION_MS);
          } else {
            clearTimeout(timer);
            timer = undefined;
          }
        }
        return;
      }
      if (r.has_more) {
        idlePolls = 0;
        timer = setTimeout(() => void poll(), 0);
      } else if (sessionActive || r.events.length > 0) {
        idlePolls = 0;
        timer = setTimeout(
          () => void poll(),
          usePollSync && activeHello?.long_poll === true ? 80 : LIVE_POLL_MS,
        );
      } else {
        idlePolls += 1;
        if (usePollSync && idlePolls >= 2) {
          // Settled inactive foreground conversation: `SyncSessionStates` keeps
          // `active_session_id` alive and wakes `poll` via `SESSION_POLL_WAKE_EVENT`
          // whenever `last_event_seq` or `status` advances.
        } else {
          // Keep 650ms responsiveness right after turn settlement for async
          // title/prediction updates, then back off while completely idle.
          const hidden = document.visibilityState === "hidden";
          const delay =
            idlePolls <= 6 && !hidden
              ? LIVE_POLL_MS
              : Math.min(
                  LIVE_POLL_MS * 2 ** Math.min(Math.max(0, idlePolls - 6), 3),
                  hidden ? 10_000 : 5000,
                );
          timer = setTimeout(() => void poll(), delay);
        }
      }
    }
    const poll = async () => {
      if (inFlight || disposed) return;
      inFlight = true;
      deferredPushDirty = false;
      clearTimeout(timer);
      timer = undefined;
      try {
        // Capture before transport starts: Send may finish while this frame is in flight.
        const epoch = predictionEpoch.current;
        const livePredictionFrame = !initialWindow || before === null;
        const activeHello = hostHellos.current.get(hostId);
        const usePollSync =
          !initialWindow && activeHello?.incremental_sync === true;
        const readSnap = captureSessionReadSnapshot(hostId, sessionId);
        const r = await request(
          hostId,
          initialWindow
            ? {
                method: "history",
                session_id: sessionId,
                before,
              }
            : usePollSync
              ? {
                  method: "poll_sync",
                  session_id: sessionId,
                  after: cursor,
                  ...(lastSessionRev
                    ? { ack_session_rev: lastSessionRev }
                    : {}),
                  ...(lastPredictionKey
                    ? { ack_prediction_id: lastPredictionKey }
                    : {}),
                  ...(!useEventStream &&
                  !replaying &&
                  activeHello?.long_poll === true &&
                  idlePolls === 0 &&
                  document.visibilityState === "visible"
                    ? { wait_ms: 2500 }
                    : {}),
                }
              : {
                  method: "poll",
                  session_id: sessionId,
                  after: cursor,
                },
        );
        if (disposed) return;
        if (
          (r.kind === "history" || r.kind === "events") &&
          !currentPredictionFrame(r)
        )
          return;
        if (r.kind === "history") {
          const next = r.before;
          if (
            r.has_more &&
            (next === null || (before !== null && next >= before))
          )
            throw new Error("对话分页未前进，请重试");
          before = next ?? before;
          replay = appendEvents(r.events, replay);
          const replayMaxSeq = replay.at(-1)?.seq ?? 0;
          const staleHistorySession = isEventsSessionStale(
            r.session,
            replayMaxSeq,
            false,
            readSnap,
          );
          if (livePredictionFrame) {
            consumePrediction(
              staleHistorySession
                ? { ...r, session: resolveLatestSession(hostId, r.session) }
                : r,
              epoch,
            );
          } else {
            harvestPredictionSend(predictionSendScope, r.events, sessionId);
          }
          if (r.needs_earlier && r.has_more) {
            timer = setTimeout(() => void poll(), 0);
            return;
          }
          cursor = Math.max(cursor, replayMaxSeq);
          foregroundCursors.current.set(scope, cursor);
          lastSyncedConnectionVersions.current.set(scope, connectionVersion);
          if (!staleHistorySession) {
            if (r.composer_prediction) {
              lastPredictionKey = `${r.composer_prediction.status}:${r.composer_prediction.source_request_id ?? ""}:${r.composer_prediction.generation_id ?? ""}`;
            } else {
              lastPredictionKey = undefined;
            }
          }
          activeEventsRef.current = { scope, events: replay };
          activeEarlierRef.current = {
            scope,
            hasEarlier: r.has_more,
            before: r.before,
          };
          historyCache.set(scope, replay, r.has_more, r.before);
          setEvents(replay);
          setHasEarlierHistory(r.has_more);
          setHistoryReadyScope(scope);
          let nextSession: Session;
          if (staleHistorySession) {
            nextSession = resolveLatestSession(hostId, r.session);
            lastObservedSession = nextSession;
          } else {
            nextSession = r.session;
            lastObservedSession = nextSession;
            recordKnownMeta(nextSession, cursor);
            updateSession(hostId, nextSession);
            if (useEventStream) {
              const ack = await maybeAcknowledgeRead(nextSession, false);
              if (disposed) return;
              nextSession = ack.session;
              lastObservedSession = nextSession;
              if (ack.updated) {
                recordKnownMeta(nextSession, cursor);
                updateSession(hostId, nextSession);
              }
            }
          }
          consumeOpenSessionCheck(hostId, nextSession);
          replay = [];
          initialWindow = false;
          replaying = false;
          catchingUp = false;
          idlePolls = 0;
          if (useEventStream) {
            queueFocusSession(hostId, sessionId, cursor);
            const predictionPending =
              !staleHistorySession &&
              r.composer_prediction?.status === "pending";
            const sessionActive =
              nextSession.status === "running" ||
              nextSession.status === "waiting" ||
              !!nextSession.agent_session_busy ||
              predictionPending ||
              sending.current;
            lastObservedActive = sessionActive;
            if (sessionActive) {
              scheduleActiveCompensation(FOCUSED_EVENTS_COMPENSATION_MS);
            }
          } else {
            timer = setTimeout(() => void poll(), LIVE_POLL_MS);
          }
          return;
        }
        if (r.kind === "events") {
          await applyEventsFrame(
            r,
            epoch,
            false,
            usePollSync,
            activeHello,
            readSnap,
          );
        }
      } catch (e) {
        if (!disposed && !(e instanceof HostConnectionError)) {
          setError(message(e));
          timer = setTimeout(() => void poll(), 5000);
        }
      } finally {
        inFlight = false;
        const needsPushFollowUp =
          !replaying &&
          !catchingUp &&
          (deferredPushSeq > cursor || deferredPushDirty);
        if ((wakePending || needsPushFollowUp) && !disposed) {
          wakePending = false;
          deferredPushSeq = 0;
          deferredPushDirty = false;
          clearTimeout(timer);
          timer = undefined;
          idlePolls = 0;
          void poll();
        } else if (!catchingUp) {
          deferredPushSeq = 0;
          deferredPushDirty = false;
        }
      }
    };
    let wakePending = false;
    const wake = () => {
      if (disposed) return;
      if (useEventStream) {
        if (!replaying) {
          scheduleGraceCompensation(FOCUSED_PUSH_GRACE_MS);
        }
        return;
      }
      if (idlePolls === 0 && !inFlight) return;
      idlePolls = 0;
      clearTimeout(timer);
      timer = undefined;
      if (inFlight) {
        wakePending = true;
        return;
      }
      void poll();
    };
    if (useEventStream) {
      focusedStreamHandlers.current.set(scope, {
        onSessionEvents: (pushed) => {
          if (disposed || replaying) return;
          if (catchingUp || inFlight) {
            // Never let a newer live push advance `cursor` past an unfetched
            // catch-up gap; let sequential `poll()` drain all missing pages first.
            const pushedMaxSeq = pushed.events.at(-1)?.seq ?? 0;
            if (pushedMaxSeq > cursor) {
              deferredPushSeq = Math.max(deferredPushSeq, pushedMaxSeq);
            } else {
              deferredPushDirty = true;
            }
            if (!inFlight && timer === undefined) {
              void poll();
            }
            return;
          }
          void applyEventsFrame(
            {
              kind: "events",
              session: pushed.session,
              events: pushed.events,
              has_more: pushed.has_more,
              composer_prediction: pushed.composer_prediction,
            },
            predictionEpoch.current,
            true,
            true,
            hostHellos.current.get(hostId),
          );
        },
        onStateHint: (remoteSeq, remoteActive) => {
          if (disposed || replaying) return;
          if (remoteSeq > cursor) {
            if (catchingUp || inFlight) {
              deferredPushSeq = Math.max(deferredPushSeq, remoteSeq);
              return;
            }
            pendingGraceSeq = Math.max(pendingGraceSeq, remoteSeq);
            scheduleGraceCompensation(FOCUSED_PUSH_GRACE_MS);
          } else if (remoteActive && !catchingUp && timer === undefined) {
            scheduleActiveCompensation(FOCUSED_EVENTS_COMPENSATION_MS);
          }
        },
        onResyncRequired: () => {
          if (disposed) return;
          clearGraceTimer();
          catchingUp = true;
          if (inFlight) {
            wakePending = true;
          } else {
            void poll();
          }
        },
      });
    }
    const onVisibilityChange = () => {
      if (document.visibilityState !== "visible") return;
      if (useEventStream) {
        if (!replaying && (lastObservedActive || lastObservedSession?.unread)) {
          void poll();
        }
      } else if (idlePolls > 6) {
        wake();
      }
    };
    const onWindowFocus = () => {
      if (!useEventStream || disposed || replaying || catchingUp) return;
      if ((knownSessionMeta.current.get(scope)?.lastEventSeq ?? 0) > cursor) {
        void poll();
        return;
      }
      const baseSession =
        lastObservedSession ?? findCurrentKnownSession(hostId, sessionId);
      const candidate = baseSession
        ? resolveLatestSession(hostId, baseSession)
        : undefined;
      consumeViewedDeferredUnread(scope);
      if (
        candidate?.unread &&
        !isSessionStatusActive(candidate) &&
        candidate.side_chat_status !== "running" &&
        candidate.side_chat_status !== "waiting" &&
        !sending.current
      ) {
        void maybeAcknowledgeRead(candidate, false).then((ack) => {
          if (!disposed && ack.updated) {
            lastObservedSession = ack.session;
            recordKnownMeta(ack.session, cursor);
            updateSession(hostId, ack.session);
          }
        });
      }
    };
    const onOnline = () => {
      if (useEventStream && !disposed && !replaying) {
        void poll();
      }
    };
    const onSessionActivity = (event: globalThis.Event) => {
      const detail = (
        event as CustomEvent<{ hostId?: string; sessionId?: string }>
      ).detail;
      if (detail?.hostId === hostId && detail?.sessionId === sessionId) {
        wake();
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    window.addEventListener(SESSION_POLL_WAKE_EVENT, onSessionActivity);
    if (useEventStream) {
      window.addEventListener("focus", onWindowFocus);
      window.addEventListener("online", onOnline);
    }
    const meta = knownSessionMeta.current.get(scope);
    const reconnected =
      lastSyncedConnectionVersions.current.get(scope) !== connectionVersion;
    const canSkipInitialContentRpc =
      useEventStream &&
      cached !== undefined &&
      !reconnected &&
      meta !== undefined &&
      meta.lastEventSeq !== undefined &&
      cursor >= meta.lastEventSeq &&
      !meta.active &&
      !meta.unread &&
      !sending.current;
    if (canSkipInitialContentRpc) {
      queueFocusSession(hostId, sessionId, cursor);
    } else {
      catchingUp = true;
      void poll();
    }
    return () => {
      disposed = true;
      focusedStreamHandlers.current.delete(scope);
      foregroundCursors.current.delete(scope);
      clearTimeout(timer);
      clearGraceTimer();
      document.removeEventListener("visibilitychange", onVisibilityChange);
      window.removeEventListener(SESSION_POLL_WAKE_EVENT, onSessionActivity);
      if (useEventStream) {
        window.removeEventListener("focus", onWindowFocus);
        window.removeEventListener("online", onOnline);
        queueFocusSession(hostId, null, null);
      }
    };
  }, [
    sessionId,
    projectId,
    hostId,
    connected,
    hostConnectionVersions[hostId],
    fenceRestoreTick,
  ]);
  useEffect(() => {
    if (!native || !sessionId) return;
    const targetHost = hostId,
      targetId = sessionId;
    const key = agentSessionKey(targetHost, targetId);
    if (
      !connected ||
      lostHosts.current.has(targetHost) ||
      !session ||
      session.archived ||
      session.agent_close_pending
    ) {
      if (
        !connected ||
        lostHosts.current.has(targetHost) ||
        session?.archived ||
        session?.agent_close_pending
      ) {
        clearAgentSessionTransition(key, true);
      }
      return;
    }
    const closeVersion = closedVersions.current.get(key) ?? 0;
    const restoreVersion = restoreVersions[targetHost] ?? 0;
    const connectionVersion = hostConnectionVersions[targetHost] ?? 0;
    if (currentHostConnectionVersions.current[targetHost] !== connectionVersion)
      return;
    const evidenceVersion = JSON.stringify([restoreVersion, connectionVersion]);
    const perTurn = session.agent === "cursor";
    const evidence = perTurn ? preparedEvidence : openedEvidence;
    if (
      (perTurn || session.agent_session_open === true) &&
      evidence.current.get(key) === evidenceVersion
    ) {
      clearAgentSessionTransition(key);
      return;
    }
    const needsRestore =
      evidence.current.has(key) &&
      evidence.current.get(key) !== evidenceVersion;
    const phase: "opening" | "restoring" = evidence.current.has(key)
      ? "restoring"
      : "opening";
    if (session.agent_session_open !== true || needsRestore) {
      setAgentSessionTransitions((old) =>
        old[key]?.phase === phase && !old[key]?.error
          ? old
          : {
              ...old,
              [key]: { phase },
            },
      );
    }
    const expectedAgent = session.agent;
    const token = JSON.stringify([
      evidenceVersion,
      closeVersion,
      expectedAgent,
    ]);
    const fenced = () =>
      unmounted.current ||
      !liveHosts.current.has(targetHost) ||
      lostHosts.current.has(targetHost) ||
      (currentRestoreVersions.current[targetHost] ?? 0) !== restoreVersion ||
      currentHostConnectionVersions.current[targetHost] !== connectionVersion ||
      (closedVersions.current.get(key) ?? 0) !== closeVersion;
    const isStillSelected = () =>
      !unmounted.current &&
      selection.current.hostId === targetHost &&
      selectedSessionId.current === targetId;

    const existing = inFlightAgentOpens.current.get(key);
    if (!existing || existing.token !== token) {
      const promise = request(targetHost, {
        method: "open_agent_session",
        session_id: targetId,
      })
        .then(async (acknowledgement) => {
          if (fenced()) return;
          if (acknowledgement.kind !== "ok")
            throw new Error(
              acknowledgement.kind === "error"
                ? acknowledgement.message
                : "Agent 会话准备失败，请重试",
            );
          const pollSnap = captureSessionReadSnapshot(targetHost, targetId);
          const result = await request(targetHost, {
            method: "poll",
            session_id: targetId,
            after: Number.MAX_SAFE_INTEGER,
          });
          if (fenced()) return;
          if (
            result.kind !== "events" ||
            result.session.id !== targetId ||
            result.session.agent !== expectedAgent ||
            result.session.archived ||
            result.session.agent_close_pending ||
            (result.session.agent_session_open !== true &&
              !(perTurn && result.session.agent_session_open === false))
          )
            throw new Error(
              result.kind === "events" &&
                result.session.agent_session_open === undefined
                ? "当前 Server 未提供会话状态，请更新 Server"
                : "Agent 会话尚未打开，请重试",
            );
          evidence.current.set(key, evidenceVersion);
          const adv = inspectSessionReadAdvance(targetHost, targetId, pollSnap);
          const staleAgainstBaseline =
            adv.baselineSettledDuringRead &&
            isSessionStatusActive(result.session);
          if (!adv.anyAdvanced && !staleAgainstBaseline) {
            updateSession(targetHost, result.session);
          } else if (!adv.runtimeAdvanced) {
            const latest = resolveLatestSession(targetHost, result.session);
            if (!latest.archived && !latest.agent_close_pending) {
              const patched: Session = {
                ...latest,
                agent_session_open: result.session.agent_session_open,
                ...(latest.native_id === null &&
                result.session.native_id !== null
                  ? { native_id: result.session.native_id }
                  : {}),
              };
              if (!sameSession(latest, patched)) {
                updateSession(targetHost, patched);
              }
            }
          }
          clearAgentSessionTransition(key);
        })
        .catch((e) => {
          if (fenced()) return;
          if (isStillSelected()) {
            setAgentSessionTransitions((old) => ({
              ...old,
              [key]: { phase: "error", error: message(e) },
            }));
          } else {
            clearAgentSessionTransition(key, true);
          }
        })
        .finally(() => {
          if (inFlightAgentOpens.current.get(key)?.promise === promise) {
            inFlightAgentOpens.current.delete(key);
          }
        });
      inFlightAgentOpens.current.set(key, { token, promise });
    }

    return () => {
      const replacingSameSelection =
        isStillSelected() &&
        liveHosts.current.has(targetHost) &&
        !lostHosts.current.has(targetHost) &&
        (closedVersions.current.get(key) ?? 0) === closeVersion;
      if (!replacingSameSelection) {
        clearAgentSessionTransition(key, true);
      }
    };
  }, [
    hostId,
    sessionId,
    connected,
    session?.id,
    session?.agent,
    session?.archived,
    session?.agent_close_pending,
    openCheckTick,
    fenceRestoreTick,
    restoreVersions[hostId],
    hostConnectionVersions[hostId],
  ]);
  function updateSession(targetHostId: string, value: Session) {
    const key = JSON.stringify([targetHostId, value.id]);
    observeUnreadEpoch(key, value.unread);
    localMutationSeq.current += 1;
    appliedSessionOrder.current += 1;
    localSessionMutations.current.set(key, {
      gen: localMutationSeq.current,
      order: appliedSessionOrder.current,
      session: value,
    });
    const existingMeta = knownSessionMeta.current.get(key);
    if (existingMeta) {
      knownSessionMeta.current.set(key, {
        ...existingMeta,
        active: isSessionStatusActive(value),
        unread: value.unread,
      });
    }
    setPinCache((old) => {
      const prevList = old[targetHostId] ?? [];
      const shouldInclude = value.pinned_at !== null && !value.archived;
      const existing = prevList.find((s) => s.id === value.id);
      if (!shouldInclude && !existing) return old;
      if (shouldInclude && existing && sameSession(existing, value)) return old;
      const nextList = [
        ...prevList.filter((s) => s.id !== value.id),
        ...(shouldInclude ? [value] : []),
      ];
      return sameSessionList(prevList, nextList)
        ? old
        : { ...old, [targetHostId]: nextList };
    });
    if (
      selection.current.hostId === targetHostId &&
      selection.current.projectId === value.project_id
    )
      setSessions((old) => replaceSessionIfChanged(old, value));
  }
  function notifySideChatStatus(
    targetHostId: string,
    targetProjectId: string,
    parentId: string,
    sideStatus: Session["status"],
    sideId?: string,
  ) {
    if (sideId) {
      const childKey = JSON.stringify([targetHostId, sideId]);
      const prevChild = knownSideChats.current.get(childKey);
      const sideActive = sideStatus === "running" || sideStatus === "waiting";
      const wasActive =
        prevChild?.status === "running" || prevChild?.status === "waiting";
      knownSideChats.current.set(childKey, {
        parentId,
        status: sideStatus,
        unread: sideActive ? false : (prevChild?.unread ?? true),
        unreadSeq: prevChild?.unreadSeq,
        dismissed:
          sideActive || (wasActive && !sideActive)
            ? false
            : (prevChild?.dismissed ?? false),
      });
    }
    if (sideStatus === "running" || sideStatus === "waiting") {
      const applyOptimistic = (s: Session): Session =>
        s.id === parentId
          ? {
              ...s,
              side_chat_status:
                sideStatus === "running" || s.side_chat_status === "running"
                  ? "running"
                  : "waiting",
            }
          : s;
      setPinCache((old) =>
        old[targetHostId]
          ? { ...old, [targetHostId]: old[targetHostId].map(applyOptimistic) }
          : old,
      );
      if (
        selection.current.hostId === targetHostId &&
        selection.current.projectId === targetProjectId
      ) {
        setSessions((old) => old.map(applyOptimistic));
      }
      if (sideStatus === "running") return;
    }
    const connectionVersion = connectionVersions.current.get(targetHostId);
    const server = hostHellos.current.get(targetHostId)?.server_id;
    const readSnap = captureSessionReadSnapshot(targetHostId, parentId);
    void request(targetHostId, {
      method: "session",
      session_id: parentId,
    })
      .then((result) => {
        if (
          result.kind !== "session" ||
          !liveHosts.current.has(targetHostId) ||
          connectionVersions.current.get(targetHostId) !== connectionVersion ||
          currentHostConnectionVersions.current[targetHostId] !==
            connectionVersion ||
          hostHellos.current.get(targetHostId)?.server_id !== server
        )
          return;
        const adv = inspectSessionReadAdvance(targetHostId, parentId, readSnap);
        const staleAgainstBaseline =
          adv.baselineSettledDuringRead &&
          isSessionStatusActive(result.session);
        const prevSession = findCurrentKnownSession(targetHostId, parentId);
        const parentKey = JSON.stringify([targetHostId, parentId]);
        const settledSideIds = sideId ? [sideId] : undefined;
        if (!adv.anyAdvanced && !staleAgainstBaseline) {
          observeForegroundUnreadTransition(
            targetHostId,
            prevSession,
            result.session,
            { sideChatSettled: true, settledSideIds },
          );
          updateSession(targetHostId, result.session);
          if (
            selection.current.hostId === targetHostId &&
            selectedSessionId.current === parentId &&
            result.session.unread &&
            !hasActiveDeferredUnread(parentKey)
          ) {
            wakeSessionPoll(targetHostId, parentId);
          }
        } else if (!adv.stateAdvanced) {
          const latest = resolveLatestSession(targetHostId, result.session);
          const propagateUnread =
            !adv.localMutAdvanced &&
            !adv.eventsAdvanced &&
            !latest.unread &&
            result.session.unread;
          if (
            latest.side_chat_status !== result.session.side_chat_status ||
            propagateUnread
          ) {
            const merged = {
              ...latest,
              side_chat_status: result.session.side_chat_status,
              ...(propagateUnread ? { unread: true } : {}),
            };
            observeForegroundUnreadTransition(
              targetHostId,
              prevSession,
              merged,
              { sideChatSettled: true, settledSideIds },
            );
            updateSession(targetHostId, merged);
            if (
              propagateUnread &&
              selection.current.hostId === targetHostId &&
              selectedSessionId.current === parentId &&
              !hasActiveDeferredUnread(parentKey)
            ) {
              wakeSessionPoll(targetHostId, parentId);
            }
          }
        }
      })
      .catch(() => {
        /* Periodic session polling reconciles transient errors. */
      });
  }
  async function sessionAction(
    targetHostId: string,
    action: Request,
    options?: { visibilityGuardedRead?: boolean },
  ) {
    const readSnap =
      action.method === "mark_session_unread" && !action.unread
        ? captureSessionReadSnapshot(targetHostId, action.session_id)
        : undefined;
    const readConnection = readSnap
      ? {
          serverId: hostHellos.current.get(targetHostId)?.server_id,
          version: connectionVersions.current.get(targetHostId),
          currentVersion: currentHostConnectionVersions.current[targetHostId],
        }
      : undefined;
    let result: Response;
    if (action.method === "mark_session_unread" && !action.unread && readSnap) {
      const recovered = await requestReadReceiptWithRecovery(
        targetHostId,
        action.session_id,
        readSnap,
        () => {
          if (!liveHosts.current.has(targetHostId)) return false;
          if (options?.visibilityGuardedRead !== true) return true;
          const key = JSON.stringify([targetHostId, action.session_id]);
          return (
            isSameReadAckConnection(
              targetHostId,
              readConnection?.serverId,
              readConnection?.version,
              readConnection?.currentVersion,
            ) &&
            selection.current.hostId === targetHostId &&
            selectedSessionId.current === action.session_id &&
            document.visibilityState === "visible" &&
            document.hasFocus() &&
            isMainConversationVisible() &&
            !hasActiveDeferredUnread(key) &&
            isSettledReadAckSession(targetHostId, action.session_id)
          );
        },
      );
      result = recovered.response;
    } else {
      result = await request(targetHostId, action);
    }
    let response = result;
    if (
      (action.method === "close_agent_session" &&
        (result.kind === "ok" || result.kind === "side_chat_closed")) ||
      (action.method === "archive_session" &&
        action.archived &&
        result.kind === "session" &&
        result.session.archived) ||
      (action.method === "confirm_agent_closed" &&
        result.kind === "session" &&
        result.session.agent_session_open === false)
    ) {
      clearSubagentSessionCache(targetHostId, action.session_id);
    }
    if (
      (action.method === "close_agent_session" &&
        (result.kind === "ok" || result.kind === "side_chat_closed")) ||
      (action.method === "archive_session" &&
        action.archived &&
        result.kind === "session" &&
        result.session.archived &&
        result.session.agent_session_open === false)
    ) {
      const key = JSON.stringify([targetHostId, action.session_id]);
      openSessionChecks.current.delete(key);
      inFlightAgentOpens.current.delete(key);
      openedEvidence.current.delete(key);
      preparedEvidence.current.delete(key);
      setAgentSessionTransitions((old) => {
        const next = { ...old };
        delete next[key];
        return next;
      });
      setSessions((old) =>
        selection.current.hostId === targetHostId
          ? old.map((s) =>
              s.id === action.session_id
                ? { ...s, agent_session_open: false, agent_session_busy: false }
                : s,
            )
          : old,
      );
      setPinCache((old) => ({
        ...old,
        [targetHostId]: (old[targetHostId] ?? []).map((s) =>
          s.id === action.session_id
            ? { ...s, agent_session_open: false, agent_session_busy: false }
            : s,
        ),
      }));
      closedVersions.current.set(
        key,
        (closedVersions.current.get(key) ?? 0) + 1,
      );
      if (
        selection.current.hostId === targetHostId &&
        selectedSessionId.current === action.session_id
      ) {
        draft.current = true;
        setDraftWorkspaceId(crypto.randomUUID());
        resetConversationView();
        activeEventsRef.current = { scope: "", events: [] };
        activeEarlierRef.current = null;
        setSessionId("");
        setEvents([]);
      }
    }
    let nextSession: Session | undefined;
    let preserveUnread = false;
    let keepUnreadReminder = false;
    if (action.method === "mark_session_unread") {
      const unreadKey = JSON.stringify([targetHostId, action.session_id]);
      if (action.unread) {
        observeUnreadEpoch(unreadKey, true, true);
        ensureDeferredUnread(unreadKey).manual = true;
      } else {
        const adv = readSnap
          ? inspectSessionReadAdvance(targetHostId, action.session_id, readSnap)
          : undefined;
        const latest =
          result.kind === "session"
            ? resolveLatestSession(targetHostId, result.session)
            : undefined;
        const mainTurnSettled =
          latest !== undefined &&
          readSnap?.status !== undefined &&
          (readSnap.status === "running" || readSnap.status === "waiting") &&
          latest.status !== "running" &&
          latest.status !== "waiting";
        const sideTurnSettled =
          latest !== undefined &&
          (readSnap?.sideChatStatus === "running" ||
            readSnap?.sideChatStatus === "waiting") &&
          latest.side_chat_status !== "running" &&
          latest.side_chat_status !== "waiting";
        preserveUnread =
          (result.kind === "session" && result.session.unread) ||
          (adv !== undefined &&
            (adv.eventsAdvanced ||
              adv.unreadAdvanced ||
              (adv.stateAdvanced && (mainTurnSettled || sideTurnSettled))));
        keepUnreadReminder =
          options?.visibilityGuardedRead === true &&
          hasActiveDeferredUnread(unreadKey);
        preserveUnread = preserveUnread || keepUnreadReminder;
        if (!preserveUnread) {
          observeUnreadEpoch(unreadKey, false);
          deferredUnreadReasons.current.delete(unreadKey);
        }
      }
    }
    if (result.kind === "session") {
      const latest = resolveLatestSession(targetHostId, result.session);
      if (action.method === "pin_session") {
        // A metadata RPC response is a snapshot from before its round trip.
        // Apply only the mutated field so it cannot roll back a newer turn.
        nextSession = { ...latest, pinned_at: result.session.pinned_at };
      } else if (action.method === "rename_session") {
        nextSession = {
          ...latest,
          title: result.session.title,
          custom_title: result.session.custom_title,
        };
      } else if (action.method === "mark_session_unread") {
        if (action.unread) {
          nextSession = { ...latest, unread: true };
        } else if (preserveUnread) {
          nextSession =
            result.session.unread || keepUnreadReminder
              ? { ...latest, unread: true }
              : latest;
        } else {
          nextSession = { ...latest, unread: false };
        }
      } else {
        nextSession = result.session;
      }
      updateSession(targetHostId, nextSession);
      response = { ...result, session: nextSession };
    } else if (result.kind !== "ok" && result.kind !== "side_chat_closed") {
      throw new Error("会话操作失败");
    }
    if (
      "session_id" in action &&
      typeof action.session_id === "string" &&
      action.method !== "close_agent_session" &&
      action.method !== "mark_session_unread" &&
      !(action.method === "archive_session" && action.archived)
    ) {
      wakeSessionPoll(targetHostId, action.session_id);
    }
    return response;
  }
  useEffect(() => {
    const key = JSON.stringify([hostId, sessionId]);
    if (!readCatchUpPending.current.has(key)) return;
    if (isReadCatchUpReady(captureSessionReadSnapshot(hostId, sessionId))) {
      setReadCatchUpTick((tick) => tick + 1);
    }
  }, [events, hostId, sessionId]);
  useEffect(() => {
    const key = JSON.stringify([hostId, sessionId]);
    const selectionChanged = lastReadEffectSelection.current !== key;
    lastReadEffectSelection.current = key;
    if (!sessionId || !connected || !session?.unread) return;
    if (session.status === "running" || session.status === "waiting") return;
    if (document.visibilityState !== "visible" || !document.hasFocus()) return;
    const mainVisible = isMainConversationVisible();
    const visibleSide = activeVisibleSideChatId();
    const backgroundVisible = isWorkspacePaneOpenForKind("subagents");
    if (!mainVisible && visibleSide === null && !backgroundVisible) return;
    const consumed = consumeViewedDeferredUnread(key);
    if (hasActiveDeferredUnread(key)) return;
    const catchUpPending = readCatchUpPending.current.has(key);
    const ackSnap = captureSessionReadSnapshot(hostId, sessionId);
    const catchUpReady = catchUpPending && isReadCatchUpReady(ackSnap);
    if (catchUpPending && !catchUpReady) return;
    if (
      mainVisible &&
      selectionChanged &&
      !catchUpPending &&
      ackSnap.knownLastEventSeq > ackSnap.lastEventSeq
    ) {
      readCatchUpPending.current.set(key, true);
      return;
    }
    if (!consumed && !selectionChanged && !catchUpReady) return;
    if (completedReadEpochs.current.get(key) === ackSnap.unreadEpoch) {
      readCatchUpPending.current.delete(key);
      return;
    }
    if (readReceiptsInFlight.current.has(key)) return;
    if (catchUpReady) readCatchUpPending.current.delete(key);
    readReceiptsInFlight.current.add(key);
    let cancelled = false;
    const expectedServer = hostHellos.current.get(hostId)?.server_id;
    const connVer = connectionVersions.current.get(hostId);
    const currentConnVer = currentHostConnectionVersions.current[hostId];
    const stillViewing = (ignoreEffectCancellation = false) => {
      if (cancelled && !ignoreEffectCancellation) return false;
      if (
        !isSameReadAckConnection(
          hostId,
          expectedServer,
          connVer,
          currentConnVer,
        )
      ) {
        return false;
      }
      if (
        selection.current.hostId !== hostId ||
        selectedSessionId.current !== sessionId
      ) {
        return false;
      }
      if (hasActiveDeferredUnread(key)) return false;
      if (document.visibilityState !== "visible" || !document.hasFocus()) {
        return false;
      }
      if (!isSettledReadAckSession(hostId, sessionId)) return false;
      if (mainVisible) return isMainConversationVisible();
      if (visibleSide !== null) {
        return activeVisibleSideChatId() === visibleSide;
      }
      return isWorkspacePaneOpenForKind("subagents");
    };
    void requestReadReceiptWithRecovery(
      hostId,
      sessionId,
      ackSnap,
      stillViewing,
    )
      .then(({ response: read, snapshot: usedSnap }) => {
        if (!stillViewing(true) || read.kind !== "session") {
          return;
        }
        const adv = inspectSessionReadAdvance(hostId, sessionId, usedSnap);
        const currentSnap = captureSessionReadSnapshot(hostId, sessionId);
        const rejectedNeedsEventCatchUp =
          read.session.unread &&
          (currentSnap.knownLastEventSeq > currentSnap.lastEventSeq ||
            currentSnap.lastEventSeq > usedSnap.lastEventSeq);
        if (adv.eventsAdvanced || rejectedNeedsEventCatchUp) {
          readCatchUpPending.current.set(key, true);
        } else {
          readCatchUpPending.current.delete(key);
        }
        if (
          !read.session.unread &&
          !adv.anyAdvanced &&
          !hasActiveDeferredUnread(key)
        ) {
          completedReadEpochs.current.set(key, ackSnap.unreadEpoch);
          updateSession(hostId, read.session);
          return;
        }
        const latest = resolveLatestSession(hostId, read.session);
        if (
          !read.session.unread &&
          !adv.stateAdvanced &&
          !adv.eventsAdvanced &&
          !adv.unreadAdvanced &&
          !hasActiveDeferredUnread(key) &&
          !["running", "waiting"].includes(latest.status) &&
          latest.unread
        ) {
          updateSession(hostId, { ...latest, unread: false });
        }
      })
      .catch(() => {
        /* Transient read acknowledgement errors reconcile on subsequent focus or navigation. */
      })
      .finally(() => {
        readReceiptsInFlight.current.delete(key);
        if (
          readCatchUpPending.current.has(key) &&
          isReadCatchUpReady(captureSessionReadSnapshot(hostId, sessionId))
        ) {
          setReadCatchUpTick((tick) => tick + 1);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [
    hostId,
    sessionId,
    connected,
    session?.unread,
    session?.status,
    session?.agent_session_busy,
    session?.side_chat_status,
    workspace.visible,
    workspace.current,
    workspace.expanded,
    workspace.conversationActive,
    workspace.tabs,
    modal,
    standaloneSideChat,
    deferredUnreadTick,
    readCatchUpTick,
  ]);
  function openSession(
    target: HostedSession,
    options?: { preserveWorkspaceFocus?: boolean },
  ) {
    if (modal === "skills") setModal(null);
    setStandaloneSideChat(null);
    const targetWorkspaceKey = workspaceKey(target.id);
    if (!options?.preserveWorkspaceFocus) {
      clearSideChatFocusRequests(targetWorkspaceKey);
      const savedWorkspace = readWorkspace(targetWorkspaceKey);
      if (savedWorkspace.expanded && !savedWorkspace.conversationActive) {
        updateWorkspace(targetWorkspaceKey, { conversationActive: true });
      }
      setConversationFocusRequest((v) => v + 1);
    }
    const current = selection.current;
    const currentSessionId = selectedSessionId.current;
    const targetKey = JSON.stringify([target.hostId, target.id]);
    const revealMain =
      !options?.preserveWorkspaceFocus &&
      (modal === null || modal === "skills") &&
      !passwordPromptRef.current;
    if (revealMain) {
      // Opening the main conversation consumes only the manual/hidden-main
      // reason. Unseen side chats and background panes keep their reminders.
      const deferred = deferredUnreadReasons.current.get(targetKey);
      if (deferred) {
        deferred.mainHidden = false;
        deferred.manual = false;
        pruneEmptyDeferredUnread(targetKey);
      }
    }
    reconcileKnownSideUnreadReasons(target.hostId, target.id);
    if (target.hostId === current.hostId && target.id === currentSessionId) {
      if (document.visibilityState === "visible" && document.hasFocus()) {
        consumeViewedDeferredUnread(targetKey);
      }
      const latest =
        findCurrentKnownSession(target.hostId, target.id) ?? target;
      const latestUnread = target.unread || latest.unread;
      if (
        latestUnread &&
        connected &&
        document.visibilityState === "visible" &&
        document.hasFocus() &&
        (revealMain || isMainConversationVisible()) &&
        !["running", "waiting"].includes(latest.status) &&
        !hasActiveDeferredUnread(targetKey)
      ) {
        void sessionAction(
          target.hostId,
          {
            method: "mark_session_unread",
            session_id: target.id,
            unread: false,
          },
          { visibilityGuardedRead: true },
        ).catch((e) => setError(message(e)));
      }
      return;
    }
    selectProject(target.hostId, target.project_id);
    if (draft.current) {
      if (workspaceId.startsWith("draft:") && workspace.tabs.length === 0)
        removeWorkspace(workspaceId);
      setDraftWorkspaceId(crypto.randomUUID());
    }
    draft.current = false;
    if (target.id !== currentSessionId) resetConversationView();
    pendingSession.current = {
      hostId: target.hostId,
      projectId: target.project_id,
      id: target.id,
    };
    const targetHostWm = hostSyncWatermarks.current.get(target.hostId);
    const targetSessionWm = sessionSyncWatermarks.current.get(targetKey);
    const seededTarget =
      targetHostWm &&
      targetSessionWm &&
      (targetSessionWm.stateSeq > targetHostWm.resetStateSeq ||
        targetSessionWm.runtimeSeq > targetHostWm.resetRuntimeSeq)
        ? resolveLatestSession(target.hostId, target)
        : target;
    if (
      target.hostId === current.hostId &&
      target.project_id === current.projectId
    ) {
      pendingSession.current = null;
      setSessions((old) =>
        old.some((s) => s.id === target.id) ? old : [seededTarget, ...old],
      );
    } else setSessions([seededTarget]);
    selectedSessionId.current = target.id;
    const scope = JSON.stringify([target.hostId, target.id]);
    openSessionChecks.current.add(scope);
    const cached = historyCache.get(scope);
    const cachedHasEarlier = historyCache.hasEarlier(scope);
    const cachedBefore = historyCache.before(scope);
    activeEventsRef.current = { scope, events: cached ?? [] };
    activeEarlierRef.current = cached
      ? { scope, hasEarlier: cachedHasEarlier, before: cachedBefore }
      : null;
    setHasEarlierHistory(cachedHasEarlier);
    setEarlierHistoryLoading(false);
    setHistoryReadyScope(cached ? scope : null);
    setEvents(cached ?? []);
    setSessionId(target.id);
  }
  async function openSideChatSession(
    targetHostId: string,
    sideId: string,
  ): Promise<void> {
    const revision = navigationRevision.current;
    const target = await resolveSideChatNavigation(targetHostId, sideId);
    if (
      !(catalogRef.current[targetHostId] ?? []).some(
        (item) => item.id === target.side.project_id,
      )
    ) {
      const projectsResponse = await request(targetHostId, {
        method: "projects",
      });
      if (projectsResponse.kind === "projects")
        updateProjects(targetHostId, projectsResponse.projects);
    }
    if (navigationRevision.current !== revision) return;
    if (modal) setModal(null);
    requestSideWriteConfirmation(targetHostId, sideId);
    if (target.kind === "standalone") {
      setStandaloneSideChat({
        hostId: targetHostId,
        sideId,
        initialSession: target.side,
      });
      return;
    }
    setStandaloneSideChat(null);
    openSideChatTab(
      workspaceKey(target.parent.id),
      sideId,
      false,
      settledSideChatTitle(target.side),
    );
    openSession(
      { ...target.parent, hostId: targetHostId },
      { preserveWorkspaceFocus: true },
    );
  }
  async function loadEarlierHistory(minTurns = 1): Promise<void> {
    const targetHost = hostId,
      targetSession = sessionId;
    const scope = JSON.stringify([targetHost, targetSession]);
    const activeMeta =
      activeEarlierRef.current?.scope === scope
        ? activeEarlierRef.current
        : null;
    const seedEvents =
      activeEventsRef.current.scope === scope
        ? activeEventsRef.current.events
        : historyCache.get(scope);
    const hasEarlier = activeMeta
      ? activeMeta.hasEarlier
      : historyCache.hasEarlier(scope);
    const initialBefore = activeMeta
      ? activeMeta.before
      : historyCache.before(scope);
    const server = hostHellos.current.get(targetHost)?.server_id;
    const connectionVersion = connectionVersions.current.get(targetHost);
    const sendScope = JSON.stringify([
      targetHost,
      projectId,
      targetSession,
      server,
    ]);
    if (
      !seedEvents ||
      !initialBefore ||
      !hasEarlier ||
      earlierLoads.current.has(scope)
    )
      return;
    earlierLoads.current.add(scope);
    setEarlierHistoryLoading(true);
    let fetchedEarlier: Event[] = [];
    let hasMore = true;
    let reads = 0;
    let fenced = false;
    try {
      let currentBefore: number | null = initialBefore;
      let addedTurns = 0;
      const maxReads = minTurns > 1 ? Math.min(12, minTurns * 3) : 1;
      let working = seedEvents;
      while (
        hasMore &&
        currentBefore !== null &&
        (reads === 0 || addedTurns < minTurns) &&
        reads < maxReads
      ) {
        const r = await request(targetHost, {
          method: "history",
          session_id: targetSession,
          before: currentBefore,
        });
        if (
          hostHellos.current.get(targetHost)?.server_id !== server ||
          connectionVersions.current.get(targetHost) !== connectionVersion ||
          currentHostConnectionVersions.current[targetHost] !==
            connectionVersion
        ) {
          fenced = true;
          return;
        }
        if (r.kind !== "history") throw new Error("无法读取之前的对话记录");
        if (
          r.has_more &&
          (!r.events.length || r.before === null || r.before >= currentBefore)
        )
          throw new Error("对话分页未前进，请重试");
        reads++;
        // Valid facts belong to the captured durable scope even after navigation.
        // Only the transcript publication below depends on the selected page.
        if (
          r.session.id === targetSession &&
          r.session.project_id === projectId
        )
          harvestPredictionSend(sendScope, r.events, targetSession);
        addedTurns += r.events.filter(
          (event) => event.event.kind === "user",
        ).length;
        fetchedEarlier = appendEvents(r.events, fetchedEarlier);
        const latestBase =
          activeEventsRef.current.scope === scope
            ? activeEventsRef.current.events
            : (historyCache.get(scope) ?? working);
        working = appendEvents(r.events, latestBase);
        hasMore = r.has_more;
        currentBefore = r.before;
        historyCache.set(scope, working, hasMore, currentBefore);
        if (
          selection.current.hostId === targetHost &&
          selectedSessionId.current === targetSession
        ) {
          activeEventsRef.current = { scope, events: working };
          activeEarlierRef.current = {
            scope,
            hasEarlier: hasMore,
            before: currentBefore,
          };
        }
      }
    } catch (e) {
      if (
        selection.current.hostId === targetHost &&
        selectedSessionId.current === targetSession &&
        !(e instanceof HostConnectionError)
      )
        setError(message(e));
    } finally {
      earlierLoads.current.delete(scope);
      if (
        !fenced &&
        reads > 0 &&
        hostHellos.current.get(targetHost)?.server_id === server &&
        connectionVersions.current.get(targetHost) === connectionVersion &&
        currentHostConnectionVersions.current[targetHost] ===
          connectionVersion &&
        selection.current.hostId === targetHost &&
        selectedSessionId.current === targetSession
      ) {
        if (fetchedEarlier.length > 0) {
          const batch = fetchedEarlier;
          setEvents((previous) => {
            const current =
              previous.length === 0 || previous[0].session_id === targetSession
                ? previous
                : [];
            return appendEvents(batch, current);
          });
        }
        setHasEarlierHistory(hasMore);
      }
      if (
        selection.current.hostId === targetHost &&
        selectedSessionId.current === targetSession
      )
        setEarlierHistoryLoading(false);
    }
  }
  async function createSession(
    target?: HostedProject,
    draftHostId?: string,
  ): Promise<void> {
    const targetHostId = target?.hostId ?? draftHostId ?? hostId;
    if (!hosts.some((h) => h.id === targetHostId))
      throw new Error("项目所在主机已移除");
    if (modal === "skills") setModal(null);
    setStandaloneSideChat(null);
    pendingSession.current = null;
    draft.current = true;
    if (workspaceId.startsWith("draft:") && workspace.tabs.length === 0)
      removeWorkspace(workspaceId);
    setDraftWorkspaceId(crypto.randomUUID());
    selectedSessionId.current = "";
    activeEventsRef.current = { scope: "", events: [] };
    activeEarlierRef.current = null;
    setSessionId("");
    setEvents([]);
    setError("");
    if (targetHostId !== hostId || (target && target.id !== projectId)) {
      setSessions([]);
      if (targetHostId !== hostId) {
        activateHost(targetHostId);
      }
      setProjectId(target?.id ?? "");
    }
    resetConversationView();
    setConversationFocusRequest((v) => v + 1);
  }
  function selectTaskProject(target: HostedProject) {
    const targetHostId = target.hostId;
    const id = target.id;
    if (!hosts.some((h) => h.id === targetHostId))
      throw new Error("项目所在主机已移除");
    if (targetHostId === hostId && id === projectId) return;
    invalidatePrediction();
    pendingSession.current = null;
    draft.current = true;
    selectedSessionId.current = "";
    activeEventsRef.current = { scope: "", events: [] };
    activeEarlierRef.current = null;
    setSessionId("");
    setSessions([]);
    setEvents([]);
    setError("");
    if (targetHostId !== hostId) {
      activateHost(targetHostId);
    }
    setProjectId(id);
  }
  async function persistSession(
    revision: number,
    providerSelection?: ProviderSelection | null,
    providerName?: string | null,
  ): Promise<Session | undefined> {
    if (!project || !agent?.available) return;
    const r = await request(hostId, {
      method: "create_session",
      project_id: project.id,
      agent: agent.id,
      ...(providerSelection ? { provider_selection: providerSelection } : {}),
      ...(providerName ? { provider_name: providerName } : {}),
    });
    if (r.kind === "session") {
      if (
        selection.current.hostId === hostId &&
        selection.current.projectId === project.id
      ) {
        setSessions((old) => [
          r.session,
          ...old.filter((s) => s.id !== r.session.id),
        ]);
        if (navigationRevision.current === revision) {
          copyWorkspace(workspaceId, workspaceKey(r.session.id));
          if (workspaceId.startsWith("draft:")) removeWorkspace(workspaceId);
          setDraftWorkspaceId(crypto.randomUUID());
          draft.current = false;
          selectedSessionId.current = r.session.id;
          activeEventsRef.current = {
            scope: JSON.stringify([hostId, r.session.id]),
            events: [],
          };
          activeEarlierRef.current = null;
          setSessionId(r.session.id);
          setEvents([]);
        }
      }
      return r.session;
    }
  }
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (event.target instanceof Element && event.target.closest(".xterm"))
        return;
      if (
        (event.metaKey || event.ctrlKey) &&
        event.key === "," &&
        (!modal || modal === "skills") &&
        !document.querySelector('[role="dialog"]')
      ) {
        event.preventDefault();
        setSettingsReturnToProject(false);
        setModal("settings");
        return;
      }
      if (
        (event.metaKey || event.ctrlKey) &&
        event.key.toLowerCase() === "n" &&
        (!modal || modal === "skills") &&
        !document.querySelector('[role="dialog"]')
      ) {
        event.preventDefault();
        void createSession().catch((e) => setError(message(e)));
      }
      if (
        !event.defaultPrevented &&
        event.key === "Escape" &&
        !busy &&
        modal !== "settings"
      )
        setModal(null);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [modal, busy]);
  async function send(
    text: string,
    model: string | null,
    effort: Effort | null,
    permission_mode: string | null,
    provider_selection?: ProviderSelection | null,
    provider_name?: string | null,
  ): Promise<boolean> {
    if (project && isSubagentPanelCommand(text)) {
      openSubagents(workspaceId);
      if (hasCommandArguments(text)) {
        setError(subagentPanelArgumentNotice);
        return false;
      }
      setError("");
      return true;
    }
    const appAction = appCommandAction(
      text,
      [],
      supportsSideChatAgent(session?.agent ?? agent?.id ?? ""),
    );
    if (appAction === "side") {
      setError("请从当前主会话打开侧边聊天。");
      return false;
    }
    if (appAction === "model" || appAction === "effort") {
      setError("请通过输入区的模型菜单选择模型或思考强度。");
      return false;
    }
    if (!connected || !text.trim() || sending.current) return false;
    sending.current = true;
    invalidatePrediction();
    let retireUnadmitted = () => {};
    let wakeTargetId: string | null = null;
    try {
      const target =
        session ??
        (await persistSession(
          navigationRevision.current,
          provider_selection,
          provider_name,
        ));
      if (!target) return false;
      const old = pendingSend.current;
      const id =
        old?.host === hostId &&
        old.session === target.id &&
        old.text === text &&
        old.model === model &&
        old.effort === effort &&
        old.permission_mode === permission_mode
          ? old.id
          : crypto.randomUUID();
      const predictionSendScope = JSON.stringify([
        hostId,
        projectId,
        target.id,
        hostHellos.current.get(hostId)?.server_id,
      ]);
      predictionSends.current.set(
        predictionSendScope,
        beginPredictionSend(
          predictionSends.current.get(predictionSendScope),
          id,
          predictionEpoch.current,
        ),
      );
      retireUnadmitted = capturePredictionRetirement(predictionSendScope, id);
      pendingSend.current = {
        id,
        host: hostId,
        session: target.id,
        text,
        model,
        effort,
        permission_mode,
      };
      const admission = await request(hostId, {
        method: "send_queued",
        session_id: target.id,
        request_id: id,
        text,
        model,
        effort,
        permission_mode,
      });
      if (admission.kind !== "accepted" && admission.kind !== "message_queued")
        throw new Error("消息未确认接收，请更新 Server 并核对状态");
      setAdmissionNotice(
        admission.duplicate
          ? {
              host: hostId,
              session: target.id,
              text: "已核对原请求，此消息此前已被接收，没有重复发送。",
            }
          : undefined,
      );
      if (pendingSend.current?.id === id) pendingSend.current = undefined;
      deferredUnreadReasons.current.delete(JSON.stringify([hostId, target.id]));
      const sessionKey = agentSessionKey(hostId, target.id);
      setAgentSessionTransitions((old) => {
        if (old[sessionKey]?.phase !== "error") return old;
        const next = { ...old };
        delete next[sessionKey];
        return next;
      });
      setPinCache((old) =>
        old[hostId]
          ? {
              ...old,
              [hostId]: old[hostId].map((s) =>
                s.id === target.id
                  ? {
                      ...s,
                      ...(admission.kind === "accepted" && !admission.duplicate
                        ? { status: "running", model, effort, permission_mode }
                        : {}),
                    }
                  : s,
              ),
            }
          : old,
      );
      if (
        selection.current.hostId !== hostId ||
        selection.current.projectId !== projectId
      )
        return true;
      setSessions((previous) =>
        previous.map((s) =>
          s.id === target.id
            ? {
                ...s,
                ...(admission.kind === "accepted" && !admission.duplicate
                  ? { status: "running", model, effort, permission_mode }
                  : {}),
              }
            : s,
        ),
      );
      setError("");
      wakeTargetId = target.id;
      return true;
    } catch (e) {
      if (e instanceof ServerRequestError && e.code === "send_not_admitted")
        retireUnadmitted();
      if (!(e instanceof HostConnectionError)) setError(message(e));
      return false;
    } finally {
      sending.current = false;
      if (wakeTargetId) wakeSessionPoll(hostId, wakeTargetId);
    }
  }
  async function addProject(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    try {
      const target = hosts.find((h) => h.id === projectHostId);
      if (!target) throw new Error("请选择项目所在主机");
      const initialization = await initializeHost(target);
      reconcileConnectedHost(target.id, initialization.hello.server_id);
      connectedHosts.current.add(target.id);
      liveHosts.current.add(target.id);
      updateProjects(target.id, initialization.projects);
      const r = await request(target.id, {
        method: "add_project",
        path: projectPath.trim(),
        name: projectName.trim() || null,
      });
      if (r.kind === "project") {
        setCatalog((old) => ({
          ...old,
          [target.id]: [
            ...(old[target.id] ?? []).filter((p) => p.id !== r.project.id),
            r.project,
          ],
        }));
        if (draft.current)
          selectTaskProject({ ...r.project, hostId: target.id });
        else selectProject(target.id, r.project.id);
        if (target.id === hostId && !connected) {
          refreshedHosts.current.add(target.id);
          setRetry((v) => v + 1);
        }
        setModal(null);
        setProjectPath("");
        setError("");
      }
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  async function saveSshHost(value: Host, password?: string) {
    const previousVersion = currentHostConnectionVersions.current[value.id];
    let result: HostInitialization;
    try {
      result = await initializeHost(value, true, password);
    } catch (error) {
      if (
        previousVersion !== undefined &&
        liveHosts.current.has(value.id) &&
        connectionVersions.current.get(value.id) === previousVersion &&
        currentHostConnectionVersions.current[value.id] === undefined
      ) {
        currentHostConnectionVersions.current = {
          ...currentHostConnectionVersions.current,
          [value.id]: previousVersion,
        };
        setFenceRestoreTick((tick) => tick + 1);
      }
      throw error;
    }
    const updated = hosts.some((host) => host.id === value.id)
      ? hosts.map((host) => (host.id === value.id ? value : host))
      : [...hosts, value];
    await saveHosts(updated);
    reconcileConnectedHost(value.id, result.hello.server_id);
    connectedHosts.current.add(value.id);
    liveHosts.current.add(value.id);
    updateProjects(value.id, result.projects);
    setHosts(updated);
    setHostErrors((old) => ({ ...old, [value.id]: "" }));
    setProjectHostId(value.id);
    if (value.id === hostId) {
      refreshedHosts.current.add(value.id);
      setRetry((count) => count + 1);
    }
  }
  async function removeSshHost(id: string) {
    const updated = hosts.filter((host) => host.id !== id);
    await saveHosts(updated);
    await disconnect(id);
    liveHosts.current.delete(id);
    connectedHosts.current.delete(id);
    hostHellos.current.delete(id);
    helloTargets.current.delete(id);
    seenServers.current.delete(id);
    lostHosts.current.delete(id);
    refreshedHosts.current.delete(id);
    hostSyncWatermarks.current.delete(id);
    hostCrossedWatermarks.current.delete(id);
    focusQueues.current.delete(id);
    const hostKeyPrefix = `[${JSON.stringify(id)},`;
    for (const key of Array.from(openSessionChecks.current)) {
      if (key.startsWith(hostKeyPrefix)) openSessionChecks.current.delete(key);
    }
    for (const key of Array.from(inFlightAgentOpens.current.keys())) {
      if (key.startsWith(hostKeyPrefix)) inFlightAgentOpens.current.delete(key);
    }
    setAgentSessionTransitions((old) => {
      let changed = false;
      const next: Record<string, AgentSessionTransition> = {};
      for (const [key, value] of Object.entries(old)) {
        if (key.startsWith(hostKeyPrefix)) {
          changed = true;
        } else {
          next[key] = value;
        }
      }
      return changed ? next : old;
    });
    clearHostSessionMeta(id);
    clearHostHistory(id);
    clearSubagentHostCache(id);
    setHosts(updated);
    setHostErrors((old) => {
      const next = { ...old };
      delete next[id];
      return next;
    });
    if (projectHostId === id) setProjectHostId("local");
    setStandaloneSideChat((current) =>
      current?.hostId === id ? null : current,
    );
    if (hostId === id) {
      activateHost("local");
      setProjectId("");
    }
  }
  function activateHost(id: string) {
    invalidatePrediction();
    const target = hosts.find((value) => value.id === id);
    const hello = target ? cachedHello(target) : undefined;
    setConnected(!!hello);
    setAgents(hello?.agents ?? []);
    setServerId(hello?.server_id ?? "");
    setHostId(id);
  }
  function selectProject(targetHostId: string, id: string) {
    if (modal === "skills") setModal(null);
    pendingSession.current = null;
    const current = selection.current;
    if (id === current.projectId && targetHostId === current.hostId) return;
    draft.current = false;
    if (workspaceId.startsWith("draft:") && workspace.tabs.length === 0)
      removeWorkspace(workspaceId);
    setDraftWorkspaceId(crypto.randomUUID());
    resetConversationView();
    if (targetHostId !== current.hostId) {
      activateHost(targetHostId);
    }
    selection.current = { hostId: targetHostId, projectId: id };
    selectedSessionId.current = "";
    activeEventsRef.current = { scope: "", events: [] };
    activeEarlierRef.current = null;
    setError("");
    setProjectId(id);
    setSessions([]);
    setSessionId("");
    setEvents([]);
  }
  async function renameProject(targetHostId: string, id: string, name: string) {
    const result = await request(targetHostId, {
      method: "rename_project",
      project_id: id,
      name,
    });
    if (result.kind !== "project") throw new Error("项目更新失败");
    setCatalog((old) => ({
      ...old,
      [targetHostId]: (old[targetHostId] ?? []).map((p) =>
        p.id === id ? result.project : p,
      ),
    }));
    syncProjectInWorkspaces(targetHostId, result.project);
  }
  async function updateProject(
    targetHostId: string,
    id: string,
    name: string,
    path: string,
  ): Promise<string[]> {
    const current = (catalog[targetHostId] ?? []).find((p) => p.id === id);
    if (current && path.trim() === current.path) {
      await renameProject(targetHostId, id, name);
      return [];
    }
    let result: Response;
    try {
      result = await request(targetHostId, {
        method: "update_project",
        project_id: id,
        name,
        path,
      });
    } catch (cause) {
      if (
        cause instanceof ServerRequestError &&
        (cause.code === "unsupported" ||
          (cause.code === "invalid_request" &&
            cause.message.includes("update_project")))
      )
        throw new Error(
          "当前主机 Server 版本较旧，不支持修改项目目录，请更新远程 Server 后重试",
        );
      throw cause;
    }
    if (result.kind !== "project_updated") throw new Error("项目更新失败");
    setCatalog((old) => ({
      ...old,
      [targetHostId]: (old[targetHostId] ?? []).map((p) =>
        p.id === id ? result.project : p,
      ),
    }));
    const pathChanged = !current || current.path !== result.project.path;
    const closedSessionIds = result.closed_session_ids ?? [];
    const ownedWorkspaceKeys = new Set<string>(
      closedSessionIds.map((sid) => workspaceKey(sid)),
    );
    if (selection.current.hostId === targetHostId) {
      if (selection.current.projectId === id) {
        ownedWorkspaceKeys.add(workspaceId);
      }
      for (const s of sessions) {
        if (s.project_id === id) ownedWorkspaceKeys.add(workspaceKey(s.id));
      }
    }
    for (const s of pinCache[targetHostId] ?? []) {
      if (s.project_id === id) ownedWorkspaceKeys.add(workspaceKey(s.id));
    }
    if (pathChanged) {
      const listed = await request(targetHostId, {
        method: "sessions",
        project_id: id,
      }).catch(() => null);
      if (listed?.kind === "sessions") {
        for (const s of listed.sessions) {
          ownedWorkspaceKeys.add(workspaceKey(s.id));
        }
      }
    }
    syncProjectInWorkspaces(targetHostId, result.project, {
      pathChanged,
      ownedWorkspaceKeys,
    });
    if (closedSessionIds.length) {
      for (const sid of closedSessionIds) {
        clearSubagentSessionCache(targetHostId, sid);
      }
      const closedIds = new Set(closedSessionIds);
      const closedKeys = new Set(
        closedSessionIds.map((sid) => JSON.stringify([targetHostId, sid])),
      );
      for (const key of closedKeys) {
        openSessionChecks.current.delete(key);
        inFlightAgentOpens.current.delete(key);
        openedEvidence.current.delete(key);
        preparedEvidence.current.delete(key);
        closedVersions.current.set(
          key,
          (closedVersions.current.get(key) ?? 0) + 1,
        );
      }
      setAgentSessionTransitions((old) => {
        const next = { ...old };
        for (const key of closedKeys) delete next[key];
        return next;
      });
      setSessions((old) =>
        selection.current.hostId === targetHostId
          ? old.map((s) =>
              closedIds.has(s.id)
                ? { ...s, agent_session_open: false, agent_session_busy: false }
                : s,
            )
          : old,
      );
      setPinCache((old) => ({
        ...old,
        [targetHostId]: (old[targetHostId] ?? []).map((s) =>
          closedIds.has(s.id)
            ? { ...s, agent_session_open: false, agent_session_busy: false }
            : s,
        ),
      }));
    }
    return closedSessionIds;
  }
  async function removeProject(targetHostId: string, id: string) {
    const result = await request(targetHostId, {
      method: "remove_project",
      project_id: id,
    });
    if (result.kind !== "projects") throw new Error("项目移除失败");
    updateProjects(targetHostId, result.projects);
    if (
      selection.current.hostId === targetHostId &&
      selection.current.projectId === id
    )
      selectProject(targetHostId, result.projects[0]?.id ?? "");
  }
  function openProject() {
    setProjectHostId(hostId);
    setProjectPath("");
    setProjectName("");
    setError("");
    setModal("project");
  }
  const resizeCleanup = useRef<(() => void) | null>(null);
  useEffect(() => () => resizeCleanup.current?.(), []);
  function resize(e: React.PointerEvent<HTMLElement>, side: "left" | "right") {
    e.preventDefault();
    if (side === "right" && panel && workspace.expanded) return;
    resizeCleanup.current?.();
    const handle = e.currentTarget;
    handle.dataset.resizing = "true";
    const selectionStyle = document.body.style.userSelect;
    const webkitStyle = document.body.style.webkitUserSelect;
    document.body.style.userSelect = "none";
    document.body.style.webkitUserSelect = "none";
    window.getSelection()?.removeAllRanges();
    const x = e.clientX;
    const sidebarWidth = sidebarOpen ? leftWidth : 0;
    const merged = panel && workspace.expanded;
    const width = side === "left" ? leftWidth : rightWidth;
    let mergedDuringDrag = merged;
    e.currentTarget.setPointerCapture(e.pointerId);
    const move = (event: PointerEvent) => {
      const value = width + (event.clientX - x) * (side === "left" ? 1 : -1);
      if (side === "left")
        setLeftWidth(
          Math.max(
            200,
            Math.min(
              320,
              window.innerWidth -
                SIDEBAR_HANDLE_WIDTH -
                STAGE_ISLAND_INSET -
                CONVERSATION_MIN_WIDTH -
                (panel && !merged ? rightWidth + WORKSPACE_HANDLE_WIDTH : 0),
              value,
            ),
          ),
        );
      else {
        if (mergedDuringDrag) return;
        const measuredStage = handle.parentElement?.clientWidth || 0;
        const splitWidth =
          measuredStage > 0
            ? clampWorkspaceWidthInStage(value, measuredStage)
            : clampWorkspaceWidth(value, window.innerWidth, sidebarWidth);
        if (event.clientX <= sidebarWidth + 24) {
          mergedDuringDrag = true;
          setWorkspace({ expanded: true, conversationActive: true });
        } else {
          setWorkspace({ width: splitWidth });
        }
      }
    };
    const stop = () => {
      delete handle.dataset.resizing;
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      document.body.style.userSelect = selectionStyle;
      document.body.style.webkitUserSelect = webkitStyle;
      resizeCleanup.current = null;
    };
    window.addEventListener("pointermove", move);
    resizeCleanup.current = stop;
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
  }
  const selectedPredictionSendScope = JSON.stringify([
    hostId,
    projectId,
    sessionId,
    serverId,
  ]);
  function capturePredictionRetirement(
    scope: string,
    requestId: string,
    authoritative = false,
  ): () => void {
    const captured = authoritative
      ? capturePredictionAttempt(predictionSends.current.get(scope), requestId)
      : predictionSends.current.get(scope);
    return () => {
      const current = predictionSends.current.get(scope);
      const retired = retirePredictionSend(
        captured,
        current,
        requestId,
        authoritative,
      );
      if (retired === current) return;
      const remaining = new BoundedMap(
        MAX_PREDICTION_SCOPES,
        predictionSends.current,
      );
      if (retired) remaining.set(scope, retired);
      else remaining.delete(scope);
      predictionSends.current = remaining;
      // Retire provisional waiting only; never rewind User or handoff facts.
    };
  }
  function captureQueuedPredictionRetirement(requestId: string): () => void {
    // Capture at queue-operation start, not render time: Send may not trigger a render.
    return capturePredictionRetirement(
      selectedPredictionSendScope,
      requestId,
      true,
    );
  }
  return {
    captureQueuedPredictionRetirement,
    setPredictionVisible,
    composerPrediction:
      connected &&
      predictionVisible &&
      modal !== "settings" &&
      modal !== "skills" &&
      session?.status === "completed" &&
      !session.archived &&
      prediction?.epoch === predictionEpoch.current &&
      prediction.scope ===
        JSON.stringify([
          hostId,
          projectId,
          sessionId,
          hostConnectionVersions[hostId] ?? 0,
        ])
        ? prediction.value
        : null,
    hosts,
    passwordPrompt,
    admissionNotice:
      admissionNotice?.host === hostId && admissionNotice.session === sessionId
        ? admissionNotice.text
        : undefined,
    dismissAdmissionNotice: () => setAdmissionNotice(undefined),
    submitPassword,
    cancelPasswordPrompt,
    hostId,
    setHostId,
    connected,
    supportsSideChat: cachedHello(host)?.side_chat_controls === true,
    supportsSideChatInheritPermission:
      cachedHello(host)?.side_chat_inherit_permission === true,
    supportsClaudeSideChat: cachedHello(host)?.claude_side_chat === true,
    hostPathSyntax: (id: string) => {
      const target = hosts.find((host) => host.id === id);
      return target ? cachedHello(target)?.path_syntax : undefined;
    },
    hostSupportsTerminal: (id: string) => {
      const hello = hostHellos.current.get(id);
      return !hello || hello.terminal !== false;
    },
    hostSupportsUndo: (id: string) => {
      const hello = hostHellos.current.get(id);
      return !hello || hello.undo !== false;
    },
    connectionLost: connectedHosts.current.has(hostId),
    agentSessionTransitions,
    agentSessionState: (target: HostedSession) =>
      agentSessionState(
        target,
        (target.hostId === hostId
          ? connected
          : liveHosts.current.has(target.hostId)) && !hostErrors[target.hostId],
        agentSessionTransitions[agentSessionKey(target.hostId, target.id)],
        target.hostId === hostId && target.id === sessionId,
      ),
    retryAgentSession: () => setRetry((v) => v + 1),
    isHostConnected: (id: string) =>
      (id === hostId ? connected : liveHosts.current.has(id)) &&
      !hostErrors[id],
    hostConnectionStatus: (
      id: string,
    ): "connected" | "failed" | "connecting" =>
      hostErrors[id]
        ? "failed"
        : liveHosts.current.has(id)
          ? "connected"
          : "connecting",
    hostConnectionVersions,
    hostSupportsSkills: (id: string) => {
      const target = hosts.find((host) => host.id === id);
      return !!target && cachedHello(target)?.skill_management === true;
    },
    hostSupportsSkillFiles: (id: string) => {
      const target = hosts.find((host) => host.id === id);
      return !!target && cachedHello(target)?.skill_file_import === true;
    },
    connecting,
    serverId,
    agent,
    agents,
    selectAgent,
    projects,
    moveProject,
    hostErrors,
    projectId,
    sessions,
    pinned,
    movePinnedSession,
    openSession,
    openSideChatSession,
    notifySideChatStatus,
    standaloneSideChat,
    closeStandaloneSideChat: () => setStandaloneSideChat(null),
    sessionAction,
    sessionId,
    workspaceId,
    workspace,
    viewRevision,
    readingPositions: readingPositions.current,
    readingScope: JSON.stringify([
      hostId,
      sessionId,
      closedVersions.current.get(JSON.stringify([hostId, sessionId])) ?? 0,
      restoreVersions[hostId] ?? 0,
    ]),
    setSessionId,
    events,
    hasEarlierHistory,
    earlierHistoryLoading,
    loadEarlierHistory,
    historyLoading:
      !!sessionId && historyReadyScope !== JSON.stringify([hostId, sessionId]),
    setEvents,
    error,
    setError,
    modal,
    setModal,
    settingsTab,
    setSettingsTab,
    conversationFocusRequest,
    settingsReturnToProject,
    setSettingsReturnToProject,
    busy,
    projectPath,
    setProjectPath,
    projectName,
    setProjectName,
    projectHostId,
    setProjectHostId,
    openProject,
    renameProject,
    updateProject,
    removeProject,
    refreshHost,
    saveSshHost,
    removeSshHost,
    panel,
    setPanel,
    restoreWorkspace,
    sidebarOpen,
    toggleSidebar,
    leftWidth,
    rightWidth,
    host,
    project,
    session,
    createSession,
    selectTaskProject,
    send,
    addProject,
    selectProject,
    resize,
    setRetry,
    supportsIncrementalSync: (id: string) =>
      hostHellos.current.get(id)?.incremental_sync === true,
    supportsEventStream: (id: string) =>
      hostHellos.current.get(id)?.event_stream === true,
  };
}
export type Workbench = ReturnType<typeof useWorkbench>;
