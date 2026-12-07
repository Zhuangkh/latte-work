import type { Event } from "./protocol";

export interface SubagentTranscriptSnapshot {
  events: Event[];
  prompt: string | null;
  incomplete: boolean;
  readingMore: boolean;
  page: number;
  truncatedEvents?: number;
}

export interface SubagentReadingPosition {
  top: number;
  follow: boolean;
}

export interface SubagentAccumulatorState {
  serverId?: string;
  eventsBySeq: Map<number, Event>;
  eventSizes: Map<number, number>;
  eventsBytes: number;
  size: number;
  after: number | null;
  source: string | null;
  truncatedEvents: number;
  snapshot: SubagentTranscriptSnapshot;
}

export interface CachedSubagentTranscript extends SubagentAccumulatorState {
  hostId: string;
  sessionId: string;
  taskId: string;
  settledCompleted: boolean;
  settledRevision?: number;
  connectionVersion: number;
}

interface SessionSubagentUiState {
  hostId: string;
  sessionId: string;
  positions: Map<string, SubagentReadingPosition>;
  processMemory: Map<string, Map<string, boolean>>;
}

export const DEFAULT_MAX_SUBAGENT_CACHE_ENTRIES = 24;
export const DEFAULT_MAX_SUBAGENT_CACHE_BYTES = 16 * 1024 * 1024;
const MAX_UI_SESSIONS = 32;

function entryKey(hostId: string, sessionId: string, taskId: string) {
  return JSON.stringify([hostId, sessionId, taskId]);
}

function sessionKey(hostId: string, sessionId: string) {
  return JSON.stringify([hostId, sessionId]);
}

export function cloneAccumulatorState(
  state: SubagentAccumulatorState,
): SubagentAccumulatorState {
  return {
    serverId: state.serverId,
    eventsBySeq: new Map(state.eventsBySeq),
    eventSizes: new Map(state.eventSizes),
    eventsBytes: state.eventsBytes,
    size: state.size,
    after: state.after,
    source: state.source,
    truncatedEvents: state.truncatedEvents,
    snapshot: state.snapshot,
  };
}

export function accumulateSubagentPage(
  previous: SubagentAccumulatorState | undefined,
  response: {
    events: Event[];
    prompt?: string | null;
    incomplete: boolean;
    has_more: boolean;
    source_has_more: boolean;
    source: string;
    after: number | null;
  },
  maxDisplayBytes: number,
  serverId?: string,
): SubagentAccumulatorState {
  const sameSource = previous?.source === response.source;
  const eventsBySeq =
    previous && sameSource
      ? new Map(previous.eventsBySeq)
      : new Map<number, Event>();
  const eventSizes =
    previous && sameSource
      ? new Map(previous.eventSizes)
      : new Map<number, number>();
  let eventsBytes = previous && sameSource ? previous.eventsBytes : 0;
  let truncatedEvents = previous && sameSource ? previous.truncatedEvents : 0;
  let mutated = !previous || !sameSource;

  for (const event of response.events) {
    const nextBytes = JSON.stringify(event).length * 2;
    eventsBytes += nextBytes - (eventSizes.get(event.seq) ?? 0);
    eventsBySeq.set(event.seq, event);
    eventSizes.set(event.seq, nextBytes);
    mutated = true;
  }

  const prompt = response.prompt ?? null;
  const promptBytes = prompt ? prompt.length * 2 : 0;
  let events =
    mutated || !previous
      ? [...eventsBySeq.values()].sort((a, b) => a.seq - b.seq)
      : previous.snapshot.events;

  if (events.length > 1 && eventsBytes + promptBytes > maxDisplayBytes) {
    events = [...events];
    let trimIndex = 0;
    while (
      events.length - trimIndex > 1 &&
      eventsBytes + promptBytes > maxDisplayBytes
    ) {
      const dropped = events[trimIndex++];
      const droppedBytes = eventSizes.get(dropped.seq) ?? 0;
      eventsBytes = Math.max(0, eventsBytes - droppedBytes);
      eventsBySeq.delete(dropped.seq);
      eventSizes.delete(dropped.seq);
      truncatedEvents += 1;
    }
    if (trimIndex > 0) {
      events = events.slice(trimIndex);
    }
  }

  const readingMore = response.has_more || response.source_has_more;
  const snapshot: SubagentTranscriptSnapshot = {
    events,
    prompt,
    incomplete: response.incomplete,
    readingMore,
    page: (previous?.snapshot.page ?? 0) + 1,
    ...(truncatedEvents > 0 ? { truncatedEvents } : {}),
  };
  const size = eventsBytes + promptBytes;

  return {
    serverId: serverId ?? previous?.serverId,
    eventsBySeq,
    eventSizes,
    eventsBytes,
    size,
    after: response.after,
    source: response.source,
    truncatedEvents,
    snapshot,
  };
}

export class SubagentTranscriptCache {
  private entries = new Map<string, CachedSubagentTranscript>();
  private uiStates = new Map<string, SessionSubagentUiState>();
  private totalSize = 0;

  constructor(
    private maxEntries = DEFAULT_MAX_SUBAGENT_CACHE_ENTRIES,
    private maxSize = DEFAULT_MAX_SUBAGENT_CACHE_BYTES,
  ) {}

  getMaxSize(): number {
    return this.maxSize;
  }

  setMaxSizeForTests(bytes: number) {
    this.maxSize = bytes;
    while (this.entries.size > 0 && this.totalSize > this.maxSize) {
      const oldest = this.entries.keys().next().value!;
      this.totalSize -= this.entries.get(oldest)!.size;
      this.entries.delete(oldest);
    }
  }

  get(
    hostId: string,
    sessionId: string,
    taskId: string,
    serverId?: string,
  ): CachedSubagentTranscript | undefined {
    const key = entryKey(hostId, sessionId, taskId);
    const entry = this.entries.get(key);
    if (!entry) return undefined;
    const currentServerId = serverId || undefined;
    if (
      currentServerId &&
      entry.serverId &&
      entry.serverId !== currentServerId
    ) {
      this.clearHost(hostId, currentServerId);
      return undefined;
    }
    this.entries.delete(key);
    this.entries.set(key, entry);
    return entry;
  }

  putState(params: {
    hostId: string;
    sessionId: string;
    taskId: string;
    connectionVersion: number;
    state: SubagentAccumulatorState;
    settledCompleted: boolean;
    settledRevision?: number;
  }) {
    const {
      hostId,
      sessionId,
      taskId,
      connectionVersion,
      state,
      settledCompleted,
      settledRevision,
    } = params;
    const key = entryKey(hostId, sessionId, taskId);
    const previous = this.entries.get(key);
    if (previous) {
      this.totalSize -= previous.size;
      this.entries.delete(key);
    }
    if (state.size <= this.maxSize && this.maxEntries > 0) {
      this.entries.set(key, {
        ...cloneAccumulatorState(state),
        hostId,
        sessionId,
        taskId,
        settledCompleted,
        settledRevision: settledCompleted ? settledRevision : undefined,
        connectionVersion,
      });
      this.totalSize += state.size;
      while (
        this.entries.size > this.maxEntries ||
        this.totalSize > this.maxSize
      ) {
        const oldest = this.entries.keys().next().value!;
        this.totalSize -= this.entries.get(oldest)!.size;
        this.entries.delete(oldest);
      }
    }
  }

  applyPage(params: {
    hostId: string;
    sessionId: string;
    taskId: string;
    serverId?: string;
    connectionVersion: number;
    response: {
      events: Event[];
      prompt?: string | null;
      incomplete: boolean;
      has_more: boolean;
      source_has_more: boolean;
      source: string;
      after: number | null;
    };
    settledCompleted: boolean;
    settledRevision?: number;
  }): SubagentTranscriptSnapshot {
    const currentServerId = params.serverId || undefined;
    const previous = this.get(
      params.hostId,
      params.sessionId,
      params.taskId,
      currentServerId,
    );
    const nextState = accumulateSubagentPage(
      previous,
      params.response,
      this.maxSize,
      currentServerId,
    );
    this.putState({
      hostId: params.hostId,
      sessionId: params.sessionId,
      taskId: params.taskId,
      connectionVersion: params.connectionVersion,
      state: nextState,
      settledCompleted: params.settledCompleted,
      settledRevision: params.settledRevision,
    });
    return nextState.snapshot;
  }

  private ensureUiState(
    hostId: string,
    sessionId: string,
  ): SessionSubagentUiState {
    const key = sessionKey(hostId, sessionId);
    let state = this.uiStates.get(key);
    if (state) {
      this.uiStates.delete(key);
      this.uiStates.set(key, state);
      return state;
    }
    state = {
      hostId,
      sessionId,
      positions: new Map(),
      processMemory: new Map(),
    };
    this.uiStates.set(key, state);
    while (this.uiStates.size > MAX_UI_SESSIONS) {
      const oldest = this.uiStates.keys().next().value!;
      this.uiStates.delete(oldest);
    }
    return state;
  }

  getReadingPosition(
    hostId: string,
    sessionId: string,
    taskId: string,
  ): SubagentReadingPosition | undefined {
    return this.uiStates
      .get(sessionKey(hostId, sessionId))
      ?.positions.get(taskId);
  }

  setReadingPosition(
    hostId: string,
    sessionId: string,
    taskId: string,
    position: SubagentReadingPosition,
  ) {
    const state = this.ensureUiState(hostId, sessionId);
    state.positions.delete(taskId);
    state.positions.set(taskId, position);
    while (state.positions.size > this.maxEntries) {
      const oldest = state.positions.keys().next().value!;
      state.positions.delete(oldest);
    }
  }

  getProcessMemory(
    hostId: string,
    sessionId: string,
    taskId: string,
  ): Map<string, boolean> {
    const state = this.ensureUiState(hostId, sessionId);
    let map = state.processMemory.get(taskId);
    if (!map) {
      map = new Map();
      state.processMemory.set(taskId, map);
      while (state.processMemory.size > this.maxEntries) {
        const oldest = state.processMemory.keys().next().value!;
        state.processMemory.delete(oldest);
      }
    }
    return map;
  }

  clearSession(hostId: string, sessionId: string) {
    for (const [key, entry] of this.entries) {
      if (entry.hostId === hostId && entry.sessionId === sessionId) {
        this.totalSize -= entry.size;
        this.entries.delete(key);
      }
    }
    this.uiStates.delete(sessionKey(hostId, sessionId));
  }

  clearHost(hostId: string, keepServerId?: string) {
    let evicted = false;
    for (const [key, entry] of this.entries) {
      if (
        entry.hostId === hostId &&
        (!keepServerId || entry.serverId !== keepServerId)
      ) {
        this.totalSize -= entry.size;
        this.entries.delete(key);
        evicted = true;
      }
    }
    if (!keepServerId || evicted) {
      for (const [key, state] of this.uiStates) {
        if (state.hostId === hostId) {
          this.uiStates.delete(key);
        }
      }
    }
  }

  clearAll() {
    this.entries.clear();
    this.uiStates.clear();
    this.totalSize = 0;
    this.maxSize = DEFAULT_MAX_SUBAGENT_CACHE_BYTES;
  }
}

export const subagentTranscriptCache = new SubagentTranscriptCache();

export function clearSubagentSessionCache(hostId: string, sessionId: string) {
  subagentTranscriptCache.clearSession(hostId, sessionId);
}

export function clearSubagentHostCache(hostId: string, keepServerId?: string) {
  subagentTranscriptCache.clearHost(hostId, keepServerId);
}

export function clearAllSubagentTranscriptCache() {
  subagentTranscriptCache.clearAll();
}
