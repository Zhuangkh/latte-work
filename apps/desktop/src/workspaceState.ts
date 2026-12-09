import { webLink } from "./browserLinks";
import { useSyncExternalStore } from "react";
import type { FileEntry, Project, TerminalInfo, Subagent } from "./protocol";
import { readStorageItem, removeLegacyStorageItem } from "./storageMigration";

export type WorkspaceTab = {
  hostId?: string;
  hostName?: string;
  project?: Project;
} & (
  | {
      id: string;
      kind: "files" | "diff" | "taskInfo";
      requestId?: string;
      snapshotSessionId?: string;
      snapshotAt?: number | null;
      path?: string;
      file?: string;
      reference?: FileEntry;
      sessionId?: string;
      markdownPreviewRequest?: number;
    }
  | {
      id: string;
      kind: "subagents";
      taskId?: string;
    }
  | {
      id: string;
      kind: "sideChat";
      draft?: boolean;
      title?: string;
      customTitle?: boolean;
    }
  | {
      id: string;
      kind: "turnChanges";
      requestId: string;
      sessionId: string;
      title: string;
      file?: string;
    }
  | {
      id: string;
      kind: "artifact";
      sessionId?: string;
      path: string;
      name: string;
      directory: boolean;
    }
  | { id: string; kind: "browser"; url: string; title: string }
  | {
      id: string;
      kind: "terminal";
      terminal: TerminalInfo;
      sessionId?: string;
    }
);
export interface WorkspaceState {
  tabs: WorkspaceTab[];
  current: string;
  visible: boolean;
  expanded: boolean;
  conversationActive: boolean;
  width: number;
}
export const CONVERSATION_MIN_WIDTH = 340;
export const WORKSPACE_MIN_WIDTH = 280;
export const STAGE_ISLAND_INSET = 0;
export const SIDEBAR_HANDLE_WIDTH = 4;
export const WORKSPACE_HANDLE_WIDTH = 1;

export function stageAvailableWidth(
  windowWidth: number,
  sidebarWidth: number,
): number {
  const outerChrome =
    sidebarWidth > 0
      ? sidebarWidth + SIDEBAR_HANDLE_WIDTH + STAGE_ISLAND_INSET
      : 0;
  return Math.max(0, windowWidth - outerChrome);
}

export function clampWorkspaceWidthInStage(
  width: number,
  stageWidth: number,
): number {
  const maximum = Math.max(
    WORKSPACE_MIN_WIDTH,
    stageWidth - CONVERSATION_MIN_WIDTH - WORKSPACE_HANDLE_WIDTH,
  );
  return Math.max(WORKSPACE_MIN_WIDTH, Math.min(width, maximum));
}

export function clampWorkspaceWidth(
  width: number,
  windowWidth: number,
  sidebarWidth: number,
) {
  return clampWorkspaceWidthInStage(
    width,
    stageAvailableWidth(windowWidth, sidebarWidth),
  );
}
const prefix = "continue.conversation-workspace.v1:";
const legacyPrefix = "latte-work.conversation-workspace.v1:";
const DRAFT_KEY_PREFIX = "draft:";
const DEFAULT_WORKSPACE_WIDTH = 350;
const MAX_CACHED_WORKSPACES = 128;
const DEFAULT_WORKSPACE_STATE: WorkspaceState = Object.freeze({
  tabs: Object.freeze([]) as unknown as WorkspaceTab[],
  current: "",
  visible: false,
  expanded: false,
  conversationActive: false,
  width: DEFAULT_WORKSPACE_WIDTH,
});
const cache = new Map<string, WorkspaceState>();
const subscribedKeys = new Map<string, number>();
const listeners = new Set<() => void>();
let nextMarkdownPreviewRequest = 0;

function isDefaultWorkspace(state: WorkspaceState): boolean {
  return (
    state.tabs.length === 0 &&
    state.current === "" &&
    !state.visible &&
    !state.expanded &&
    !state.conversationActive &&
    state.width === DEFAULT_WORKSPACE_WIDTH
  );
}

function hasLegacyWorkspaceKey(key: string): boolean {
  if (key.startsWith(DRAFT_KEY_PREFIX)) return false;
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const oldKey = localStorage.key(i);
      const matchedPrefix = oldKey?.startsWith(prefix + "[")
        ? prefix
        : oldKey?.startsWith(legacyPrefix + "[")
          ? legacyPrefix
          : null;
      if (!oldKey || !matchedPrefix) continue;
      try {
        const scope = JSON.parse(oldKey.slice(matchedPrefix.length));
        if (Array.isArray(scope) && scope.length === 3 && scope[2] === key) {
          return true;
        }
      } catch {
        /* Ignore unrelated or invalid legacy entries. */
      }
    }
  } catch {
    return false;
  }
  return false;
}

function setCachedWorkspace(key: string, state: WorkspaceState) {
  if (isDefaultWorkspace(state)) {
    cache.delete(key);
    return;
  }
  cache.delete(key);
  cache.set(key, state);
  if (cache.size <= MAX_CACHED_WORKSPACES) return;
  for (const oldest of Array.from(cache.keys())) {
    if (cache.size <= MAX_CACHED_WORKSPACES) break;
    if (oldest === key || (subscribedKeys.get(oldest) ?? 0) > 0) continue;
    try {
      if (localStorage.getItem(prefix + oldest) !== null) {
        cache.delete(oldest);
      }
    } catch {
      break;
    }
  }
}

export function workspaceCacheSizeForTests(): number {
  return cache.size;
}

function serializeWorkspace(state: WorkspaceState) {
  return JSON.stringify({
    ...state,
    tabs: state.tabs.map((tab) => {
      if (tab.kind !== "files" || tab.markdownPreviewRequest === undefined)
        return tab;
      const { markdownPreviewRequest: _, ...persisted } = tab;
      return persisted;
    }),
  });
}
export function workspaceKey(conversation: string) {
  return conversation;
}
export function readWorkspace(key: string): WorkspaceState {
  const cached = cache.get(key);
  if (cached) {
    cache.delete(key);
    cache.set(key, cached);
    return cached;
  }
  let state: WorkspaceState = DEFAULT_WORKSPACE_STATE;
  try {
    let serialized = readStorageItem(prefix + key);
    // Preserve preview state written by the earlier host/project-scoped build.
    // Ephemeral draft workspaces never exist under legacy keys, so skip the scan.
    if (serialized === null && !key.startsWith(DRAFT_KEY_PREFIX)) {
      for (let i = 0; i < localStorage.length; i++) {
        const oldKey = localStorage.key(i);
        const matchedPrefix = oldKey?.startsWith(prefix + "[")
          ? prefix
          : oldKey?.startsWith(legacyPrefix + "[")
            ? legacyPrefix
            : null;
        if (!oldKey || !matchedPrefix) continue;
        try {
          const scope = JSON.parse(oldKey.slice(matchedPrefix.length));
          if (Array.isArray(scope) && scope.length === 3 && scope[2] === key) {
            serialized = localStorage.getItem(oldKey);
            if (serialized !== null)
              localStorage.setItem(prefix + key, serialized);
            break;
          }
        } catch {
          /* Ignore unrelated or invalid legacy entries. */
        }
      }
    }
    if (serialized === null) return DEFAULT_WORKSPACE_STATE;
    const saved = JSON.parse(serialized);
    if (saved && Array.isArray(saved.tabs)) {
      type LegacySubagentTab = {
        id: string;
        kind: "subagent";
        taskId: string;
        title: string;
        hostId?: string;
        hostName?: string;
        project?: Project;
      };
      type RawSavedTab = WorkspaceTab | LegacySubagentTab;
      const ids = new Set<string>();
      const rawTabs: RawSavedTab[] = saved.tabs.filter((tab: RawSavedTab) => {
        if (!tab || typeof tab.id !== "string" || ids.has(tab.id)) return false;
        const valid =
          tab.kind === "files" || tab.kind === "diff" || tab.kind === "taskInfo"
            ? (tab.path === undefined || typeof tab.path === "string") &&
              (tab.file === undefined || typeof tab.file === "string") &&
              (tab.reference === undefined ||
                (typeof tab.reference.path === "string" &&
                  !!tab.reference.path &&
                  typeof tab.reference.name === "string" &&
                  typeof tab.reference.directory === "boolean")) &&
              (tab.kind !== "diff" ||
                tab.requestId === undefined ||
                (typeof tab.requestId === "string" &&
                  !!tab.requestId &&
                  tab.requestId.length <= 256 &&
                  typeof tab.snapshotSessionId === "string" &&
                  !!tab.snapshotSessionId))
            : tab.kind === "subagents"
              ? tab.taskId === undefined ||
                (typeof tab.taskId === "string" && !!tab.taskId)
              : tab.kind === "sideChat"
                ? (tab.draft === undefined || typeof tab.draft === "boolean") &&
                  (tab.title === undefined || typeof tab.title === "string") &&
                  (tab.customTitle === undefined ||
                    typeof tab.customTitle === "boolean") &&
                  /^sideChat:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(
                    tab.id,
                  )
                : tab.kind === "artifact"
                  ? typeof tab.path === "string" &&
                    !!tab.path &&
                    typeof tab.name === "string" &&
                    typeof tab.directory === "boolean"
                  : tab.kind === "browser"
                    ? !!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(
                        tab.id,
                      ) &&
                      typeof tab.title === "string" &&
                      typeof tab.url === "string" &&
                      (tab.url === "" || webLink(tab.url) !== null)
                    : tab.kind === "turnChanges"
                      ? typeof tab.requestId === "string" &&
                        !!tab.requestId &&
                        tab.requestId.length <= 256 &&
                        typeof tab.sessionId === "string" &&
                        !!tab.sessionId &&
                        typeof tab.title === "string" &&
                        (tab.file === undefined || typeof tab.file === "string")
                      : tab.kind === "subagent"
                        ? typeof tab.taskId === "string" &&
                          !!tab.taskId &&
                          typeof tab.title === "string"
                        : tab.kind === "terminal" &&
                          tab.terminal?.id === tab.id &&
                          typeof tab.terminal.project_id === "string" &&
                          typeof tab.terminal.title === "string" &&
                          (tab.sessionId === undefined ||
                            typeof tab.sessionId === "string");
        if (valid) ids.add(tab.id);
        return valid;
      });
      const subagentTabs = rawTabs.filter(
        (
          tab,
        ): tab is Extract<RawSavedTab, { kind: "subagents" | "subagent" }> =>
          tab.kind === "subagents" || tab.kind === "subagent",
      );
      let tabs: WorkspaceTab[];
      if (subagentTabs.length > 0) {
        const currentSubagent = subagentTabs.find(
          (tab) => tab.id === saved.current,
        );
        const selectedTaskId =
          currentSubagent?.taskId ??
          [...subagentTabs].reverse().find((tab) => tab.taskId)?.taskId;
        const unifiedSubagents: WorkspaceTab = {
          id: "subagents",
          kind: "subagents",
          ...(selectedTaskId ? { taskId: selectedTaskId } : {}),
        };
        const firstSubagent = subagentTabs[0];
        tabs = rawTabs.flatMap((tab): WorkspaceTab[] =>
          tab === firstSubagent
            ? [unifiedSubagents]
            : tab.kind === "subagents" || tab.kind === "subagent"
              ? []
              : [tab],
        );
        if (subagentTabs.some((tab) => tab.id === saved.current)) {
          saved.current = "subagents";
        }
      } else {
        tabs = rawTabs.filter(
          (tab): tab is WorkspaceTab => tab.kind !== "subagent",
        );
      }
      const reviewTabs = tabs.filter(
        (tab) => tab.kind === "diff" || tab.kind === "turnChanges",
      );
      const review =
        reviewTabs.find((tab) => tab.id === saved.current) ?? reviewTabs.at(-1);
      if (review && reviewTabs.some((tab) => tab.kind === "turnChanges")) {
        const unified: WorkspaceTab =
          review.kind === "turnChanges"
            ? {
                id: "diff",
                kind: "diff",
                requestId: review.requestId,
                snapshotSessionId: review.sessionId,
                file: review.file,
                hostId: review.hostId,
                project: review.project,
              }
            : { ...review, id: "diff" };
        tabs = tabs.flatMap((tab) =>
          tab === reviewTabs[0]
            ? [unified]
            : reviewTabs.includes(tab)
              ? []
              : [tab],
        );
        if (reviewTabs.some((tab) => tab.id === saved.current))
          saved.current = "diff";
      }
      state = {
        tabs,
        current: tabs.some((t) => t.id === saved.current)
          ? saved.current
          : (tabs.at(-1)?.id ?? ""),
        visible:
          saved.visible !== false &&
          !(saved.tabs.length > 0 && tabs.length === 0 && !saved.expanded),
        expanded: saved.expanded === true,
        conversationActive:
          saved.conversationActive === true ||
          (saved.expanded === true && !tabs.length),
        width:
          typeof saved.width === "number" && Number.isFinite(saved.width)
            ? Math.max(WORKSPACE_MIN_WIDTH, saved.width)
            : 350,
      };
    }
  } catch {
    /* Invalid or unavailable storage falls back to a new empty sidebar. */
  }
  if (isDefaultWorkspace(state)) return DEFAULT_WORKSPACE_STATE;
  setCachedWorkspace(key, state);
  return state;
}
export function updateWorkspace(
  key: string,
  update:
    | Partial<WorkspaceState>
    | ((state: WorkspaceState) => Partial<WorkspaceState>),
) {
  const previous = readWorkspace(key);
  const next = {
    ...previous,
    ...(typeof update === "function" ? update(previous) : update),
  };
  if (!next.tabs.some((tab) => tab.id === next.current))
    next.current = next.tabs.at(-1)?.id ?? "";
  if (previous.tabs.length && !next.tabs.length) {
    next.visible = false;
    next.expanded = false;
    next.conversationActive = false;
  } else if (next.expanded && !next.tabs.length) {
    next.conversationActive = true;
  }
  const nextIsDefault = isDefaultWorkspace(next);
  if (nextIsDefault && isDefaultWorkspace(previous)) {
    return;
  }
  if (nextIsDefault) {
    cache.delete(key);
    try {
      if (hasLegacyWorkspaceKey(key)) {
        localStorage.setItem(prefix + key, serializeWorkspace(next));
      } else {
        localStorage.removeItem(prefix + key);
      }
    } catch {
      /* Keep in-memory state if storage is unavailable. */
    }
  } else {
    setCachedWorkspace(key, next);
    try {
      localStorage.setItem(prefix + key, serializeWorkspace(next));
    } catch {
      /* Keep in-memory state if storage is unavailable. */
    }
  }
  listeners.forEach((listener) => listener());
}
export function removeWorkspace(key: string) {
  const existedInCache = cache.delete(key);
  let existedInStorage = false;
  try {
    existedInStorage = readStorageItem(prefix + key) !== null;
    if (existedInStorage) {
      localStorage.removeItem(prefix + key);
      removeLegacyStorageItem(prefix + key);
    }
  } catch {
    /* Ignore unavailable storage. */
  }
  if (existedInCache || existedInStorage) {
    listeners.forEach((listener) => listener());
  }
}
export function pruneDraftWorkspaces(keepKey?: string) {
  let changed = false;
  for (const key of Array.from(cache.keys())) {
    if (key.startsWith(DRAFT_KEY_PREFIX) && key !== keepKey) {
      cache.delete(key);
      changed = true;
    }
  }
  try {
    const draftStoragePrefix = prefix + DRAFT_KEY_PREFIX;
    const toRemove: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const storageKey = localStorage.key(i);
      if (
        storageKey?.startsWith(draftStoragePrefix) &&
        storageKey !== (keepKey ? prefix + keepKey : "")
      ) {
        toRemove.push(storageKey);
      }
    }
    for (const storageKey of toRemove) {
      localStorage.removeItem(storageKey);
      changed = true;
    }
  } catch {
    /* Ignore unavailable storage. */
  }
  if (changed) listeners.forEach((listener) => listener());
}
export function copyWorkspace(from: string, to: string) {
  // The first submitted message turns a draft into a persisted conversation.
  const source = readWorkspace(from);
  if (isDefaultWorkspace(source) && isDefaultWorkspace(readWorkspace(to))) {
    return;
  }
  updateWorkspace(to, source);
}
export function useWorkspaceState(key: string) {
  const state = useSyncExternalStore(
    (callback) => {
      subscribedKeys.set(key, (subscribedKeys.get(key) ?? 0) + 1);
      listeners.add(callback);
      return () => {
        listeners.delete(callback);
        const remaining = (subscribedKeys.get(key) ?? 1) - 1;
        if (remaining > 0) subscribedKeys.set(key, remaining);
        else subscribedKeys.delete(key);
      };
    },
    () => readWorkspace(key),
  );
  return [
    state,
    (update: Parameters<typeof updateWorkspace>[1]) =>
      updateWorkspace(key, update),
  ] as const;
}

export function openSubagents(workspaceId: string) {
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.some((tab) => tab.id === "subagents")
      ? state.tabs
      : [...state.tabs, { id: "subagents", kind: "subagents" }],
    current: "subagents",
    visible: true,
    conversationActive: false,
  }));
}

const sideTabPrefix = "sideChat:";
const sideChatFocusRequests = new Map<string, number>();
let nextSideChatFocusToken = 1;

export function sideChatId(tab: string) {
  return tab.startsWith(sideTabPrefix)
    ? tab.slice(sideTabPrefix.length)
    : undefined;
}

export function requestSideChatFocus(workspaceId: string, sideId: string) {
  sideChatFocusRequests.set(
    JSON.stringify([workspaceId, sideId]),
    nextSideChatFocusToken++,
  );
  listeners.forEach((listener) => listener());
}

export function consumeSideChatFocusRequest(
  workspaceId: string,
  sideId: string,
): number {
  const key = JSON.stringify([workspaceId, sideId]);
  const token = sideChatFocusRequests.get(key) ?? 0;
  if (token > 0) {
    sideChatFocusRequests.delete(key);
  }
  return token;
}

export function clearSideChatFocusRequests(workspaceId: string) {
  for (const key of Array.from(sideChatFocusRequests.keys())) {
    try {
      const parsed: unknown = JSON.parse(key);
      if (Array.isArray(parsed) && parsed[0] === workspaceId) {
        sideChatFocusRequests.delete(key);
      }
    } catch {
      sideChatFocusRequests.delete(key);
    }
  }
}

function normalizeSideChatTitle(title?: string, allowDefaultLabel = false) {
  const trimmed = title?.trim();
  if (!trimmed) return undefined;
  return allowDefaultLabel || trimmed !== "侧边聊天" ? trimmed : undefined;
}

export function openSideChatTab(
  workspaceId: string,
  sideId: string,
  draft = false,
  title?: string,
  customTitle?: boolean,
) {
  const id = sideTabPrefix + sideId;
  const cleanTitle = normalizeSideChatTitle(title, customTitle === true);
  sideChatFocusRequests.set(
    JSON.stringify([workspaceId, sideId]),
    nextSideChatFocusToken++,
  );
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.some((tab) => tab.id === id)
      ? state.tabs.map((tab) => {
          if (tab.kind !== "sideChat" || tab.id !== id) return tab;
          const nextDraft = draft ? tab.draft : false;
          const nextCustom =
            customTitle === true ? true : Boolean(tab.customTitle);
          const nextTitle =
            customTitle === true || !tab.customTitle
              ? (cleanTitle ?? tab.title)
              : tab.title;
          return nextDraft === tab.draft &&
            nextTitle === tab.title &&
            Boolean(tab.customTitle) === nextCustom
            ? tab
            : {
                ...tab,
                draft: nextDraft,
                ...(nextTitle ? { title: nextTitle } : {}),
                ...(nextCustom ? { customTitle: true } : {}),
              };
        })
      : [
          ...state.tabs,
          {
            id,
            kind: "sideChat",
            draft,
            ...(cleanTitle ? { title: cleanTitle } : {}),
            ...(customTitle ? { customTitle: true } : {}),
          },
        ],
    current: id,
    visible: true,
    conversationActive: false,
  }));
}
export function setSideChatTitle(
  workspaceId: string,
  sideId: string,
  title: string,
  customTitle?: boolean,
) {
  const cleanTitle = normalizeSideChatTitle(title, customTitle === true);
  if (!cleanTitle) return;
  const id = sideTabPrefix + sideId;
  const existing = readWorkspace(workspaceId).tabs.find(
    (tab) => tab.kind === "sideChat" && tab.id === id,
  );
  if (existing?.kind !== "sideChat") return;
  if (existing.customTitle && customTitle !== true) return;
  const nextCustom =
    customTitle === true ? true : Boolean(existing.customTitle);
  if (
    existing.title === cleanTitle &&
    Boolean(existing.customTitle) === nextCustom
  ) {
    return;
  }
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.map((tab) =>
      tab.kind === "sideChat" && tab.id === id
        ? {
            ...tab,
            title: cleanTitle,
            ...(nextCustom ? { customTitle: true } : {}),
          }
        : tab,
    ),
  }));
}
export function setSideChatDraft(
  workspaceId: string,
  sideId: string,
  draft: boolean,
) {
  const id = sideTabPrefix + sideId;
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.map((tab) =>
      tab.kind === "sideChat" && tab.id === id
        ? draft
          ? {
              id: tab.id,
              kind: "sideChat",
              draft: true,
              ...(tab.customTitle && tab.title
                ? { title: tab.title, customTitle: true }
                : {}),
            }
          : { ...tab, draft: false }
        : tab,
    ),
  }));
}
export function openSubagent(workspaceId: string, task: Subagent) {
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.some((tab) => tab.id === "subagents")
      ? state.tabs.map((tab) =>
          tab.id === "subagents" && tab.kind === "subagents"
            ? tab.taskId === task.id
              ? tab
              : { ...tab, taskId: task.id }
            : tab,
        )
      : [
          ...state.tabs,
          { id: "subagents", kind: "subagents", taskId: task.id },
        ],
    current: "subagents",
    visible: true,
    conversationActive: false,
  }));
}

export function openWorkspaceResource(
  workspaceId: string,
  kind: "files" | "diff",
  location: {
    path?: string;
    file?: string;
    markdownPreview?: boolean;
  } = {},
) {
  const { markdownPreview, ...rest } = location;
  const markdownPreviewRequest =
    kind === "files" && markdownPreview
      ? ++nextMarkdownPreviewRequest
      : undefined;
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.some((tab) => tab.id === kind)
      ? state.tabs.map((tab) => {
          if (tab.id !== kind) return tab;
          if (kind === "diff") return { id: kind, kind, ...rest };
          if (tab.kind !== "files") return tab;
          const { markdownPreviewRequest: _, ...clean } = tab;
          return {
            ...clean,
            reference: undefined,
            sessionId: undefined,
            ...(markdownPreviewRequest !== undefined
              ? { markdownPreviewRequest }
              : {}),
            ...rest,
          };
        })
      : [
          ...state.tabs,
          {
            id: kind,
            kind,
            ...(markdownPreviewRequest !== undefined
              ? { markdownPreviewRequest }
              : {}),
            ...rest,
          },
        ],
    current: kind,
    visible: true,
    conversationActive: false,
  }));
}

export function openTurnChanges(
  workspaceId: string,
  sessionId: string,
  requestId: string,
  at: number | null,
  file?: string,
) {
  updateWorkspace(workspaceId, (state) => {
    const tab: WorkspaceTab = {
      id: "diff",
      kind: "diff",
      requestId,
      snapshotSessionId: sessionId,
      snapshotAt: at,
      file,
    };
    return {
      tabs: state.tabs.some((item) => item.id === "diff")
        ? state.tabs.map((item) => (item.id === "diff" ? tab : item))
        : [...state.tabs, tab],
      current: "diff",
      visible: true,
      conversationActive: false,
    };
  });
}

export function openBrowser(workspaceId: string, value = "", newTab = false) {
  const url = value ? webLink(value) : "";
  if (url === null) return;
  updateWorkspace(workspaceId, (state) => {
    const existing =
      url && !newTab
        ? state.tabs.find((tab) => tab.kind === "browser" && tab.url === url)
        : undefined;
    if (
      !existing &&
      state.tabs.filter((tab) => tab.kind === "browser").length >= 32
    )
      throw new Error("最多打开 32 个浏览器标签");
    const id = existing?.id ?? crypto.randomUUID();
    return {
      tabs: existing
        ? state.tabs
        : [
            ...state.tabs,
            {
              id,
              kind: "browser",
              url,
              title: url ? new URL(url).hostname : "浏览器",
            },
          ],
      current: id,
      visible: true,
      conversationActive: false,
    };
  });
}

export function openTaskInfo(workspaceId: string) {
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.some((tab) => tab.id === "taskInfo")
      ? state.tabs
      : [...state.tabs, { id: "taskInfo", kind: "taskInfo" }],
    current: "taskInfo",
    visible: true,
    expanded: false,
    conversationActive: false,
  }));
}

/** Reuse the file browser, retaining the exact explicitly selected reference scope. */
export function openArtifact(
  workspaceId: string,
  entry: FileEntry,
  owner: { hostId?: string; project?: Project; sessionId?: string } = {},
  selectedFile?: string,
) {
  const hostPath = (path: string) =>
    path.startsWith("/") || !owner.project
      ? path
      : `${owner.project.path.replace(/\/$/, "")}/${path.replace(/^\.\//, "")}`.replace(
          /\/\.$/,
          "",
        );
  const reference =
    entry.path.startsWith("/") || entry.directory
      ? { ...entry, path: hostPath(entry.path) }
      : undefined;
  const file =
    selectedFile !== undefined
      ? reference
        ? hostPath(selectedFile)
        : selectedFile
      : entry.directory
        ? ""
        : entry.path;
  const tab: WorkspaceTab = {
    id: "files",
    kind: "files",
    ...owner,
    reference,
    path: entry.directory
      ? reference!.path
      : file.split("/").slice(0, -1).join("/"),
    file,
  };
  updateWorkspace(workspaceId, (state) => ({
    tabs: state.tabs.some((item) => item.id === "files")
      ? state.tabs.map((item) => (item.id === "files" ? tab : item))
      : [...state.tabs, tab],
    current: "files",
    visible: true,
    conversationActive: false,
  }));
}

export function syncProjectInWorkspaces(
  hostId: string,
  project: Project,
  options: {
    pathChanged?: boolean;
    ownedWorkspaceKeys?: Iterable<string>;
  } = {},
) {
  const owned = new Set(options.ownedWorkspaceKeys ?? []);
  const keys = new Set<string>([...cache.keys(), ...owned]);
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const storageKey = localStorage.key(i);
      if (
        storageKey?.startsWith(prefix) &&
        !storageKey.startsWith(prefix + "[")
      ) {
        keys.add(storageKey.slice(prefix.length));
      }
    }
  } catch {
    /* Ignore unavailable storage and synchronize in-memory workspaces. */
  }
  let changed = false;
  for (const key of keys) {
    const current = readWorkspace(key);
    if (!current.tabs.length) continue;
    const workspaceOwnedByProject =
      owned.has(key) ||
      current.tabs.some(
        (tab) =>
          (tab.hostId === undefined || tab.hostId === hostId) &&
          (tab.project?.id === project.id ||
            (tab.kind === "terminal" &&
              tab.terminal.project_id === project.id)),
      );
    let keyChanged = false;
    const tabs = current.tabs.flatMap((tab): WorkspaceTab[] => {
      const sameHost = tab.hostId === undefined || tab.hostId === hostId;
      if (!sameHost) return [tab];
      const hasMatchingProject = tab.project?.id === project.id;
      const isMatchingTerminal =
        tab.kind === "terminal" && tab.terminal.project_id === project.id;
      const belongsToProject =
        hasMatchingProject ||
        isMatchingTerminal ||
        (tab.project === undefined && workspaceOwnedByProject);
      if (!belongsToProject) return [tab];
      const tabPathChanged =
        Boolean(options.pathChanged) ||
        (hasMatchingProject && tab.project!.path !== project.path);
      if (tab.kind === "terminal" && tabPathChanged) {
        keyChanged = true;
        return [];
      }
      let nextTab: WorkspaceTab = tab;
      if (
        hasMatchingProject &&
        (tab.project!.name !== project.name ||
          tab.project!.path !== project.path)
      ) {
        nextTab = { ...nextTab, project };
        keyChanged = true;
      }
      if (tabPathChanged) {
        if (nextTab.kind === "artifact" && !nextTab.path.startsWith("/")) {
          keyChanged = true;
          return [];
        }
        if (nextTab.kind === "files") {
          if (
            nextTab.path !== undefined ||
            nextTab.file !== undefined ||
            nextTab.reference !== undefined ||
            nextTab.sessionId !== undefined ||
            nextTab.markdownPreviewRequest !== undefined
          ) {
            const { markdownPreviewRequest: _, ...cleanTab } = nextTab;
            nextTab = {
              ...cleanTab,
              path: undefined,
              file: undefined,
              reference: undefined,
              sessionId: undefined,
            };
            keyChanged = true;
          }
        } else if (nextTab.kind === "diff" && nextTab.requestId === undefined) {
          if (
            nextTab.path !== undefined ||
            nextTab.file !== undefined ||
            nextTab.reference !== undefined
          ) {
            nextTab = {
              ...nextTab,
              path: undefined,
              file: undefined,
              reference: undefined,
            };
            keyChanged = true;
          }
        }
      }
      return [nextTab];
    });
    if (!keyChanged) continue;
    const next: WorkspaceState = { ...current, tabs };
    if (!next.tabs.some((tab) => tab.id === next.current))
      next.current = next.tabs.at(-1)?.id ?? "";
    if (current.tabs.length && !next.tabs.length) {
      next.visible = false;
      next.expanded = false;
      next.conversationActive = false;
    } else if (next.expanded && !next.tabs.length) {
      next.conversationActive = true;
    }
    if (isDefaultWorkspace(next)) {
      cache.delete(key);
      try {
        if (hasLegacyWorkspaceKey(key)) {
          localStorage.setItem(prefix + key, serializeWorkspace(next));
        } else {
          localStorage.removeItem(prefix + key);
        }
      } catch {
        /* Keep synchronized in-memory state when storage is unavailable. */
      }
    } else {
      setCachedWorkspace(key, next);
      try {
        localStorage.setItem(prefix + key, serializeWorkspace(next));
      } catch {
        /* Keep synchronized in-memory state when storage is unavailable. */
      }
    }
    changed = true;
  }
  if (changed) listeners.forEach((listener) => listener());
}
