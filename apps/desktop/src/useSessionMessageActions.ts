import { useMemo, useRef } from "react";
import { ServerRequestError, request } from "./api";
import { createExternalImageLoader } from "./externalImageLoader";
import type { MessageActions } from "./messageActions";
import type { Event } from "./protocol";
import {
  createSessionPathIndexReader,
  createSessionPathResolver,
  DIR_CACHE_TTL_MS,
  writeBoundedMap,
  type DirectoryEntryKind,
  type DirectoryProber,
  type DirectoryProbeResult,
  type FallbackCutoff,
} from "./sessionPathResolver";
import { loadSource } from "./sourceLoader";

const MAX_DIR_CACHE_ENTRIES = 256;
const EMPTY_ENTRIES: ReadonlyMap<string, DirectoryEntryKind> = new Map();

interface CachedProbe {
  result: DirectoryProbeResult;
  expiresAt: number;
}

const probeCache = new Map<string, CachedProbe>();
const probeInFlight = new Map<string, Promise<DirectoryProbeResult | null>>();

export function clearSessionPathProbeCache() {
  probeCache.clear();
  probeInFlight.clear();
}

/**
 * Create a read-only directory listing prober backed by `Request::Files`.
 * Never mutates project reference grants and caches bounded results briefly.
 */
export function createProjectDirProber(
  hostId: string,
  projectId: string,
): DirectoryProber {
  return async (projectRelativeDir: string) => {
    const cleanDir = projectRelativeDir.replace(/^\/+|\/+$/g, "");
    const cacheKey = `${hostId}\0${projectId}\0${cleanDir}`;
    const now = Date.now();
    const cached = probeCache.get(cacheKey);
    if (cached && cached.expiresAt > now) {
      probeCache.delete(cacheKey);
      probeCache.set(cacheKey, cached);
      return cached.result;
    }
    const existing = probeInFlight.get(cacheKey);
    if (existing) return existing;

    const promise = (async (): Promise<DirectoryProbeResult | null> => {
      try {
        const response = await request(hostId, {
          method: "files",
          project_id: projectId,
          path: cleanDir,
        });
        if (response.kind !== "files") return null;
        const entries = new Map<string, DirectoryEntryKind>();
        for (const entry of response.entries) {
          entries.set(entry.name, entry.directory ? "dir" : "file");
        }
        const result: DirectoryProbeResult = {
          missing: false,
          truncated: response.entries.length >= 1001,
          entries,
        };
        writeBoundedMap(
          probeCache,
          cacheKey,
          { result, expiresAt: Date.now() + DIR_CACHE_TTL_MS },
          MAX_DIR_CACHE_ENTRIES,
        );
        return result;
      } catch (error) {
        if (
          error instanceof ServerRequestError &&
          error.code === "request_failed"
        ) {
          const result: DirectoryProbeResult = {
            missing: true,
            truncated: false,
            entries: EMPTY_ENTRIES,
          };
          writeBoundedMap(
            probeCache,
            cacheKey,
            { result, expiresAt: Date.now() + DIR_CACHE_TTL_MS },
            MAX_DIR_CACHE_ENTRIES,
          );
          return result;
        }
        return null;
      } finally {
        probeInFlight.delete(cacheKey);
      }
    })();

    probeInFlight.set(cacheKey, promise);
    return promise;
  };
}

const EMPTY_EVENTS: readonly Event[] = [];

export function useSessionMessageActions({
  hostId,
  projectId,
  projectRoot,
  events,
  parentEvents,
  openFile,
  reportError,
}: {
  hostId: string;
  projectId?: string;
  projectRoot?: string;
  events: readonly Event[];
  parentEvents?: readonly Event[];
  openFile?: (path: string) => void;
  reportError?: (text: string) => void;
}): MessageActions {
  const indexReaderRef = useRef(createSessionPathIndexReader());
  const parentReaderRef = useRef(createSessionPathIndexReader());
  const fallbackCutoffsRef = useRef<{
    scope: string;
    map: Map<string, FallbackCutoff>;
  }>({ scope: "", map: new Map() });

  const index = useMemo(
    () => indexReaderRef.current(events, projectRoot),
    [events, projectRoot],
  );
  const fallbackIndex = useMemo(
    () =>
      parentEvents && parentEvents.length > 0
        ? parentReaderRef.current(parentEvents, projectRoot)
        : undefined,
    [parentEvents, projectRoot],
  );
  const fallbackCutoffs = useMemo(() => {
    if (parentEvents === undefined) return undefined;
    const sessionScope = `${hostId}\0${projectRoot ?? ""}\0${events[0]?.session_id ?? ""}`;
    if (fallbackCutoffsRef.current.scope !== sessionScope) {
      fallbackCutoffsRef.current = { scope: sessionScope, map: new Map() };
    }
    const map = fallbackCutoffsRef.current.map;
    let maxParentSeq = 0;
    for (const parentEvent of parentEvents) {
      if (parentEvent.seq > maxParentSeq) maxParentSeq = parentEvent.seq;
    }
    for (const turnKey of index.turnOrder) {
      if (map.has(turnKey)) continue;
      const turn = index.turns.get(turnKey);
      if (!turn) continue;
      const hasTimestamp = turn.startedAt > 0 || turn.endedAt > 0;
      if (!hasTimestamp || parentEvents.length > 0) {
        map.set(turnKey, { maxSeq: maxParentSeq });
      }
    }
    if (!map.has("")) {
      const hasAnyTimestamp = index.turnOrder.some((turnKey) => {
        const turn = index.turns.get(turnKey);
        return Boolean(turn && (turn.startedAt > 0 || turn.endedAt > 0));
      });
      if (!hasAnyTimestamp || parentEvents.length > 0) {
        map.set("", { maxSeq: maxParentSeq });
      }
    }
    return new Map(map);
  }, [events, hostId, index, parentEvents, projectRoot]);
  const probeDir = useMemo(
    () => (projectId ? createProjectDirProber(hostId, projectId) : undefined),
    [hostId, projectId],
  );
  const resolver = useMemo(
    () =>
      createSessionPathResolver({
        index,
        fallbackIndex,
        fallbackCutoffs,
        probeDir,
      }),
    [index, fallbackIndex, fallbackCutoffs, probeDir],
  );
  const readProjectFile = useMemo(
    () =>
      projectId
        ? (path: string, valid: () => boolean = () => true) =>
            loadSource(hostId, projectId, undefined, path, valid, true)
        : undefined,
    [hostId, projectId],
  );
  const loadExternalImage = useMemo(
    () =>
      projectId ? createExternalImageLoader(hostId, projectId) : undefined,
    [hostId, projectId],
  );

  return useMemo(
    () => ({
      openFile,
      localHost: hostId === "local",
      projectRoot,
      readProjectFile,
      loadExternalImage,
      reportError,
      resolveReferenceSync: resolver.resolveSync,
      resolveReference: resolver.resolve,
    }),
    [
      openFile,
      hostId,
      projectRoot,
      readProjectFile,
      loadExternalImage,
      reportError,
      resolver,
    ],
  );
}

export { EMPTY_EVENTS };
