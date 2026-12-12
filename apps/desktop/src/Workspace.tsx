import { SourcePreview } from "./SourcePreview";
import { BrowserPane } from "./BrowserPane";
import { SiteIcon } from "./SiteIcon";
import { TaskChangesView } from "./TaskChangesView";
import { ChangesView } from "./ChangesView";
import {
  openSubagent,
  openArtifact,
  openBrowser,
  openSideChatTab,
  readWorkspace,
  requestSideChatFocus,
  setSideChatTitle,
  sideChatId,
  useWorkspaceState,
  type WorkspaceTab as Tab,
} from "./workspaceState";
import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import {
  Bot,
  ChevronDown,
  ChevronRight,
  CornerUpLeft,
  Folder,
  FolderOpen,
  History,
  Info,
  FileText,
  Globe2,
  Files,
  GitCompareArrows,
  TerminalSquare,
  Plus,
  X,
  PanelRight,
  Maximize2,
  MessageCircle,
  MoreHorizontal,
  Pencil,
} from "lucide-react";
import type { Event, PathSyntax, Project, TerminalInfo } from "./protocol";
import { request, message } from "./api";
import { WorkspaceFiles } from "./WorkspaceFiles";
import { SubagentsPanel } from "./SubagentsPanel";
import type { SubagentsState } from "./useSubagents";
import { TerminalPane, type TerminalPaneHandle } from "./TerminalPane";
import {
  clearTerminalDirectoryHistory,
  formatTerminalDirectorySubtitle,
  normalizeTerminalPath,
  pathBasename,
  readTerminalRecentDirectories,
  recordTerminalDirectory,
  shellCdCommand,
  shellCdPreviousCommand,
  trimTrailingSlash,
} from "./terminalDirectoryHistory";
import {
  getSelectedGitRepository,
  normalizeGitRepoPath,
} from "./gitRepositories";
import { SidebarToggle } from "./SidebarToggle";
import { WindowControls } from "./WindowControls";
import { useStatusIssues } from "./statusNotices";
import { SideChatHistoryButton } from "./SideChatHistory";
import { SideChatRenameDialog } from "./SideChatRenameDialog";
import { publishSideChatSession } from "./sideChatSessionSync";
import { CardList, IconButton, MenuRow, NavRow, Popover } from "./ui";

export function terminalDirectoryBadge(
  projectPath: string | undefined,
  cwd: string | undefined,
): string | null {
  if (!cwd) return null;
  const cleanCwd = trimTrailingSlash(cwd);
  if (!projectPath) return null;
  const cleanRoot = trimTrailingSlash(projectPath);
  if (!cleanCwd || cleanCwd === cleanRoot) return null;
  if (cleanCwd.startsWith(`${cleanRoot}/`)) {
    const rel = cleanCwd.slice(cleanRoot.length + 1);
    for (const prefix of [
      ".oh-my-code/worktree/",
      ".oh-my-code/worktrees/",
      ".claude/worktrees/",
      ".claude/worktree/",
      ".worktrees/",
      ".worktree/",
    ]) {
      if (rel.startsWith(prefix) && rel.length > prefix.length) {
        return rel.slice(prefix.length);
      }
    }
    for (const infix of [
      "/.oh-my-code/worktree/",
      "/.oh-my-code/worktrees/",
      "/.claude/worktrees/",
      "/.claude/worktree/",
      "/.worktrees/",
      "/.worktree/",
    ]) {
      const idx = rel.indexOf(infix);
      if (idx > 0 && idx + infix.length < rel.length) {
        return `${rel.slice(0, idx)}/${rel.slice(idx + infix.length)}`;
      }
    }
    const parts = rel.split("/").filter(Boolean);
    return parts.length > 2 ? `…/${parts.slice(-2).join("/")}` : rel;
  }
  const externalParts = cleanCwd.split("/").filter(Boolean);
  return externalParts.at(-1) ?? null;
}

function terminalDirectoryShortLabel(
  projectPath: string | undefined,
  cwd: string | undefined,
): string {
  if (!cwd) return "目录";
  return terminalDirectoryBadge(projectPath, cwd) ?? pathBasename(cwd);
}

function ConversationTab({
  title,
  active,
  select,
  onKeyDown,
}: {
  title: string;
  active: boolean;
  select: () => void;
  onKeyDown?: (event: React.KeyboardEvent<HTMLButtonElement>) => void;
}) {
  return (
    <div className={`workspace-tab conversation-tab${active ? " active" : ""}`}>
      <button
        role="tab"
        id="conversation-workspace-tab"
        aria-selected={active}
        aria-controls="conversation-panel"
        tabIndex={active ? 0 : -1}
        title={title}
        onClick={select}
        onKeyDown={onKeyDown}
      >
        <MessageCircle size={16} />
        <span>{title}</span>
      </button>
    </div>
  );
}

const workspaceKinds = [
  "sideChat",
  "diff",
  "terminal",
  "files",
  "subagents",
  "browser",
] as const;
type Kind = (typeof workspaceKinds)[number];
type WorkspaceOption = { kind: Kind; disabled: boolean };
type SideTab = Extract<Tab, { kind: "sideChat" }>;
type TerminalTab = Extract<Tab, { kind: "terminal" }>;

const labels = {
  taskInfo: "任务摘要",
  sideChat: "侧边聊天",
  artifact: "文件产物",
  browser: "浏览器",
  terminal: "终端",
  files: "文件",
  diff: "变更",
  turnChanges: "本轮变更",
  subagents: "子智能体",
};
const NOOP = () => {};
/** Maximum number of non-selected non-empty workspace pages kept mounted for quick switching. */
export const MAX_RETAINED_IDLE_WORKSPACE_PAGES = 4;

type WorkspacePageEntry = {
  key: string;
  hostId: string;
  hostName: string;
  project?: Project;
  sessionId?: string;
  lastVisited: number;
};

function hasLiveMountedTab(workspaceId: string): boolean {
  return readWorkspace(workspaceId).tabs.some(
    (tab) =>
      (tab.kind === "terminal" && !tab.terminal.exited) ||
      tab.kind === "browser",
  );
}

function pruneRetainedWorkspacePages(
  pages: WorkspacePageEntry[],
  selectedKey: string,
): WorkspacePageEntry[] {
  const idleCandidates = pages
    .filter(
      (page) =>
        page.key !== selectedKey &&
        !hasLiveMountedTab(page.key) &&
        readWorkspace(page.key).tabs.length > 0,
    )
    .sort((a, b) => b.lastVisited - a.lastVisited);
  const keepIdle = new Set(
    idleCandidates
      .slice(0, MAX_RETAINED_IDLE_WORKSPACE_PAGES)
      .map((page) => page.key),
  );
  return pages.filter(
    (page) =>
      page.key === selectedKey ||
      hasLiveMountedTab(page.key) ||
      keepIdle.has(page.key),
  );
}

const icons = {
  taskInfo: Info,
  sideChat: MessageCircle,
  artifact: FileText,
  browser: Globe2,
  subagents: Bot,
  terminal: TerminalSquare,
  files: Files,
  diff: GitCompareArrows,
  turnChanges: GitCompareArrows,
};

export function Workspace({
  workspaceId,
  subagents,
  overview,
  taskInfo,
  renderSideChat,
  canOpenSideChat,
  closeSideChat,
  conversationActions,
  statusCenter,
  sessionId,
  parentEvents,
  openFile,
  lastTurnVersion,
  conversationTitle = "对话",
  sidebarOpen = true,
  toggleSidebar,
  hostId,
  hostName,
  hostPathSyntax,
  supportsTerminal = () => true,
  project,
  visible,
  connected,
  close,
}: {
  workspaceId: string;
  subagents?: SubagentsState;
  overview?: React.ReactNode;
  taskInfo?: React.ReactNode;
  renderSideChat?: (tab: SideTab, active: boolean) => React.ReactNode;
  canOpenSideChat?: boolean;
  closeSideChat?: (id: string) => Promise<void>;
  conversationActions?: React.ReactNode;
  statusCenter?: React.ReactNode;
  sessionId?: string;
  parentEvents?: readonly Event[];
  openFile?: (path: string) => void;
  lastTurnVersion?: string;
  conversationTitle?: string;
  sidebarOpen?: boolean;
  toggleSidebar?: () => void;
  hostId: string;
  hostName: string;
  hostPathSyntax?: (hostId: string) => PathSyntax | undefined;
  supportsTerminal?: (hostId: string) => boolean;
  project?: Project;
  visible: boolean;
  connected: boolean;
  close: () => void;
}) {
  const [state, update] = useWorkspaceState(workspaceId);
  const expanded = state.expanded;
  const conversationActive = expanded && state.conversationActive;
  const toggleExpanded = useCallback(
    () => update((current) => ({ expanded: !current.expanded })),
    [update],
  );
  // Keep live terminal/browser workspaces and a bounded MRU window of recent
  // non-empty workspaces mounted so tab state survives switching without
  // accumulating unbounded DOM trees as the user opens many conversations.
  // Evicted conversations retain all persisted tabs (including draft side chats,
  // file locations, and diff scopes) in workspaceState and remount cleanly.
  const visitCounter = useRef(0);
  const [pages, setPages] = useState<WorkspacePageEntry[]>([]);
  useEffect(() => {
    const key = workspaceId;
    const visit = ++visitCounter.current;
    setPages((currentPages) => {
      const updated = currentPages.map((page) =>
        page.key === key
          ? { key, hostId, hostName, project, sessionId, lastVisited: visit }
          : page.hostId === hostId && project && page.project?.id === project.id
            ? { ...page, hostName, project }
            : page,
      );
      const next = updated.some((page) => page.key === key)
        ? updated
        : [
            ...updated,
            { key, hostId, hostName, project, sessionId, lastVisited: visit },
          ];
      return pruneRetainedWorkspacePages(next, key);
    });
  }, [workspaceId, hostId, hostName, project, sessionId]);
  const recentNonSelectedKeys = new Set(
    pages
      .filter((page) => page.key !== workspaceId)
      .sort((a, b) => b.lastVisited - a.lastVisited)
      .slice(0, MAX_RETAINED_IDLE_WORKSPACE_PAGES)
      .map((page) => page.key),
  );
  return (
    <aside
      id="project-workspace"
      className={`workspace${expanded ? " expanded" : ""}${conversationActive ? " conversation-selected" : ""}`}
      hidden={!visible}
    >
      {pages.map((page) => {
        const selected = page.key === workspaceId;
        const retainRichPanes = selected || recentNonSelectedKeys.has(page.key);
        return (
          <WorkspacePage
            key={page.key}
            workspaceId={page.key}
            subagents={selected ? subagents : undefined}
            overview={selected ? overview : undefined}
            taskInfo={selected ? taskInfo : undefined}
            renderSideChat={selected ? renderSideChat : undefined}
            canOpenSideChat={selected && canOpenSideChat}
            closeSideChat={selected ? closeSideChat : undefined}
            conversationActions={selected ? conversationActions : undefined}
            statusCenter={selected ? statusCenter : undefined}
            sessionId={selected ? sessionId : page.sessionId}
            parentEvents={selected ? parentEvents : undefined}
            openFile={selected ? openFile : undefined}
            lastTurnVersion={selected ? lastTurnVersion : undefined}
            conversationTitle={selected ? conversationTitle : ""}
            sidebarOpen={sidebarOpen}
            toggleSidebar={selected ? toggleSidebar : undefined}
            hostId={selected ? hostId : page.hostId}
            hostName={selected ? hostName : page.hostName}
            hostPathSyntax={hostPathSyntax}
            supportsTerminal={supportsTerminal}
            project={selected ? project : page.project}
            selected={selected}
            retainRichPanes={retainRichPanes}
            active={selected && visible}
            connected={selected && connected && !!project}
            expanded={selected && expanded}
            expand={selected ? toggleExpanded : NOOP}
            close={selected ? close : NOOP}
          />
        );
      })}
    </aside>
  );
}

const WorkspacePage = memo(function WorkspacePage({
  workspaceId,
  subagents,
  overview,
  taskInfo,
  renderSideChat,
  canOpenSideChat,
  closeSideChat,
  conversationActions,
  statusCenter,
  sessionId,
  parentEvents,
  openFile,
  lastTurnVersion,
  conversationTitle,
  sidebarOpen,
  toggleSidebar,
  hostId,
  hostName,
  hostPathSyntax,
  supportsTerminal = () => true,
  project,
  selected,
  retainRichPanes,
  active,
  connected,
  expanded,
  expand,
  close,
}: {
  hostId: string;
  hostName: string;
  hostPathSyntax?: (hostId: string) => PathSyntax | undefined;
  supportsTerminal?: (hostId: string) => boolean;
  workspaceId: string;
  subagents?: SubagentsState;
  overview?: React.ReactNode;
  taskInfo?: React.ReactNode;
  renderSideChat?: (tab: SideTab, active: boolean) => React.ReactNode;
  canOpenSideChat?: boolean;
  closeSideChat?: (id: string) => Promise<void>;
  conversationActions?: React.ReactNode;
  statusCenter?: React.ReactNode;
  sessionId?: string;
  parentEvents?: readonly Event[];
  openFile?: (path: string) => void;
  lastTurnVersion?: string;
  conversationTitle: string;
  sidebarOpen: boolean;
  toggleSidebar?: () => void;
  project?: Project;
  selected: boolean;
  retainRichPanes: boolean;
  active: boolean;
  connected: boolean;
  expanded: boolean;
  expand: () => void;
  close: () => void;
}) {
  const [state, update] = useWorkspaceState(workspaceId);
  const { tabs, current } = state;
  const setTabs = (value: Tab[] | ((tabs: Tab[]) => Tab[])) =>
    update((state) => ({
      tabs: typeof value === "function" ? value(state.tabs) : value,
    }));
  const conversationActive = expanded && state.conversationActive;
  const select = (id: string) =>
    update({ current: id, conversationActive: false });
  const selectConversation = () => update({ conversationActive: true });
  const navigateTabs = (event: React.KeyboardEvent<HTMLButtonElement>) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const buttons = [
      ...(tablist.current?.querySelectorAll<HTMLButtonElement>(
        '[role="tab"]',
      ) ?? []),
    ];
    const index = buttons.indexOf(event.currentTarget);
    const next =
      buttons[
        event.key === "Home"
          ? 0
          : event.key === "End"
            ? buttons.length - 1
            : (index + (event.key === "ArrowRight" ? 1 : -1) + buttons.length) %
              buttons.length
      ];
    next?.click();
    next?.focus();
  };
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [errorToken, setErrorToken] = useState(0);
  useStatusIssues([
    {
      id: `workspace:${workspaceId}`,
      title: "工作区操作未完成",
      error: selected ? error : "",
      pending: busy,
      retryToken: errorToken,
      action: {
        label: "知道了",
        run: () => setError(""),
      },
    },
  ]);
  const [menu, setMenu] = useState(false);
  const [sideMenuOpen, setSideMenuOpen] = useState(false);
  const [dirMenuOpen, setDirMenuOpen] = useState(false);
  const [dirHistoryVersion, bumpDirHistory] = useState(0);
  const [resolvedWorkdirs, setResolvedWorkdirs] = useState<
    Record<string, { projectCwd: string; agentCwd?: string }>
  >({});
  const [renamingSideTab, setRenamingSideTab] = useState<SideTab | null>(null);
  const sideMenuTrigger = useRef<HTMLButtonElement>(null);
  const dirMenuTrigger = useRef<HTMLButtonElement>(null);
  const terminalHandles = useRef(new Map<string, TerminalPaneHandle>());
  const previousCwds = useRef(new Map<string, string>());
  const removing = useRef(new Set<string>());

  const noteTerminalDirectory = useCallback(
    (
      ownerHostId: string,
      projectId: string,
      terminalId: string,
      prevCwd: string | undefined,
      nextCwd: string | undefined,
    ) => {
      const cleanPrev = normalizeTerminalPath(prevCwd);
      const cleanNext = normalizeTerminalPath(nextCwd);
      if (cleanPrev && cleanNext && cleanPrev !== cleanNext) {
        previousCwds.current.set(terminalId, cleanPrev);
        recordTerminalDirectory(ownerHostId, projectId, cleanPrev);
      }
      if (
        cleanNext &&
        recordTerminalDirectory(ownerHostId, projectId, cleanNext)
      ) {
        bumpDirHistory((v) => v + 1);
      }
    },
    [],
  );
  const [revision, refresh] = useState(0);
  const trigger = useRef<HTMLButtonElement>(null);
  const tabPrefix = useId();
  const tablist = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (active && current === "taskInfo" && !conversationActive)
      tablist.current
        ?.querySelector<HTMLButtonElement>('[data-task-info="true"]')
        ?.focus();
    if (active)
      tablist.current
        ?.querySelector<HTMLElement>('[aria-selected="true"]')
        ?.closest(".workspace-tab")
        ?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [active, current, conversationActive]);
  useEffect(() => {
    if (!selected || !connected || !project) return;
    let disposed = false;
    const groups = new Map<
      string,
      { hostId: string; projectId: string; ids: Set<string> }
    >();
    for (const tab of tabs) {
      if (tab.kind !== "terminal") continue;
      const ownerHost = tab.hostId ?? hostId;
      if (!supportsTerminal(ownerHost)) continue;
      const projectId = tab.terminal.project_id;
      const key = JSON.stringify([ownerHost, projectId]);
      const group = groups.get(key) ?? {
        hostId: ownerHost,
        projectId,
        ids: new Set<string>(),
      };
      group.ids.add(tab.id);
      groups.set(key, group);
    }
    setTabs((tabs) => {
      const kept = tabs.filter(
        (tab) =>
          tab.kind !== "terminal" || supportsTerminal(tab.hostId ?? hostId),
      );
      return kept.length === tabs.length ? tabs : kept;
    });
    if (!groups.size) return;
    void Promise.all(
      [...groups.values()].map(async (group) => {
        const response = await request(group.hostId, {
          method: "terminals",
          project_id: group.projectId,
        });
        if (response.kind !== "terminals")
          throw new Error("终端列表响应格式不匹配");
        return { group, terminals: response.terminals };
      }),
    )
      .then((results) => {
        if (disposed) return;
        // The conversation owns the tabs; each terminal retains its original host.
        setTabs((tabs) =>
          tabs.flatMap<Tab>((tab) => {
            if (tab.kind !== "terminal") return [tab];
            const ownerHost = tab.hostId ?? hostId;
            const result = results.find(
              (r) => r.group.hostId === ownerHost && r.group.ids.has(tab.id),
            );
            if (!result) return [tab];
            const terminal = result.terminals.find(
              (t) => t.id === tab.id && t.project_id === result.group.projectId,
            );
            if (terminal) {
              noteTerminalDirectory(
                ownerHost,
                terminal.project_id,
                tab.id,
                tab.terminal.cwd,
                terminal.cwd,
              );
            }
            return terminal ? [{ ...tab, terminal }] : [];
          }),
        );
      })
      .catch((e) => {
        if (!disposed) setError(message(e));
      });
    return () => {
      disposed = true;
    };
  }, [selected, connected, hostId, project?.id, revision]);
  useEffect(() => {
    if (!active) {
      setMenu(false);
      setSideMenuOpen(false);
      setDirMenuOpen(false);
    }
  }, [active]);
  useEffect(() => {
    setSideMenuOpen(false);
    setDirMenuOpen(false);
  }, [hostId, sessionId, current, conversationActive]);

  async function spawnTerminalTab(
    targetHostId: string,
    targetHostName: string,
    targetProject: Project,
    options?: {
      explicitCwd?: string;
      omitSessionContext?: boolean;
      sessionId?: string;
    },
  ) {
    setBusy(true);
    setError("");
    setErrorToken((v) => v + 1);
    const contextSessionId =
      options?.sessionId ??
      (!conversationActive
        ? (() => {
            const currentTab = tabs.find((tab) => tab.id === current);
            if (currentTab?.kind === "sideChat") {
              return sideChatId(currentTab.id);
            }
            if (currentTab?.kind === "terminal" && currentTab.sessionId) {
              return currentTab.sessionId;
            }
            return sessionId;
          })()
        : sessionId);
    const targetSessionId = options?.omitSessionContext
      ? undefined
      : contextSessionId;
    const terminalId = crypto.randomUUID();
    update((state) => ({
      tabs: [
        ...state.tabs,
        {
          id: terminalId,
          kind: "terminal",
          hostId: targetHostId,
          hostName: targetHostName,
          project: targetProject,
          ...(contextSessionId ? { sessionId: contextSessionId } : {}),
          terminal: {
            id: terminalId,
            project_id: targetProject.id,
            title: "终端",
            exited: false,
            exit_code: null,
            ...(options?.explicitCwd ? { cwd: options.explicitCwd } : {}),
          },
        },
      ],
      current: terminalId,
      conversationActive: false,
    }));
    try {
      const selectedRepo = options?.omitSessionContext
        ? undefined
        : normalizeGitRepoPath(
            getSelectedGitRepository(targetHostId, targetProject),
          );
      const response = await request(targetHostId, {
        method: "create_terminal",
        project_id: targetProject.id,
        terminal_id: terminalId,
        cols: 80,
        rows: 24,
        ...(targetSessionId ? { session_id: targetSessionId } : {}),
        ...(selectedRepo ? { repo_path: selectedRepo } : {}),
        ...(options?.explicitCwd ? { cwd: options.explicitCwd } : {}),
      });
      if (response.kind !== "terminal") throw new Error("无法创建终端");
      noteTerminalDirectory(
        targetHostId,
        targetProject.id,
        terminalId,
        undefined,
        response.terminal.cwd,
      );
      if (options?.explicitCwd) {
        const canonicalizeMacSystemAlias = (p: string) =>
          p.replace(/^\/private(?=\/(?:tmp|var|etc)(?:\/|$))/, "");
        const requestedDir = canonicalizeMacSystemAlias(
          normalizeTerminalPath(options.explicitCwd) ?? "",
        );
        const actualDir = canonicalizeMacSystemAlias(
          normalizeTerminalPath(response.terminal.cwd) ?? "",
        );
        if (!actualDir || actualDir !== requestedDir) {
          setError(
            response.terminal.cwd
              ? `当前 Host 未切换到目标目录 ${options.explicitCwd}（实际目录：${response.terminal.cwd}）。请升级远程 Server 或手动执行 cd。`
              : `当前 Host 暂不支持指定终端初始目录，目标目录 ${options.explicitCwd} 未生效。请升级远程 Server 或手动执行 cd。`,
          );
        }
      }
      if (
        !options?.explicitCwd &&
        !options?.omitSessionContext &&
        response.terminal.cwd &&
        normalizeTerminalPath(response.terminal.cwd) !==
          normalizeTerminalPath(targetProject.path)
      ) {
        const workdirScope = JSON.stringify([
          targetHostId,
          targetProject.id,
          contextSessionId ?? "",
        ]);
        setResolvedWorkdirs((prev) => ({
          ...prev,
          [workdirScope]: {
            projectCwd: prev[workdirScope]?.projectCwd ?? targetProject.path,
            agentCwd: response.terminal.cwd,
          },
        }));
      }
      setTabs((tabs) =>
        tabs.map((tab) =>
          tab.id === terminalId
            ? { ...tab, kind: "terminal", terminal: response.terminal }
            : tab,
        ),
      );
    } catch (e) {
      setError(message(e));
      // Recover a creation whose reply was lost by listing, never blindly respawn.
      refresh((v) => v + 1);
    } finally {
      setBusy(false);
    }
  }

  async function add(kind: Kind) {
    setMenu(false);
    setError("");
    if (kind === "terminal" && !supportsTerminal(hostId)) {
      setError("此 Host 暂不支持终端");
      return;
    }
    if (kind === "sideChat") {
      openSideChatTab(workspaceId, crypto.randomUUID(), true);
      return;
    }
    if (kind === "browser") {
      try {
        openBrowser(workspaceId);
      } catch (e) {
        setError(message(e));
      }
      return;
    }
    if (!project) return;
    if (kind !== "terminal") {
      setTabs((tabs) =>
        tabs.some((t) => t.id === kind)
          ? tabs
          : [...tabs, { id: kind, kind, hostId, hostName, project }],
      );
      select(kind);
      return;
    }
    await spawnTerminalTab(hostId, hostName, project);
  }
  async function remove(tab: Tab) {
    if (removing.current.has(tab.id)) return;
    removing.current.add(tab.id);
    setBusy(true);
    setError("");
    setErrorToken((v) => v + 1);
    try {
      if (tab.kind === "terminal") {
        await request(tab.hostId ?? hostId, {
          method: "close_terminal",
          terminal_id: tab.id,
        });
        terminalHandles.current.delete(tab.id);
        previousCwds.current.delete(tab.id);
      }
      if (tab.kind === "sideChat") {
        if (!closeSideChat) throw new Error("无法关闭侧边聊天");
        await closeSideChat(tab.id);
      }
      setTabs((tabs) => tabs.filter((t) => t.id !== tab.id));
    } catch (e) {
      setError(message(e));
    } finally {
      removing.current.delete(tab.id);
      setBusy(removing.current.size > 0);
    }
  }
  const sideTabs = tabs.filter((tab) => tab.kind === "sideChat");
  const activeSideTab = !conversationActive
    ? tabs.find(
        (tab): tab is SideTab => tab.kind === "sideChat" && tab.id === current,
      )
    : undefined;
  const activeTerminalTab = !conversationActive
    ? tabs.find(
        (tab): tab is TerminalTab =>
          tab.kind === "terminal" && tab.id === current,
      )
    : undefined;
  const activeTerminalHostId = activeTerminalTab
    ? (activeTerminalTab.hostId ?? hostId)
    : hostId;
  const activeTerminalPathSyntax =
    hostPathSyntax?.(activeTerminalHostId) ?? "posix";
  const activeTerminalHostName = activeTerminalTab
    ? (activeTerminalTab.hostName ?? hostName)
    : hostName;
  const activeTerminalProject = activeTerminalTab
    ? activeTerminalTab.project &&
      activeTerminalHostId === hostId &&
      project?.id === activeTerminalTab.project.id
      ? project
      : (activeTerminalTab.project ?? project)
    : undefined;
  const activeTerminalSessionId = activeTerminalTab
    ? (activeTerminalTab.sessionId ?? sessionId)
    : sessionId;
  const activeWorkdirScope = activeTerminalProject
    ? JSON.stringify([
        activeTerminalHostId,
        activeTerminalProject.id,
        activeTerminalSessionId ?? "",
      ])
    : "";

  async function refreshTerminalSnapshot(
    ownerHost: string,
    projectId: string,
    terminalId: string,
  ): Promise<TerminalInfo | undefined> {
    try {
      const res = await request(ownerHost, {
        method: "terminals",
        project_id: projectId,
      });
      if (!res || res.kind !== "terminals") return undefined;
      const byId = new Map(res.terminals.map((item) => [item.id, item]));
      setTabs((prev) =>
        prev.map((item) => {
          if (item.kind !== "terminal" || (item.hostId ?? hostId) !== ownerHost)
            return item;
          const fresh = byId.get(item.id);
          return fresh ? { ...item, terminal: fresh } : item;
        }),
      );
      return byId.get(terminalId);
    } catch {
      return undefined;
    }
  }

  useEffect(() => {
    if (
      !dirMenuOpen ||
      !connected ||
      !activeTerminalTab ||
      !activeTerminalProject
    )
      return;
    let disposed = false;
    void refreshTerminalSnapshot(
      activeTerminalHostId,
      activeTerminalProject.id,
      activeTerminalTab.id,
    );
    const selectedRepo = normalizeGitRepoPath(
      getSelectedGitRepository(activeTerminalHostId, activeTerminalProject),
    );
    void request(activeTerminalHostId, {
      method: "terminal_workdir",
      project_id: activeTerminalProject.id,
      ...(activeTerminalSessionId
        ? { session_id: activeTerminalSessionId }
        : {}),
      ...(selectedRepo ? { repo_path: selectedRepo } : {}),
    })
      .then((res) => {
        if (disposed || !res || res.kind !== "terminal_workdir") return;
        setResolvedWorkdirs((prev) => ({
          ...prev,
          [activeWorkdirScope]: {
            projectCwd: res.project_cwd,
            agentCwd: res.agent_cwd,
          },
        }));
      })
      .catch(() => {
        // Older remote servers without `terminal_workdir` fall back gracefully.
      });
    return () => {
      disposed = true;
    };
  }, [
    dirMenuOpen,
    connected,
    activeTerminalHostId,
    activeTerminalProject,
    activeTerminalTab?.id,
    activeWorkdirScope,
    activeTerminalSessionId,
    lastTurnVersion,
  ]);

  async function writeIdleTerminalCommand(
    tab: TerminalTab,
    rawCommand: string,
  ): Promise<"sent" | "busy" | "failed"> {
    const ownerHost = tab.hostId ?? hostId;
    const bytes = Array.from(new TextEncoder().encode(rawCommand));
    try {
      await request(ownerHost, {
        method: "write_terminal",
        terminal_id: tab.id,
        data: bytes,
        only_if_idle: true,
      });
      terminalHandles.current.get(tab.id)?.focus();
      return "sent";
    } catch (e) {
      const detail = message(e);
      if (detail.includes("TERMINAL_FOREGROUND_BUSY:")) {
        return "busy";
      }
      setError(detail);
      return "failed";
    }
  }

  async function selectTerminalDirectory(
    tab: TerminalTab,
    targetProject: Project,
    targetPath: string,
    options?: { forceRoot?: boolean },
  ) {
    if (busy || !normalizeTerminalPath(targetPath)) return;
    const ownerHost = tab.hostId ?? hostId;
    const ownerHostName = tab.hostName ?? hostName;
    const tabSessionId = tab.sessionId ?? sessionId;
    setDirMenuOpen(false);
    if (tab.terminal.foreground_busy === true) {
      await spawnTerminalTab(ownerHost, ownerHostName, targetProject, {
        explicitCwd: targetPath,
        omitSessionContext: options?.forceRoot,
        sessionId: tabSessionId,
      });
      return;
    }
    const liveTerminal = await refreshTerminalSnapshot(
      ownerHost,
      targetProject.id,
      tab.id,
    );
    const latestTab = readWorkspace(workspaceId).tabs.find(
      (item): item is TerminalTab =>
        item.kind === "terminal" && item.id === tab.id,
    );
    if (
      !liveTerminal ||
      liveTerminal.exited ||
      liveTerminal.foreground_busy !== false ||
      latestTab?.terminal.foreground_busy === true
    ) {
      await spawnTerminalTab(ownerHost, ownerHostName, targetProject, {
        explicitCwd: targetPath,
        omitSessionContext: options?.forceRoot,
        sessionId: tabSessionId,
      });
      return;
    }
    const outcome = await writeIdleTerminalCommand(
      tab,
      shellCdCommand(targetPath, activeTerminalPathSyntax),
    );
    if (outcome === "busy") {
      await spawnTerminalTab(ownerHost, ownerHostName, targetProject, {
        explicitCwd: targetPath,
        omitSessionContext: options?.forceRoot,
        sessionId: tabSessionId,
      });
      return;
    }
    if (outcome === "sent") {
      noteTerminalDirectory(
        ownerHost,
        targetProject.id,
        tab.id,
        liveTerminal.cwd ?? tab.terminal.cwd,
        targetPath,
      );
      bumpDirHistory((v) => v + 1);
    }
  }

  async function returnToPreviousTerminalDirectory(
    tab: TerminalTab,
    targetProject: Project,
  ) {
    if (busy) return;
    const ownerHost = tab.hostId ?? hostId;
    const ownerHostName = tab.hostName ?? hostName;
    const tabSessionId = tab.sessionId ?? sessionId;
    const prevPath = previousCwds.current.get(tab.id);
    if (activeTerminalPathSyntax === "windows") {
      if (prevPath) await selectTerminalDirectory(tab, targetProject, prevPath);
      return;
    }
    setDirMenuOpen(false);
    if (tab.terminal.foreground_busy === true) {
      if (prevPath) {
        await spawnTerminalTab(ownerHost, ownerHostName, targetProject, {
          explicitCwd: prevPath,
          sessionId: tabSessionId,
        });
      }
      return;
    }
    const liveTerminal = await refreshTerminalSnapshot(
      ownerHost,
      targetProject.id,
      tab.id,
    );
    const latestTab = readWorkspace(workspaceId).tabs.find(
      (item): item is TerminalTab =>
        item.kind === "terminal" && item.id === tab.id,
    );
    if (
      !liveTerminal ||
      liveTerminal.exited ||
      liveTerminal.foreground_busy !== false ||
      latestTab?.terminal.foreground_busy === true
    ) {
      if (prevPath) {
        await spawnTerminalTab(ownerHost, ownerHostName, targetProject, {
          explicitCwd: prevPath,
          sessionId: tabSessionId,
        });
      }
      return;
    }
    const outcome = await writeIdleTerminalCommand(
      tab,
      shellCdPreviousCommand(),
    );
    if (outcome === "busy") {
      if (prevPath) {
        await spawnTerminalTab(ownerHost, ownerHostName, targetProject, {
          explicitCwd: prevPath,
          sessionId: tabSessionId,
        });
      }
      return;
    }
    if (outcome === "sent" && prevPath) {
      noteTerminalDirectory(
        ownerHost,
        targetProject.id,
        tab.id,
        liveTerminal.cwd ?? tab.terminal.cwd,
        prevPath,
      );
      bumpDirHistory((v) => v + 1);
    }
  }

  const resolvedWorkdir = activeWorkdirScope
    ? resolvedWorkdirs[activeWorkdirScope]
    : undefined;
  const menuProjectCwd = activeTerminalProject
    ? trimTrailingSlash(
        resolvedWorkdir?.projectCwd ?? activeTerminalProject.path,
      )
    : "";
  const menuAgentCwd = normalizeTerminalPath(resolvedWorkdir?.agentCwd);
  const showMenuAgentAnchor =
    !!menuAgentCwd && !!menuProjectCwd && menuAgentCwd !== menuProjectCwd;
  const menuLiveCwd = normalizeTerminalPath(activeTerminalTab?.terminal.cwd);
  const menuPrevCwd = activeTerminalTab
    ? previousCwds.current.get(activeTerminalTab.id)
    : undefined;
  // Reference `dirHistoryVersion` so updates to localStorage re-read immediately.
  const menuRecentDirs =
    activeTerminalProject && dirHistoryVersion >= 0
      ? readTerminalRecentDirectories(
          activeTerminalHostId,
          activeTerminalProject.id,
          [menuProjectCwd, showMenuAgentAnchor ? menuAgentCwd : undefined],
        )
      : [];
  const options: WorkspaceOption[] = workspaceKinds
    .filter((kind) => kind !== "sideChat" || canOpenSideChat)
    .map((kind) => ({
      kind,
      disabled:
        busy ||
        (kind !== "browser" && kind !== "sideChat" && (!connected || !project)),
    }));
  const title = (tab: Tab) =>
    tab.kind === "sideChat"
      ? tab.title?.trim() && tab.title.trim() !== labels.sideChat
        ? tab.title.trim()
        : sideTabs.length > 1
          ? `${labels.sideChat} ${sideTabs.indexOf(tab) + 1}`
          : labels.sideChat
      : tab.kind === "artifact"
        ? tab.name
        : tab.kind === "terminal"
          ? (() => {
              const tabProject =
                tab.project &&
                (tab.hostId ?? hostId) === hostId &&
                project?.id === tab.project.id
                  ? project
                  : (tab.project ?? project);
              const badge = terminalDirectoryBadge(
                tabProject?.path,
                tab.terminal.cwd,
              );
              return badge
                ? `${tab.terminal.title} (${badge}) · ${tab.hostName ?? hostName}`
                : `${tab.terminal.title} · ${tab.hostName ?? hostName}`;
            })()
          : tab.kind === "turnChanges" || tab.kind === "browser"
            ? tab.title
            : labels[tab.kind];
  return (
    <div
      className={`workspace-page${tabs.length ? "" : " empty"}`}
      hidden={!selected}
    >
      <header data-tauri-drag-region="deep">
        {expanded && statusCenter}
        {expanded && !sidebarOpen && toggleSidebar && (
          <>
            <SidebarToggle toggle={toggleSidebar} />
            <span className="titlebar-divider" aria-hidden="true" />
          </>
        )}
        <div
          ref={tablist}
          className="workspace-tabs"
          role="tablist"
          aria-label="工作区标签"
        >
          {expanded && selected && (
            <ConversationTab
              title={conversationTitle}
              active={conversationActive}
              select={selectConversation}
              onKeyDown={navigateTabs}
            />
          )}
          {tabs.map((tab) => {
            const Icon = icons[tab.kind];
            return (
              <div
                key={tab.id}
                className={`workspace-tab${!conversationActive && current === tab.id ? " active" : ""}`}
              >
                <button
                  data-task-info={tab.kind === "taskInfo" ? "true" : undefined}
                  role="tab"
                  id={`tab-${tabPrefix}-${tab.id}`}
                  aria-selected={!conversationActive && current === tab.id}
                  aria-controls={`pane-${tabPrefix}-${tab.id}`}
                  tabIndex={!conversationActive && current === tab.id ? 0 : -1}
                  title={
                    tab.kind === "terminal" && tab.terminal.cwd
                      ? `${title(tab)}\n${tab.terminal.cwd}`
                      : title(tab)
                  }
                  onClick={(event) => {
                    select(tab.id);
                    if (tab.kind === "sideChat" && event.detail > 0) {
                      const targetSideId = sideChatId(tab.id);
                      if (targetSideId) {
                        requestSideChatFocus(workspaceId, targetSideId);
                      }
                    }
                  }}
                  onKeyDown={navigateTabs}
                >
                  {tab.kind === "browser" ? (
                    <SiteIcon url={tab.url} />
                  ) : (
                    <Icon size={16} />
                  )}
                  <span>{title(tab)}</span>
                </button>
                <button
                  className="tab-close icon-button"
                  aria-label={`关闭${title(tab)}`}
                  title={
                    tab.kind === "terminal"
                      ? "关闭终端并结束其中的进程"
                      : "关闭标签"
                  }
                  disabled={busy || (tab.kind === "terminal" && !connected)}
                  onClick={() => void remove(tab)}
                >
                  <X size={13} />
                </button>
              </div>
            );
          })}
        </div>
        {(expanded || tabs.length > 0 || canOpenSideChat) && (
          <IconButton
            ref={trigger}
            size="sm"
            active={menu}
            className="workspace-add"
            label="添加工作区标签"
            title="添加标签"
            aria-haspopup="menu"
            aria-expanded={menu}
            disabled={busy}
            onClick={() => setMenu((v) => !v)}
          >
            <Plus size={16} />
          </IconButton>
        )}
        <div className="workspace-header-space" data-tauri-drag-region />
        {canOpenSideChat && sessionId && activeSideTab && (
          <>
            <IconButton
              ref={sideMenuTrigger}
              size="sm"
              active={sideMenuOpen}
              className="panel-toggle"
              label="侧边聊天操作"
              title="侧边聊天操作"
              aria-haspopup="menu"
              aria-expanded={sideMenuOpen}
              disabled={busy}
              onClick={() => setSideMenuOpen((value) => !value)}
            >
              <MoreHorizontal size={15.5} aria-hidden="true" />
            </IconButton>
            <SideChatHistoryButton
              key={JSON.stringify(["side-chat-history", hostId, sessionId])}
              hostId={hostId}
              parentId={sessionId}
              currentId={sideChatId(current)}
              onOpen={(id, tabTitle, customTitle) =>
                openSideChatTab(workspaceId, id, false, tabTitle, customTitle)
              }
            />
          </>
        )}
        {activeTerminalTab && activeTerminalProject && (
          <button
            ref={dirMenuTrigger}
            type="button"
            className="terminal-dir-trigger"
            data-active={dirMenuOpen ? "true" : undefined}
            aria-label="切换终端目录"
            aria-haspopup="menu"
            aria-expanded={dirMenuOpen}
            title={
              activeTerminalTab.terminal.cwd
                ? `切换终端目录（当前：${activeTerminalTab.terminal.cwd}）`
                : "切换终端目录"
            }
            disabled={busy || !connected}
            onClick={() => setDirMenuOpen((v) => !v)}
          >
            <FolderOpen size={14} aria-hidden="true" />
            <span className="terminal-dir-trigger-label">
              {terminalDirectoryShortLabel(
                activeTerminalProject.path,
                activeTerminalTab.terminal.cwd,
              )}
            </span>
            <ChevronDown
              size={12.5}
              className="terminal-dir-trigger-chevron"
              aria-hidden="true"
            />
          </button>
        )}
        {expanded && !activeSideTab && conversationActions}
        {expanded && overview}
        {expanded && <span className="titlebar-divider" aria-hidden="true" />}
        {!expanded && (
          <IconButton
            size="sm"
            label="展开工作区到主区域"
            title="展开"
            onClick={expand}
          >
            <Maximize2 size={14.5} />
          </IconButton>
        )}
        <IconButton
          size="sm"
          title={expanded ? "分离右侧栏" : "收起工作区"}
          label={expanded ? "分离右侧栏" : "收起工作区"}
          onClick={close}
        >
          <PanelRight size={15.5} />
        </IconButton>
        {active && <WindowControls />}
      </header>
      {menu && trigger.current && (
        <AddMenu
          trigger={trigger.current}
          options={options}
          close={(restoreFocus = true) => {
            setMenu(false);
            if (restoreFocus) trigger.current?.focus();
          }}
          choose={(kind) => void add(kind)}
        />
      )}
      {dirMenuOpen && activeTerminalTab && activeTerminalProject && (
        <Popover
          open
          anchorRef={dirMenuTrigger}
          align="end"
          minWidth={312}
          role="menu"
          label="切换终端目录"
          className="terminal-dir-popover"
          onContextMenu={(event) => event.preventDefault()}
          onClose={(restoreFocus = true) => {
            setDirMenuOpen(false);
            if (restoreFocus) dirMenuTrigger.current?.focus();
          }}
        >
          {activeTerminalTab.terminal.foreground_busy !== false && (
            <div className="terminal-dir-busy-hint">
              {activeTerminalTab.terminal.foreground_busy
                ? "当前终端正在运行命令，点击目录将自动新建终端标签"
                : "当前终端空闲状态待确认，点击目录将自动新建终端标签"}
            </div>
          )}
          <div className="terminal-dir-row">
            <button
              type="button"
              role="menuitem"
              className="terminal-dir-jump"
              onClick={() =>
                void selectTerminalDirectory(
                  activeTerminalTab,
                  activeTerminalProject,
                  menuProjectCwd,
                  { forceRoot: true },
                )
              }
            >
              <Folder
                size={14}
                className="terminal-dir-jump-icon"
                aria-hidden="true"
              />
              <span className="terminal-dir-jump-body">
                <span className="terminal-dir-jump-title-row">
                  <span className="terminal-dir-jump-title">工作区主目录</span>
                  <span className="terminal-dir-jump-short">
                    {pathBasename(menuProjectCwd)}
                  </span>
                  {menuLiveCwd === menuProjectCwd && (
                    <span className="terminal-dir-current-pill">当前所在</span>
                  )}
                </span>
                <span className="terminal-dir-jump-path">{menuProjectCwd}</span>
              </span>
            </button>
            <IconButton
              size="xs"
              label="在工作区主目录新建终端"
              title="在此目录新建终端标签"
              onClick={() => {
                setDirMenuOpen(false);
                void spawnTerminalTab(
                  activeTerminalHostId,
                  activeTerminalHostName,
                  activeTerminalProject,
                  { explicitCwd: menuProjectCwd, omitSessionContext: true },
                );
              }}
            >
              <Plus size={13.5} />
            </IconButton>
          </div>
          {showMenuAgentAnchor && menuAgentCwd && (
            <div className="terminal-dir-row">
              <button
                type="button"
                role="menuitem"
                className="terminal-dir-jump"
                onClick={() =>
                  void selectTerminalDirectory(
                    activeTerminalTab,
                    activeTerminalProject,
                    menuAgentCwd,
                  )
                }
              >
                <Bot
                  size={14}
                  className="terminal-dir-jump-icon"
                  aria-hidden="true"
                />
                <span className="terminal-dir-jump-body">
                  <span className="terminal-dir-jump-title-row">
                    <span className="terminal-dir-jump-title">
                      Agent 工作目录
                    </span>
                    <span className="terminal-dir-jump-short">
                      {terminalDirectoryBadge(menuProjectCwd, menuAgentCwd) ??
                        pathBasename(menuAgentCwd)}
                    </span>
                    {menuLiveCwd === menuAgentCwd && (
                      <span className="terminal-dir-current-pill">
                        当前所在
                      </span>
                    )}
                  </span>
                  <span className="terminal-dir-jump-path">
                    {formatTerminalDirectorySubtitle(
                      menuProjectCwd,
                      menuAgentCwd,
                    )}
                  </span>
                </span>
              </button>
              <IconButton
                size="xs"
                label="在 Agent 工作目录新建终端"
                title="在此目录新建终端标签"
                onClick={() => {
                  setDirMenuOpen(false);
                  void spawnTerminalTab(
                    activeTerminalHostId,
                    activeTerminalHostName,
                    activeTerminalProject,
                    { explicitCwd: menuAgentCwd },
                  );
                }}
              >
                <Plus size={13.5} />
              </IconButton>
            </div>
          )}
          {menuRecentDirs.length > 0 && (
            <>
              <div className="terminal-dir-divider" aria-hidden="true" />
              <div className="terminal-dir-section-header">
                <span>最近目录 · {menuRecentDirs.length}</span>
                <button
                  type="button"
                  className="terminal-dir-clear"
                  aria-label="清空最近目录"
                  onClick={() => {
                    clearTerminalDirectoryHistory(
                      activeTerminalHostId,
                      activeTerminalProject.id,
                    );
                    bumpDirHistory((v) => v + 1);
                  }}
                >
                  清空
                </button>
              </div>
              <div className="terminal-dir-recent-list">
                {menuRecentDirs.map((dir) => {
                  const shortName =
                    terminalDirectoryBadge(menuProjectCwd, dir) ??
                    pathBasename(dir);
                  return (
                    <div key={dir} className="terminal-dir-row">
                      <button
                        type="button"
                        role="menuitem"
                        className="terminal-dir-jump"
                        onClick={() =>
                          void selectTerminalDirectory(
                            activeTerminalTab,
                            activeTerminalProject,
                            dir,
                          )
                        }
                      >
                        <History
                          size={13.5}
                          className="terminal-dir-jump-icon"
                          aria-hidden="true"
                        />
                        <span className="terminal-dir-jump-body">
                          <span className="terminal-dir-jump-title-row">
                            <span className="terminal-dir-jump-title">
                              {shortName}
                            </span>
                            {menuLiveCwd === dir && (
                              <span className="terminal-dir-current-pill">
                                当前所在
                              </span>
                            )}
                          </span>
                          <span className="terminal-dir-jump-path">
                            {formatTerminalDirectorySubtitle(
                              menuProjectCwd,
                              dir,
                            )}
                          </span>
                        </span>
                      </button>
                      <IconButton
                        size="xs"
                        label={`在 ${shortName} 新建终端`}
                        title="在此目录新建终端标签"
                        onClick={() => {
                          setDirMenuOpen(false);
                          void spawnTerminalTab(
                            activeTerminalHostId,
                            activeTerminalHostName,
                            activeTerminalProject,
                            { explicitCwd: dir },
                          );
                        }}
                      >
                        <Plus size={13.5} />
                      </IconButton>
                    </div>
                  );
                })}
              </div>
            </>
          )}
          {((activeTerminalPathSyntax === "posix" &&
            activeTerminalTab.terminal.foreground_busy === false) ||
            !!menuPrevCwd) && (
            <>
              <div className="terminal-dir-divider" aria-hidden="true" />
              <button
                type="button"
                role="menuitem"
                className="terminal-dir-back"
                onClick={() =>
                  void returnToPreviousTerminalDirectory(
                    activeTerminalTab,
                    activeTerminalProject,
                  )
                }
              >
                <span className="terminal-dir-back-main">
                  <CornerUpLeft
                    size={13.5}
                    className="terminal-dir-jump-icon"
                    aria-hidden="true"
                  />
                  <span>返回上一目录</span>
                  {activeTerminalPathSyntax === "posix" && (
                    <code className="terminal-dir-code">cd -</code>
                  )}
                </span>
                {menuPrevCwd && (
                  <span className="terminal-dir-back-target">
                    {terminalDirectoryShortLabel(menuProjectCwd, menuPrevCwd)}
                  </span>
                )}
              </button>
            </>
          )}
        </Popover>
      )}
      {sideMenuOpen && activeSideTab && (
        <Popover
          open
          anchorRef={sideMenuTrigger}
          align="end"
          minWidth={184}
          role="menu"
          label="侧边聊天操作"
          className="session-context-menu"
          onContextMenu={(event) => event.preventDefault()}
          onClose={(restoreFocus = true) => {
            setSideMenuOpen(false);
            if (restoreFocus) sideMenuTrigger.current?.focus();
          }}
        >
          <MenuRow
            role="menuitem"
            disabled={busy || (!activeSideTab.draft && !connected)}
            leading={<Pencil size={15} />}
            onClick={() => {
              const target = activeSideTab;
              setSideMenuOpen(false);
              setRenamingSideTab(target);
            }}
          >
            重命名
          </MenuRow>
        </Popover>
      )}
      {renamingSideTab && (
        <SideChatRenameDialog
          open
          initialTitle={renamingSideTab.title?.trim() ?? ""}
          onClose={() => setRenamingSideTab(null)}
          onSave={async (nextTitle) => {
            const targetSideId = sideChatId(renamingSideTab.id);
            if (!targetSideId) throw new Error("侧边聊天 ID 无效");
            const latest = readWorkspace(workspaceId).tabs.find(
              (tab): tab is SideTab =>
                tab.kind === "sideChat" && tab.id === renamingSideTab.id,
            );
            if (latest?.draft ?? renamingSideTab.draft) {
              setSideChatTitle(workspaceId, targetSideId, nextTitle, true);
              return;
            }
            const response = await request(hostId, {
              method: "rename_session",
              session_id: targetSideId,
              title: nextTitle,
            });
            if (
              response.kind !== "session" ||
              response.session.id !== targetSideId
            )
              throw new Error("无法修改侧边聊天标题");
            setSideChatTitle(
              workspaceId,
              targetSideId,
              response.session.title,
              true,
            );
            if (sessionId) {
              publishSideChatSession(hostId, sessionId, response.session);
            }
          }}
        />
      )}
      {tabs.map((tab) => {
        const tabHostId = tab.hostId ?? hostId;
        const tabProject =
          tab.project && tabHostId === hostId && project?.id === tab.project.id
            ? project
            : (tab.project ?? project);
        return (
          <section
            key={tab.id}
            id={`pane-${tabPrefix}-${tab.id}`}
            role="tabpanel"
            aria-labelledby={`tab-${tabPrefix}-${tab.id}`}
            className="workspace-pane"
            hidden={conversationActive || current !== tab.id}
          >
            {["files", "diff", "turnChanges"].includes(tab.kind) &&
            !tabProject ? (
              <div className="workspace-empty">选择项目后打开此标签。</div>
            ) : tab.kind === "sideChat" ? (
              renderSideChat?.(
                tab,
                active && !conversationActive && current === tab.id && !busy,
              )
            ) : tab.kind === "taskInfo" ? (
              taskInfo
            ) : tab.kind === "browser" ? (
              <BrowserPane
                workspaceId={workspaceId}
                tab={tab}
                active={
                  active && !conversationActive && current === tab.id && !menu
                }
              />
            ) : tab.kind === "terminal" ? (
              <TerminalPane
                hostId={tabHostId}
                terminal={tab.terminal}
                active={
                  active && !conversationActive && current === tab.id && !busy
                }
                connected={connected}
                onExited={() => void remove(tab)}
                registerHandle={(handle) => {
                  if (handle) terminalHandles.current.set(tab.id, handle);
                  else terminalHandles.current.delete(tab.id);
                }}
                onTerminalChange={(nextTerminal: TerminalInfo) => {
                  noteTerminalDirectory(
                    tabHostId,
                    nextTerminal.project_id,
                    tab.id,
                    tab.terminal.cwd,
                    nextTerminal.cwd,
                  );
                  setTabs((prev) =>
                    prev.map((entry) =>
                      entry.kind === "terminal" && entry.id === tab.id
                        ? { ...entry, terminal: nextTerminal }
                        : entry,
                    ),
                  );
                }}
              />
            ) : !retainRichPanes ? null : tab.kind === "artifact" ? (
              tabProject ? (
                <SourcePreview
                  hostId={tabHostId}
                  projectId={tabProject.id}
                  projectPath={tabProject.path}
                  sessionId={tab.sessionId ?? sessionId}
                  source={{
                    path: tab.path,
                    name: tab.name,
                    directory: tab.directory,
                  }}
                  active={
                    active &&
                    !conversationActive &&
                    current === tab.id &&
                    connected
                  }
                  open={(file) =>
                    openArtifact(workspaceId, file, {
                      hostId: tabHostId,
                      project: tabProject,
                      sessionId: tab.sessionId ?? sessionId,
                    })
                  }
                />
              ) : (
                <div className="workspace-empty">选择项目后查看文件产物。</div>
              )
            ) : tab.kind === "turnChanges" ? (
              <TaskChangesView
                hostId={hostId}
                project={tabProject!}
                sessionId={tab.sessionId}
                requestId={tab.requestId}
                initialPath={tab.file}
                active={
                  active &&
                  !conversationActive &&
                  current === tab.id &&
                  connected
                }
              />
            ) : tab.kind === "diff" ? (
              <ChangesView
                key={tab.requestId ?? "git"}
                requestId={tab.requestId}
                snapshotAt={tab.snapshotAt}
                initialPath={tab.file}
                sessionId={tab.snapshotSessionId ?? sessionId}
                lastTurnVersion={lastTurnVersion}
                hostId={tabHostId}
                project={tabProject!}
                active={
                  active &&
                  !conversationActive &&
                  current === tab.id &&
                  connected
                }
              />
            ) : tab.kind === "subagents" ? (
              <SubagentsPanel
                taskId={tab.taskId}
                hostId={hostId}
                sessionId={sessionId}
                projectId={project?.id}
                projectPath={project?.path}
                parentEvents={parentEvents}
                openFile={openFile}
                connected={connected}
                active={
                  active &&
                  !conversationActive &&
                  current === tab.id &&
                  connected
                }
                onOpen={(task) => openSubagent(workspaceId, task)}
                state={
                  subagents ?? {
                    tasks: [],
                    loading: false,
                    error: "",
                    truncated: false,
                  }
                }
              />
            ) : (
              <WorkspaceFiles
                hostId={tabHostId}
                project={tabProject!}
                tab={tab.kind}
                reference={tab.reference}
                sessionId={tab.sessionId ?? sessionId}
                path={tab.path ?? ""}
                file={tab.file ?? ""}
                markdownPreviewRequest={tab.markdownPreviewRequest}
                clearMarkdownPreviewRequest={() =>
                  setTabs((tabs) =>
                    tabs.map((t) => {
                      if (
                        t.id !== tab.id ||
                        t.kind !== "files" ||
                        t.markdownPreviewRequest === undefined
                      )
                        return t;
                      const { markdownPreviewRequest: _, ...clean } = t;
                      return clean;
                    }),
                  )
                }
                navigate={(value) =>
                  setTabs((tabs) =>
                    tabs.map((t) => {
                      if (t.id !== tab.id) return t;
                      if (t.kind !== "files") return { ...t, ...value };
                      const { markdownPreviewRequest: _, ...clean } = t;
                      return { ...clean, ...value };
                    }),
                  )
                }
                active={
                  active &&
                  !conversationActive &&
                  current === tab.id &&
                  connected
                }
              />
            )}
          </section>
        );
      })}
      {!tabs.length && !conversationActive && (
        <div className="workspace-empty" aria-label="工作区入口">
          <CardList className="workspace-launchers">
            {options.map(({ kind, disabled }) => {
              const Icon = icons[kind];
              return (
                <NavRow
                  key={kind}
                  disabled={disabled}
                  icon={<Icon size={15.5} />}
                  trailing={<ChevronRight size={13.5} />}
                  onClick={() => void add(kind)}
                >
                  {labels[kind]}
                </NavRow>
              );
            })}
          </CardList>
        </div>
      )}
    </div>
  );
});

function AddMenu({
  trigger,
  options,
  close,
  choose,
}: {
  trigger: HTMLButtonElement;
  options: WorkspaceOption[];
  close: (restoreFocus?: boolean) => void;
  choose: (kind: Kind) => void;
}) {
  const triggerRef = useRef<HTMLElement>(trigger);
  triggerRef.current = trigger;

  return (
    <Popover
      open
      anchorRef={triggerRef}
      minWidth={196}
      role="menu"
      label="添加工作区标签"
      className="workspace-add-menu"
      restoreFocusOnEscape={false}
      onClose={(restoreFocus = true) => close(restoreFocus)}
    >
      {options.map(({ kind, disabled }) => {
        const Icon = icons[kind];
        return (
          <MenuRow
            key={kind}
            role="menuitem"
            disabled={disabled}
            leading={<Icon size={15.5} />}
            onClick={() => choose(kind)}
          >
            {labels[kind]}
          </MenuRow>
        );
      })}
    </Popover>
  );
}
