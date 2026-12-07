import { shortcutLabel } from "./shortcutLabel";
import { LinkHandling } from "./LinkHandling";
import { SessionMentionsProvider } from "./SessionMentions";
import { TaskInfo } from "./TaskInfo";
import { TaskOverview } from "./TaskOverview";
import { useAppLifecycle } from "./appLifecycle";
import { StatusCenter } from "./StatusCenter";
import { useStatusNotices, type StatusNotice } from "./statusNotices";
import { useCallback, useEffect, useRef, useState } from "react";
import { DraftStore } from "./drafts";
import { Folder, PanelRight, SquarePen } from "lucide-react";
import { request, message } from "./api";
import { closeSideChat, SideChat, sideDraftKey } from "./SideChat";
import { Conversation } from "./Conversation";
import { isMarkdownFile } from "./FileTextView";
import { supportsSideChatAgent } from "./composerActions";
import { Workspace } from "./Workspace";
import { Sidebar } from "./Sidebar";
import { SidebarToggle } from "./SidebarToggle";
import { WindowControls } from "./WindowControls";
import { SessionMenuButton } from "./SessionMenuButton";
import { useSidebarPreview } from "./useSidebarPreview";
import { SkillsPage } from "./SkillsPage";
import { SettingsPage } from "./SettingsPage";
import { HostDialogs } from "./HostDialogs";
import { SideChatRecoveryDialog } from "./SideChatRecoveryDialog";
import { SshPasswordDialog } from "./SshPasswordDialog";
import { useWorkbench } from "./useWorkbench";
import { wakeSessionPoll } from "./sessionEquality";
import { useSubagents } from "./useSubagents";
import { IconButton, SplitHandle, StageIsland, Topbar } from "./ui";
import { latestTurnChanges } from "./transcript";
import {
  openWorkspaceResource,
  openTaskInfo,
  openSideChatTab,
  sideChatId,
  openTurnChanges,
  openSubagent,
  openSubagents,
  updateWorkspace,
  CONVERSATION_MIN_WIDTH,
} from "./workspaceState";

export default function App() {
  useAppLifecycle();
  const workbench = useWorkbench();
  const skillsOpen = workbench.modal === "skills";
  const [skillsBusy, setSkillsBusy] = useState(false);
  const [mainComposerFocus, setMainComposerFocus] = useState(0);
  const openProjectFile = useCallback(
    (path: string) =>
      path.endsWith("/")
        ? openWorkspaceResource(workbench.workspaceId, "files", {
            path: path.replace(/\/+$/, ""),
            file: "",
          })
        : openWorkspaceResource(workbench.workspaceId, "files", {
            file: path,
            markdownPreview: isMarkdownFile(path),
          }),
    [workbench.workspaceId],
  );
  const drafts = useRef(new DraftStore()).current;
  const historyScope = JSON.stringify([
    workbench.hostId,
    workbench.sessionId,
    workbench.viewRevision,
  ]);
  const [readyHistoryScope, setReadyHistoryScope] = useState<string | null>(
    null,
  );
  const historyReady = useCallback(
    () => setReadyHistoryScope(historyScope),
    [historyScope],
  );
  const historyPending =
    !!workbench.sessionId &&
    (workbench.connected || workbench.connecting) &&
    (workbench.historyLoading || readyHistoryScope !== historyScope);
  const {
    hostId,
    connected,
    connecting,
    agent,
    projectId,
    events,
    error,
    setError,
    panel,
    setPanel,
    sidebarOpen,
    toggleSidebar,
    leftWidth,
    rightWidth,
    host,
    project,
    session,
    send,
    resize,
    setRetry,
  } = workbench;
  const [sidebarInteraction, setSidebarInteraction] = useState(false);
  const [statusOpen, setStatusOpen] = useState(false);
  const dialogOpen =
    !!workbench.passwordPrompt || !!workbench.standaloneSideChat;
  const sidebarPreview = useSidebarPreview({
    open: sidebarOpen,
    enabled: (!workbench.modal || skillsOpen) && !dialogOpen,
    interactionLocked: sidebarInteraction || statusOpen,
    toggle: toggleSidebar,
  });
  const merged = panel && workbench.workspace.expanded && !skillsOpen;
  const conversationHidden = merged && !workbench.workspace.conversationActive;
  const conversationVisible =
    !conversationHidden && !workbench.modal && !dialogOpen;
  const subagentWorkspaceVisible =
    workbench.workspace.visible &&
    !(workbench.workspace.expanded && workbench.workspace.conversationActive) &&
    !workbench.modal &&
    !dialogOpen &&
    workbench.workspace.tabs.some(
      (tab) =>
        tab.id === workbench.workspace.current &&
        (tab.kind === "subagents" ||
          tab.kind === "subagent" ||
          tab.kind === "taskInfo"),
    );
  const sessionBusy =
    !!session &&
    (session.status === "running" ||
      session.status === "waiting" ||
      !!session.agent_session_busy);
  const sidebarVisible = sidebarOpen || sidebarPreview.visible;
  const subagents = useSubagents(
    hostId,
    session?.id,
    connected,
    events,
    workbench.hostConnectionVersions?.[hostId] ?? 0,
    subagentWorkspaceVisible ||
      ((conversationVisible ||
        (sidebarVisible && !workbench.modal && !dialogOpen)) &&
        sessionBusy),
    workbench.serverId,
    conversationVisible,
    session,
  );
  const lastTurn = latestTurnChanges(events);
  const lastTurnVersion = lastTurn
    ? JSON.stringify([
        lastTurn.request_id,
        lastTurn.undo,
        lastTurn.interrupted,
        lastTurn.background_pending,
      ])
    : undefined;
  const showSubagents = () => openSubagents(workbench.workspaceId);
  const statusNotices = workbench.hosts.flatMap<StatusNotice>((target) => {
    const detail = workbench.hostErrors[target.id];
    if (detail)
      return [
        {
          id: `connection:${target.id}`,
          level: "error" as const,
          title: `${target.name} 暂时无法连接`,
          detail,
          action: {
            label: "重新连接",
            run: () => workbench.refreshHost(target),
          },
        },
      ];
    if (workbench.hostConnectionStatus(target.id) === "connecting")
      return [
        {
          id: `connection:${target.id}`,
          level: "info" as const,
          title: `${target.name} 正在连接`,
          detail: "连接完成后会自动刷新项目和历史。",
        },
      ];
    return [];
  });
  if (error && connected && error !== workbench.hostErrors[hostId])
    statusNotices.push({
      id: `operation:${hostId}`,
      level: "error",
      title: "操作未完成",
      detail: error,
      action: { label: "知道了", run: () => setError("") },
    });
  if (connected && agent?.available === false)
    statusNotices.push({
      id: `agent:${hostId}`,
      level: "warning",
      title: `${agent.name} 暂不可用`,
      detail: agent.detail,
      action: {
        label: "智能体设置",
        run: () => {
          workbench.setSettingsTab("agents");
          workbench.setModal("settings");
        },
      },
    });
  if (connected && subagents.error)
    statusNotices.push({
      id: `subagents:${hostId}:${session?.id}`,
      level: "warning",
      title: "子智能体记录暂不可用",
      detail: subagents.error,
      action: subagents.reload
        ? { label: "重试", run: subagents.reload }
        : undefined,
    });
  if (workbench.admissionNotice)
    statusNotices.push({
      id: `admission:${hostId}:${session?.id}`,
      level: "info",
      title: "消息此前已接收",
      detail: workbench.admissionNotice,
      action: { label: "知道了", run: workbench.dismissAdmissionNotice },
    });
  useStatusNotices(statusNotices);
  const statusCenter =
    (!workbench.modal || skillsOpen) && !dialogOpen ? (
      <StatusCenter onOpenChange={setStatusOpen} />
    ) : null;
  const collapsedStatusCenter = sidebarPreview.visible ? (
    <span className="titlebar-control-slot" aria-hidden="true" />
  ) : (
    statusCenter
  );
  useEffect(() => {
    workbench.setPredictionVisible(
      !conversationHidden &&
        !skillsOpen &&
        workbench.modal !== "settings" &&
        !workbench.standaloneSideChat,
    );
  }, [
    conversationHidden,
    skillsOpen,
    workbench.modal,
    workbench.standaloneSideChat,
    workbench.setPredictionVisible,
  ]);
  const supportsSide =
    !!session &&
    workbench.supportsSideChat &&
    supportsSideChatAgent(session.agent) &&
    (session.agent !== "claude" || workbench.supportsClaudeSideChat);
  const canOpenSide =
    supportsSide && !!session.native_id && !session.archived && connected;
  const showSide = async (text?: string, quote = false) => {
    if (!canOpenSide) return false;
    const owner = workbench.workspaceId;
    const tabs = workbench.workspace.tabs;
    const tab =
      tabs.find(
        (tab) =>
          tab.kind === "sideChat" && tab.id === workbench.workspace.current,
      ) ?? tabs.filter((tab) => tab.kind === "sideChat").at(-1);
    const sideId = (tab && sideChatId(tab.id)) ?? crypto.randomUUID();
    if (text) {
      const key = sideDraftKey(hostId, session.id, sideId);
      const draft = drafts.get(key);
      drafts.update(
        key,
        quote
          ? { quotes: [...(draft.quotes ?? []), text] }
          : { text: [draft.text, text].filter(Boolean).join("\n\n") },
      );
    }
    openSideChatTab(owner, sideId, true);
    return true;
  };
  const showSideRef = useRef(showSide);
  showSideRef.current = showSide;
  const quoteInSide = useCallback((text: string) => {
    void showSideRef.current(text, true);
  }, []);
  const addToMainChat =
    session && !session.archived
      ? (quote: string) => {
          const key = JSON.stringify([hostId, session.id]);
          const current = drafts.get(key);
          drafts.update(key, {
            quotes: [...(current.quotes ?? []), quote],
          });
          if (
            workbench.workspace.expanded &&
            !workbench.workspace.conversationActive
          ) {
            updateWorkspace(workbench.workspaceId, {
              conversationActive: true,
            });
          }
          setMainComposerFocus((value) => value + 1);
        }
      : undefined;
  const conversationActions =
    !workbench.modal && !dialogOpen ? (
      <SessionMenuButton state={workbench} />
    ) : null;
  const overview = (
    <TaskOverview
      key={workbench.workspaceId}
      hostId={hostId}
      project={project}
      connected={connected}
      subagents={subagents}
      openChanges={() => openWorkspaceResource(workbench.workspaceId, "diff")}
      openSubagents={showSubagents}
      openInfo={() => openTaskInfo(workbench.workspaceId)}
      sideChatHistory={
        canOpenSide
          ? {
              hostId,
              parentId: session.id,
              currentId: sideChatId(workbench.workspace.current),
              onOpen: (id, tabTitle) =>
                openSideChatTab(workbench.workspaceId, id, false, tabTitle),
            }
          : undefined
      }
    />
  );
  return (
    <SessionMentionsProvider workbench={workbench}>
      <LinkHandling workspaceId={workbench.workspaceId}>
        <div
          className={`app ${sidebarOpen ? "" : "sidebar-collapsed"}${panel && !skillsOpen ? " workspace-visible" : ""}${merged ? " workspace-merged" : ""}`}
          style={
            {
              "--sidebar-width": `${leftWidth}px`,
              "--conversation-min-width": `${CONVERSATION_MIN_WIDTH}px`,
              "--workspace-width": `${rightWidth}px`,
            } as React.CSSProperties
          }
        >
          <Sidebar
            state={workbench}
            subagents={subagents}
            historyPending={historyPending}
            preview={sidebarPreview}
            onInteractionChange={setSidebarInteraction}
            statusCenter={sidebarVisible ? statusCenter : null}
          />
          <SplitHandle
            label="调整侧栏宽度"
            className="resize-handle sidebar-resize"
            hidden={!sidebarOpen}
            onPointerDown={(e) => resize(e, "left")}
          />
          <StageIsland fullInset={!sidebarOpen}>
            <main
              id="conversation-panel"
              hidden={skillsOpen}
              className={`main${conversationHidden ? " conversation-hidden" : ""}`}
              role={merged ? "tabpanel" : undefined}
              aria-labelledby={
                merged ? "conversation-workspace-tab" : undefined
              }
              aria-hidden={conversationHidden || skillsOpen || undefined}
              inert={conversationHidden || skillsOpen}
            >
              <Topbar
                className="topbar"
                inert={merged}
                aria-hidden={merged || undefined}
              >
                <div className="topbar-project">
                  {!sidebarOpen && (
                    <div className="topbar-controls">
                      {!merged && collapsedStatusCenter}
                      <SidebarToggle
                        toggle={toggleSidebar}
                        preview={sidebarPreview}
                      />
                      <IconButton
                        size="sm"
                        className="panel-toggle"
                        title={shortcutLabel("新对话 (⌘ N)")}
                        label="新对话"
                        onClick={() =>
                          void workbench
                            .createSession()
                            .catch((e) => setError(message(e)))
                        }
                      >
                        <SquarePen size={15.5} />
                      </IconButton>
                    </div>
                  )}
                  {!sidebarOpen && (
                    <span className="titlebar-divider" aria-hidden="true" />
                  )}
                  <div className="topbar-title">
                    <Folder size={15.5} />
                    <strong>{project?.name ?? "工作台"}</strong>
                    <span className="topbar-slash">/</span>
                    <span>{session?.title ?? "新任务"}</span>
                  </div>
                </div>
                <div className="topbar-actions">
                  {!merged && conversationActions}
                  {overview}
                  {!panel && (
                    <>
                      <span className="titlebar-divider" aria-hidden="true" />
                      <IconButton
                        size="sm"
                        data-workspace-toggle
                        className="panel-toggle"
                        title="展开工作区"
                        label="展开工作区"
                        aria-expanded={false}
                        aria-controls="project-workspace"
                        onClick={() => setPanel(true)}
                      >
                        <PanelRight size={15.5} />
                      </IconButton>
                    </>
                  )}
                  {!merged && <WindowControls />}
                </div>
              </Topbar>
              <Conversation
                supportsUndo={workbench.hostSupportsUndo(hostId)}
                composerPrediction={workbench.composerPrediction}
                captureQueuedPredictionRetirement={
                  workbench.captureQueuedPredictionRetirement
                }
                subagents={subagents}
                openSubagent={(task) =>
                  openSubagent(workbench.workspaceId, task)
                }
                openSubagents={showSubagents}
                openSideChat={canOpenSide ? showSide : undefined}
                openBlockingSideChat={
                  workbench.openSideChatSession
                    ? (sideId) => workbench.openSideChatSession(hostId, sideId)
                    : undefined
                }
                quoteInSideChat={canOpenSide ? quoteInSide : undefined}
                focusRequest={mainComposerFocus}
                openTurnChanges={(changes, path) => {
                  if (session)
                    openTurnChanges(
                      workbench.workspaceId,
                      session.id,
                      changes.request_id,
                      changes.summary.baseline_at,
                      path,
                    );
                }}
                openFile={openProjectFile}
                openModelSettings={() => {
                  workbench.setSettingsReturnToProject(false);
                  workbench.setSettingsTab("providers");
                  workbench.setModal("settings");
                }}
                drafts={drafts}
                agent={agent}
                agents={workbench.agents}
                selectAgent={workbench.selectAgent}
                session={session}
                conversationKey={workbench.workspaceId}
                hostId={hostId}
                agentSessionState={
                  session
                    ? workbench.agentSessionState({ ...session, hostId })
                    : undefined
                }
                agentSessionError={
                  session
                    ? workbench.agentSessionTransitions[
                        JSON.stringify([hostId, session.id])
                      ]?.error
                    : undefined
                }
                onModelReady={() =>
                  setError((old) => (old.startsWith("模型不在当前") ? "" : old))
                }
                settingsOpen={
                  workbench.modal === "settings" ||
                  skillsOpen ||
                  conversationHidden
                }
                events={events}
                historyLoading={workbench.historyLoading}
                hasEarlierHistory={workbench.hasEarlierHistory}
                earlierHistoryLoading={workbench.earlierHistoryLoading}
                loadEarlierHistory={workbench.loadEarlierHistory}
                autoFillTurnNavigator
                readingScope={workbench.readingScope}
                readingPositions={workbench.readingPositions}
                onHistoryReady={historyReady}
                connected={connected}
                connecting={connecting}
                connectionError={error}
                connectionLost={workbench.connectionLost}
                reconnect={() => setRetry((v) => v + 1)}
                available={agent?.available ?? false}
                projectName={project?.name}
                projectId={project?.id}
                project={project}
                projects={workbench.projects}
                hosts={workbench.hosts}
                selectTaskProject={(target) => {
                  try {
                    workbench.selectTaskProject(target);
                  } catch (cause) {
                    setError(message(cause));
                  }
                }}
                openProject={workbench.openProject}
                send={send}
                cancel={async () => {
                  if (!session) return false;
                  try {
                    await request(hostId, {
                      method: "cancel",
                      session_id: session.id,
                    });
                    wakeSessionPoll(hostId, session.id);
                    return true;
                  } catch (e) {
                    setError(message(e));
                    return false;
                  }
                }}
                answerQuestion={async (id, answers) => {
                  if (!session) return;
                  try {
                    await request(hostId, {
                      method: "answer_question",
                      session_id: session.id,
                      request_id: id,
                      answers,
                    });
                    wakeSessionPoll(hostId, session.id);
                  } catch (e) {
                    setError(message(e));
                  }
                }}
                approve={async (id, allow) => {
                  if (!session) return;
                  try {
                    await request(hostId, {
                      method: "approve",
                      session_id: session.id,
                      request_id: id,
                      allow,
                    });
                    wakeSessionPoll(hostId, session.id);
                  } catch (e) {
                    setError(message(e));
                  }
                }}
              />
            </main>
            <SplitHandle
              label="调整工作区宽度"
              className="resize-handle workspace-resize"
              hidden={!panel || merged || skillsOpen}
              onPointerDown={(e) => resize(e, "right")}
            />
            <Workspace
              supportsTerminal={workbench.hostSupportsTerminal}
              sessionId={session?.id}
              parentEvents={events}
              openFile={openProjectFile}
              canOpenSideChat={canOpenSide}
              closeSideChat={
                session
                  ? (tab) =>
                      closeSideChat(
                        drafts,
                        hostId,
                        session.id,
                        workbench.workspaceId,
                        tab,
                      )
                  : undefined
              }
              renderSideChat={
                session
                  ? (tab, active) => (
                      <SideChat
                        key={JSON.stringify([hostId, session.id, tab.id])}
                        parent={session}
                        parentEvents={events}
                        sideId={sideChatId(tab.id)!}
                        workspaceId={workbench.workspaceId}
                        isDraft={tab.draft}
                        hostId={hostId}
                        serverId={workbench.serverId}
                        projectPath={project?.path}
                        openFile={openProjectFile}
                        drafts={drafts}
                        active={active && !workbench.modal && !dialogOpen}
                        connected={connected}
                        supported={supportsSide}
                        supportsInheritPermission={
                          workbench.supportsSideChatInheritPermission
                        }
                        onStatusChange={(sideStatus) =>
                          workbench.notifySideChatStatus(
                            hostId,
                            session.project_id,
                            session.id,
                            sideStatus,
                          )
                        }
                        addToMainChat={addToMainChat}
                      />
                    )
                  : undefined
              }
              lastTurnVersion={lastTurnVersion}
              overview={overview}
              taskInfo={
                <TaskInfo
                  key={workbench.workspaceId}
                  workspaceId={workbench.workspaceId}
                  active={
                    panel &&
                    workbench.workspace.current === "taskInfo" &&
                    !(
                      workbench.workspace.expanded &&
                      workbench.workspace.conversationActive
                    ) &&
                    workbench.modal !== "settings" &&
                    !skillsOpen &&
                    !dialogOpen
                  }
                  running={
                    session?.status === "running" ||
                    session?.status === "waiting"
                  }
                  hostId={hostId}
                  project={project}
                  sessionId={session?.id}
                  connected={connected}
                  events={events}
                  subagents={subagents}
                  historyLoading={workbench.historyLoading}
                  hasEarlierHistory={workbench.hasEarlierHistory}
                  earlierHistoryLoading={workbench.earlierHistoryLoading}
                  loadEarlierHistory={workbench.loadEarlierHistory}
                />
              }
              conversationActions={conversationActions}
              statusCenter={!sidebarOpen ? collapsedStatusCenter : null}
              subagents={subagents}
              workspaceId={workbench.workspaceId}
              conversationTitle={session?.title ?? "新任务"}
              sidebarOpen={sidebarOpen}
              toggleSidebar={toggleSidebar}
              sidebarPreview={sidebarPreview}
              hostId={hostId}
              hostName={host.name}
              project={project}
              visible={panel && workbench.modal !== "settings" && !skillsOpen}
              connected={connected}
              close={() => {
                if (merged) {
                  workbench.restoreWorkspace();
                  return;
                }
                const restoreFocus = document
                  .getElementById("project-workspace")
                  ?.contains(document.activeElement);
                setPanel(false);
                if (restoreFocus) {
                  requestAnimationFrame(() => {
                    document
                      .querySelector<HTMLElement>("[data-workspace-toggle]")
                      ?.focus();
                  });
                }
              }}
            />
            <SkillsPage
              state={workbench}
              active={skillsOpen}
              busy={skillsBusy}
              onBusy={setSkillsBusy}
              onCreate={(targetHostId) => {
                if (!workbench.hosts.some((host) => host.id === targetHostId)) {
                  setError("技能所在主机已移除");
                  return;
                }
                const target =
                  workbench.projects.find(
                    (p) =>
                      p.hostId === targetHostId && p.id === workbench.projectId,
                  ) ??
                  workbench.projects.find((p) => p.hostId === targetHostId);
                void workbench
                  .createSession(target, targetHostId)
                  .then(() => {
                    drafts.update("new-task", { skillCreator: true });
                  })
                  .catch((cause) => setError(message(cause)));
              }}
              onClose={() => {
                workbench.setModal(null);
                requestAnimationFrame(() => {
                  (sidebarOpen
                    ? document.getElementById("sidebar-skills")
                    : document.querySelector<HTMLElement>(
                        ".topbar-controls [data-sidebar-trigger]",
                      )
                  )?.focus();
                });
              }}
              controls={
                !sidebarOpen ? (
                  <>
                    <span className="topbar-controls">
                      {collapsedStatusCenter}
                      <SidebarToggle
                        toggle={toggleSidebar}
                        preview={sidebarPreview}
                      />
                    </span>
                    <span className="titlebar-divider" aria-hidden="true" />
                  </>
                ) : null
              }
            />
          </StageIsland>
          <HostDialogs state={workbench} />
        </div>
        <SettingsPage
          state={workbench}
          active={workbench.modal === "settings"}
          onCreateSkill={(targetHostId) => {
            if (!workbench.hosts.some((target) => target.id === targetHostId)) {
              setError("技能所在主机已移除");
              return;
            }
            workbench.setModal(null);
            const target =
              workbench.projects.find(
                (p) =>
                  p.hostId === targetHostId && p.id === workbench.projectId,
              ) ?? workbench.projects.find((p) => p.hostId === targetHostId);
            void workbench
              .createSession(target, targetHostId)
              .then(() => {
                drafts.update("new-task", { skillCreator: true });
              })
              .catch((cause) => setError(message(cause)));
          }}
        />
        {workbench.standaloneSideChat && (
          <SideChatRecoveryDialog
            key={`${workbench.standaloneSideChat.hostId}:${workbench.standaloneSideChat.sideId}`}
            state={workbench}
            target={workbench.standaloneSideChat}
          />
        )}
        {workbench.passwordPrompt && (
          <SshPasswordDialog
            key={workbench.passwordPrompt.id}
            host={workbench.passwordPrompt}
            submit={workbench.submitPassword}
            cancel={workbench.cancelPasswordPrompt}
          />
        )}
      </LinkHandling>
    </SessionMentionsProvider>
  );
}
