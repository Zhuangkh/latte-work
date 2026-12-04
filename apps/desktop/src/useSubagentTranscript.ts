import { useCallback, useEffect, useRef, useState } from "react";
import { message, request } from "./api";
import {
  accumulateSubagentPage,
  cloneAccumulatorState,
  subagentTranscriptCache,
  type SubagentAccumulatorState,
  type SubagentTranscriptSnapshot,
} from "./subagentTranscriptCache";
import { LIVE_POLL_MS, usePollingSnapshot } from "./usePollingSnapshot";

const empty: SubagentTranscriptSnapshot = {
  events: [],
  prompt: null,
  incomplete: false,
  readingMore: false,
  page: 0,
};

const activeReaderTokens = new Map<string, number>();
let nextReaderToken = 0;

export function useSubagentTranscript(
  hostId: string,
  sessionId: string | undefined,
  taskId: string | undefined,
  active: boolean,
  running: boolean,
  revision?: number,
  connectionVersion = 0,
  serverId?: string,
) {
  const scope = JSON.stringify([hostId, sessionId, taskId]);
  const [autoPageTick, setAutoPageTick] = useState(0);
  const [manualRetryCount, setManualRetryCount] = useState(0);
  const latest = useRef({ running, revision, serverId, connectionVersion });
  latest.current = { running, revision, serverId, connectionVersion };

  const cached =
    sessionId && taskId
      ? subagentTranscriptCache.get(hostId, sessionId, taskId, serverId)
      : undefined;

  // Independent per-reader cursor & accumulator so shared-cache eviction or
  // >64 MiB single-transcript overflow never resets `after` back to `null`.
  const localSessionRef = useRef<{
    scope: string;
    serverId?: string;
    state?: SubagentAccumulatorState;
  }>({ scope: "" });

  const normalizedServerId = serverId || undefined;
  if (
    localSessionRef.current.scope !== scope ||
    (normalizedServerId &&
      localSessionRef.current.serverId &&
      localSessionRef.current.serverId !== normalizedServerId)
  ) {
    localSessionRef.current = {
      scope,
      serverId: normalizedServerId ?? cached?.serverId,
      state: cached ? cloneAccumulatorState(cached) : undefined,
    };
  } else if (!localSessionRef.current.state && cached) {
    localSessionRef.current.state = cloneAccumulatorState(cached);
    localSessionRef.current.serverId = normalizedServerId ?? cached.serverId;
  }

  const enabled = active && !!sessionId && !!taskId;
  const alreadySettled =
    !running &&
    !!cached?.settledCompleted &&
    cached.settledRevision === revision &&
    cached.connectionVersion === connectionVersion &&
    autoPageTick === 0 &&
    manualRetryCount === 0;
  const shouldFetch = enabled && !alreadySettled;

  // Fence stale in-flight reads across scope, visibility, and connection changes.
  const readerState = useRef({
    scope,
    connectionVersion,
    token: 0,
    alive: false,
  });

  useEffect(() => {
    if (!shouldFetch) {
      readerState.current.alive = false;
      return;
    }
    const token = ++nextReaderToken;
    const current = {
      scope,
      connectionVersion,
      token,
      alive: true,
    };
    readerState.current = current;
    activeReaderTokens.set(scope, token);
    return () => {
      current.alive = false;
      if (activeReaderTokens.get(scope) === token) {
        activeReaderTokens.delete(scope);
      }
    };
  }, [scope, connectionVersion, shouldFetch]);

  const read = useCallback(async () => {
    const token = readerState.current.token;
    const startedWhileStopped = !latest.current.running;
    const startedRevision = latest.current.revision;
    const startedServerId = latest.current.serverId || undefined;
    const startedConnectionVersion = latest.current.connectionVersion;
    try {
      let currentState =
        localSessionRef.current.scope === scope &&
        (!startedServerId ||
          !localSessionRef.current.serverId ||
          localSessionRef.current.serverId === startedServerId)
          ? localSessionRef.current.state
          : undefined;

      if (!currentState) {
        const fromCache = subagentTranscriptCache.get(
          hostId,
          sessionId!,
          taskId!,
          startedServerId,
        );
        if (fromCache) {
          currentState = cloneAccumulatorState(fromCache);
        }
      } else {
        // Trigger server-id host invalidation side effect if daemon restarted
        subagentTranscriptCache.get(
          hostId,
          sessionId!,
          taskId!,
          startedServerId,
        );
      }

      const after = currentState?.after ?? null;
      const source = currentState?.source ?? null;
      const response = await request(hostId, {
        method: "subagent_history",
        session_id: sessionId!,
        task_id: taskId!,
        after,
        source,
      });
      if (response.kind !== "subagent_history")
        throw new Error("此 Server 不支持完整子智能体记录，请更新 Server");
      if (
        !readerState.current.alive ||
        readerState.current.token !== token ||
        activeReaderTokens.get(scope) !== token
      ) {
        return (
          localSessionRef.current.state?.snapshot ??
          subagentTranscriptCache.get(
            hostId,
            sessionId!,
            taskId!,
            latest.current.serverId,
          )?.snapshot ??
          empty
        );
      }
      if (
        response.has_more &&
        (response.after === null ||
          (response.after === after && response.source === source))
      )
        throw new Error("子智能体记录分页未前进，请重试");
      const readingMore = response.has_more || response.source_has_more;
      const settledCompleted =
        startedWhileStopped &&
        !latest.current.running &&
        !readingMore &&
        !response.incomplete;
      const nextState = accumulateSubagentPage(
        currentState,
        response,
        subagentTranscriptCache.getMaxSize(),
        startedServerId,
      );
      localSessionRef.current = {
        scope,
        serverId: nextState.serverId,
        state: nextState,
      };
      subagentTranscriptCache.putState({
        hostId,
        sessionId: sessionId!,
        taskId: taskId!,
        connectionVersion: startedConnectionVersion,
        state: nextState,
        settledCompleted,
        settledRevision: startedRevision,
      });
      return nextState.snapshot;
    } catch (cause) {
      if (message(cause).includes("unknown variant `subagent_history`"))
        throw new Error("此 Server 不支持完整子智能体记录，请更新 Server");
      throw cause;
    }
  }, [hostId, sessionId, taskId, scope]);

  const initial =
    localSessionRef.current.state?.snapshot ?? cached?.snapshot ?? empty;
  const state = usePollingSnapshot(
    scope,
    shouldFetch,
    read,
    initial,
    JSON.stringify([revision, running, autoPageTick, manualRetryCount]),
    running ? LIVE_POLL_MS : 0,
    connectionVersion,
  );
  const localSnapshot = localSessionRef.current.state?.snapshot;
  const bestCached =
    localSnapshot && (!cached || localSnapshot.page >= cached.snapshot.page)
      ? localSnapshot
      : cached?.snapshot;
  const data =
    bestCached && bestCached.page >= state.data.page ? bestCached : state.data;

  // Continue bounded pages while visible, including after task completion.
  // The snapshot hook serializes refreshes and fences unmounted/old connections.
  useEffect(() => {
    if (enabled && data.readingMore && !state.error)
      setAutoPageTick((v) => v + 1);
  }, [enabled, data.page, data.readingMore, state.error]);

  return {
    ...data,
    loading: state.loading,
    error: state.error,
    retryCount: manualRetryCount,
    reload: () => setManualRetryCount((v) => v + 1),
  };
}
