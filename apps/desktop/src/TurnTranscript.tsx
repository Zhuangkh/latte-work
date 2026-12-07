import { Fragment, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronRight, CircleStop } from "lucide-react";
import { ImageGalleryItem } from "./ImageGallery";
import { MessageTurnContext } from "./messageActions";
import { ReplyActions } from "./ReplyActions";
import type {
  BackgroundTask,
  Event,
  Session,
  Subagent,
  SubagentStatus,
  TurnChanges,
  TurnUsage,
} from "./protocol";
import {
  activityTranscript,
  activitySegments,
  isProcessActivity,
  finalReplyItems,
  netToolsDiffStat,
  type ActivityItem,
  type ToolActivity,
} from "./activity";
import {
  isTerminalTurnStatus,
  queuedInputReceipts,
  sessionTurnChanges,
  startsAutonomousTurn,
  type SessionTurnChangeRecord,
} from "./transcript";
import { DiffStat, TerminalPromptIcon } from "./ui";

export interface LiveTurnTasks {
  tasks?: readonly Subagent[];
  backgroundTasks?: readonly BackgroundTask[];
  settledBackgroundTasks?: readonly BackgroundTask[];
  confirmed?: boolean;
  sessionStatus?: Session["status"];
}

function toolOutputPlainText(output: unknown): string {
  if (typeof output === "string") return output;
  if (Array.isArray(output)) {
    return output
      .map((item) =>
        typeof item === "string"
          ? item
          : item &&
              typeof item === "object" &&
              typeof (item as { text?: unknown }).text === "string"
            ? (item as { text: string }).text
            : "",
      )
      .filter(Boolean)
      .join("\n");
  }
  return "";
}

function extractLaunchReceiptTaskId(output: unknown): string | undefined {
  const text = toolOutputPlainText(output).trimStart();
  const bgMatch = text.match(
    /^(?:Command )?running in background with ID:\s*([A-Za-z0-9_-]+)/i,
  );
  if (bgMatch?.[1]) return bgMatch[1];
  const monitorMatch = text.match(
    /^Monitor started \(task\s+([A-Za-z0-9_-]+)/i,
  );
  return monitorMatch?.[1];
}

function isBackgroundLaunchReceipt(
  tool: ToolActivity,
  noticeBgToolIds: ReadonlySet<string>,
): boolean {
  if (tool.id && noticeBgToolIds.has(tool.id)) return true;
  const kind = tool.name.toLowerCase();
  const out = toolOutputPlainText(tool.output).trimStart();
  if (kind === "bash" || kind === "monitor") {
    return (
      tool.background === true ||
      /^(?:Command )?running in background with ID:/i.test(out) ||
      /^Monitor started \(task\s+/i.test(out)
    );
  }
  if (kind === "agent" || kind === "task" || kind === "subagent") {
    return tool.background === true && /^Async agent launched\b/i.test(out);
  }
  return false;
}

function stableSyntheticToolKey(id: string, used: Set<number>): number {
  let hash = 2166136261;
  for (let i = 0; i < id.length; i++) {
    hash ^= id.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  let candidate = -1 - ((hash >>> 0) % 1_000_000_000);
  while (used.has(candidate)) candidate -= 1;
  used.add(candidate);
  return candidate;
}

function collectTurnTools(items: readonly ActivityItem[]): ToolActivity[] {
  const result: ToolActivity[] = [];
  for (const item of items) {
    if (item.type === "tool") result.push(item);
    else if (item.type === "tools") result.push(...item.tools);
    else if (item.type === "event" && item.approvalTool)
      result.push(item.approvalTool);
  }
  return result;
}

interface CachedTurnEntry {
  events: Event[];
  autonomous: boolean;
  receiptSig: string;
  turnChangesSig: string;
  liveTasks: LiveTurnTasks | undefined;
  persistedSubagentSig: string;
  noticeBgSig: string;
  laterGroupInterrupted: boolean;
  matchedToolIds: string[];
  matchedBgIds: string[];
  turn: TranscriptTurn;
}

const settledTurnCache = new WeakMap<Event, CachedTurnEntry>();

interface TurnBuildContext {
  receipts: ReturnType<typeof queuedInputReceipts>;
  allTurnChanges: ReadonlyMap<string, SessionTurnChangeRecord>;
  liveTasks?: LiveTurnTasks;
  bgByToolId: Map<string, BackgroundTask>;
  bgByTaskId: Map<string, BackgroundTask>;
  subagentByToolId: Map<string, Subagent>;
  persistedSubagentByToolId: Map<string, SubagentStatus>;
  noticeBgToolIds: Set<string>;
  confirmedLive: boolean;
  unresolvedBackgroundTasks: BackgroundTask[];
  matchedToolIdsAcrossTurns: Set<string>;
  matchedBgIdsAcrossTurns: Set<string>;
  usedSyntheticKeys: Set<number>;
  autonomous: boolean;
  isLatestGroup: boolean;
  laterGroupInterrupted: boolean;
}

function buildSingleTurn(events: Event[], ctx: TurnBuildContext) {
  const {
    receipts,
    allTurnChanges,
    liveTasks,
    bgByToolId,
    bgByTaskId,
    subagentByToolId,
    persistedSubagentByToolId,
    noticeBgToolIds,
    confirmedLive,
    unresolvedBackgroundTasks,
    matchedToolIdsAcrossTurns,
    matchedBgIdsAcrossTurns,
    usedSyntheticKeys,
    autonomous,
    isLatestGroup,
    laterGroupInterrupted,
  } = ctx;
  let items = activityTranscript(events, receipts, allTurnChanges).filter(
    (item) =>
      !(
        item.type === "event" &&
        item.value.kind === "notice" &&
        (/^模型：/.test(item.value.text) ||
          /^Provider：.* · 模型：/.test(item.value.text))
      ),
  );
  const first = items[0];
  const user = first?.type === "user" && !first.handoff ? first : undefined;
  if (user) items.shift();

  let end: Event | undefined;
  for (let i = events.length - 1; i >= 0; i--) {
    if (events[i].event.kind === "state") {
      end = events[i];
      break;
    }
  }
  let latestTurnChanges: TurnChanges | undefined;
  for (const ev of events) {
    if (ev.event.kind === "turn_changes") {
      const record = allTurnChanges.get(ev.event.changes.request_id);
      if (record && record.firstSeq === ev.seq) {
        latestTurnChanges = record.latest.changes;
      }
    }
  }
  const turnInterrupted =
    (end?.event.kind === "state" &&
      (end.event.status === "unknown" || end.event.status === "stopped")) ||
    latestTurnChanges?.interrupted === true ||
    laterGroupInterrupted ||
    liveTasks?.sessionStatus === "unknown" ||
    (isLatestGroup && liveTasks?.sessionStatus === "stopped");

  const turnTools = collectTurnTools(items);
  const latestTurnToolIds = new Set<string>();
  const latestTurnBgIds = new Set<string>();
  for (const tool of turnTools) {
    const receiptTaskId = extractLaunchReceiptTaskId(tool.output);
    if (tool.id) {
      latestTurnToolIds.add(tool.id);
      matchedToolIdsAcrossTurns.add(tool.id);
    }
    const bg =
      (tool.id ? bgByToolId.get(tool.id) : undefined) ??
      (receiptTaskId ? bgByTaskId.get(receiptTaskId) : undefined);
    if (bg) {
      latestTurnBgIds.add(bg.id);
      matchedBgIdsAcrossTurns.add(bg.id);
      tool.background = true;
      if (bg.status === "failed") {
        tool.status = "failed";
      } else if (bg.status === "unknown" || bg.status === "stopped") {
        tool.status = "unconfirmed";
      } else if (bg.status === "running" || bg.status === "paused") {
        tool.status =
          !confirmedLive || turnInterrupted ? "unconfirmed" : "pending";
      } else if (bg.status === "completed") {
        tool.status = !confirmedLive ? "unconfirmed" : "completed";
      }
      if (bg.summary?.trim() && tool.output === undefined) {
        tool.output = bg.summary;
      }
      continue;
    }
    const sub = tool.id ? subagentByToolId.get(tool.id) : undefined;
    const persistedSubStatus = tool.id
      ? persistedSubagentByToolId.get(tool.id)
      : undefined;
    const subStatus = sub?.status ?? persistedSubStatus;
    if (subStatus) {
      if (subStatus === "failed") {
        tool.status = "failed";
      } else if (subStatus === "unknown" || subStatus === "stopped") {
        tool.status = "unconfirmed";
      } else if (subStatus === "running" || subStatus === "paused") {
        tool.status =
          !confirmedLive || turnInterrupted ? "unconfirmed" : "pending";
      } else if (subStatus === "completed") {
        tool.status =
          persistedSubStatus === "completed" || confirmedLive
            ? "completed"
            : "unconfirmed";
      }
      continue;
    }
    if (
      tool.status === "completed" &&
      isBackgroundLaunchReceipt(tool, noticeBgToolIds)
    ) {
      tool.background = true;
      // Launch receipts only confirm start, never completion; without an explicit
      // `completed` record in `backgroundTasks` / `settledBackgroundTasks` or `subagents`,
      // disappearance from the active list stays `unconfirmed`.
      tool.status = "unconfirmed";
    }
  }

  const completed =
    end?.event.kind === "state" && end.event.status === "completed";
  const stopped = end?.event.kind === "state" && end.event.status === "stopped";
  if (stopped)
    items = items.filter(
      (item) =>
        !(
          item.type === "event" &&
          item.value.kind === "state" &&
          item.value.status === "stopped"
        ),
    );
  const isTool = (item: ActivityItem) =>
    item.type === "tool" ||
    item.type === "tools" ||
    item.type === "tool_images";
  const duration = end && (user || autonomous) ? end.at - events[0].at : null;
  const durationCompact =
    duration != null ? formatCompactDuration(duration) : "";
  const elapsed = stopped
    ? `已停止${durationCompact && duration! >= 1000 ? ` · ${durationCompact}` : ""}`
    : duration != null
      ? formatElapsed(duration)
      : "执行过程";
  let turnUsage: TurnUsage | null = null;
  for (const ev of events) {
    if (ev.event.kind === "usage" && ev.event.totals) {
      turnUsage = ev.event.totals;
    }
  }
  const reply = finalReplyItems(items);
  const lastAssistant = reply.at(-1);
  const finalIndex = reply.length ? items.indexOf(reply[0]) : -1;
  // Plain text has no semantic phase. Keep the whole terminal reply, and
  // retain earlier prose in the explicitly labelled, expandable process.
  const hasFinal =
    (!!user || autonomous) &&
    completed &&
    finalIndex >= 0 &&
    !items.some(
      (item) =>
        item.type === "event" &&
        (item.value.kind === "approval" || item.value.kind === "question") &&
        !item.resolved,
    );

  if (isLatestGroup && !stopped && unresolvedBackgroundTasks.length > 0) {
    const unmatched = unresolvedBackgroundTasks.filter((bg) =>
      hasFinal
        ? !matchedBgIdsAcrossTurns.has(bg.id) &&
          (!bg.tool_use_id || !matchedToolIdsAcrossTurns.has(bg.tool_use_id))
        : !latestTurnBgIds.has(bg.id) &&
          (!bg.tool_use_id || !latestTurnToolIds.has(bg.tool_use_id)),
    );
    if (unmatched.length > 0) {
      const searchLimit = hasFinal ? finalIndex : items.length;
      let targetIdx = -1;
      for (let i = searchLimit - 1; i >= 0; i--) {
        const entry = items[i];
        if (
          entry.type === "tools" ||
          (entry.type === "tool" &&
            ["pending", "completed", "failed", "unconfirmed"].includes(
              entry.status,
            ))
        ) {
          targetIdx = i;
          break;
        }
      }
      if (targetIdx >= 0) {
        const syntheticTools: ToolActivity[] = unmatched.map((bg) => ({
          key: stableSyntheticToolKey(bg.id, usedSyntheticKeys),
          id: bg.tool_use_id ?? `bg:${bg.id}`,
          type: "tool",
          name: "Bash",
          background: true,
          input: {
            ...(bg.command ? { command: bg.command } : {}),
            ...(bg.title ? { description: bg.title } : {}),
            run_in_background: true,
          },
          ...(bg.summary?.trim() ? { output: bg.summary } : {}),
          status:
            bg.status === "unknown" || !confirmedLive || turnInterrupted
              ? "unconfirmed"
              : "pending",
        }));
        const existing = items[targetIdx];
        if (existing.type === "tools") {
          existing.tools.push(...syntheticTools);
        } else if (existing.type === "tool") {
          items.splice(targetIdx, 1, {
            key: existing.key,
            type: "tools",
            tools: [existing, ...syntheticTools],
          });
        }
      }
    }
  }

  const segments = activitySegments(items, (item, index) =>
    stopped
      ? isTool(item)
      : hasFinal && index < finalIndex && isProcessActivity(item),
  );
  const turnStats = summarizeProcessItems(items, stopped);
  const authoritativeTurnDiff:
    | { known: true; diff: { added: number; removed: number } | undefined }
    | undefined = latestTurnChanges
    ? latestTurnChanges.undo === "reverted"
      ? { known: true, diff: undefined }
      : !latestTurnChanges.interrupted &&
          !latestTurnChanges.summary.unavailable &&
          !latestTurnChanges.summary.truncated
        ? {
            known: true,
            diff:
              latestTurnChanges.summary.added > 0 ||
              latestTurnChanges.summary.removed > 0
                ? {
                    added: latestTurnChanges.summary.added,
                    removed: latestTurnChanges.summary.removed,
                  }
                : undefined,
          }
        : undefined
    : undefined;
  const confirmedDiff = authoritativeTurnDiff
    ? authoritativeTurnDiff.diff
    : turnStats.diff;
  return {
    turn: {
      key: `${events[0].session_id}:${events[0].seq}`,
      user,
      status: end?.event.kind === "state" ? end.event.status : undefined,
      finalKey: hasFinal ? lastAssistant?.key : undefined,
      finalText: hasFinal
        ? reply.map((item) => item.text).join("\n\n")
        : undefined,
      finalAt: hasFinal ? end?.at : undefined,
      stopped,
      elapsed,
      durationCompact,
      usage: turnUsage,
      stepCount: turnStats.stepCount,
      confirmedDiff,
      authoritativeTurnDiff,
      segments,
      processCount: segments.filter((part) => part.process).length,
      process: segments
        .filter((part) => part.process)
        .flatMap((part) => part.items),
      visible: segments
        .filter((part) => !part.process)
        .flatMap((part) => part.items),
    },
    matchedToolIds: [...latestTurnToolIds],
    matchedBgIds: [...latestTurnBgIds],
  };
}

export type TranscriptTurn = ReturnType<typeof buildSingleTurn>["turn"];

/** Fold confirmed outcomes only; stopped turns retain their prose and approvals. */
export function turnTranscript(
  events: Event[],
  liveTasks?: LiveTurnTasks,
): TranscriptTurn[] {
  const receipts = queuedInputReceipts(events);
  const receiptSig =
    receipts.size > 0
      ? Array.from(
          receipts,
          ([key, receipt]) => `${key}\0${receipt.seq}\0${receipt.text}`,
        ).join("\0")
      : "";
  const allTurnChanges = sessionTurnChanges(events);
  const turnChangesSig =
    allTurnChanges.size > 0
      ? Array.from(
          allTurnChanges,
          ([reqId, record]) =>
            `${reqId}\0${record.firstSeq}\0${record.latestSeq}`,
        ).join("\0")
      : "";
  // Split autonomous follow-up runs (`state("running")` after a settled turn,
  // such as scheduled cron ticks or post-completion background-task wakeups)
  // into their own turn groups so they never fold an earlier completed reply
  // into a collapsed tool-process disclosure.
  interface TurnGroup {
    events: Event[];
    autonomous: boolean;
    settled: boolean;
  }
  const groups: TurnGroup[] = [];
  for (const event of events) {
    const current = groups.at(-1);
    if (event.event.kind === "user" || !current) {
      groups.push({
        events: [event],
        autonomous: false,
        settled:
          event.event.kind === "state" &&
          isTerminalTurnStatus(event.event.status),
      });
      continue;
    }
    if (startsAutonomousTurn(event.event, current.settled)) {
      groups.push({
        events: [event],
        autonomous: true,
        settled: false,
      });
      continue;
    }
    current.events.push(event);
    if (
      event.event.kind === "state" &&
      isTerminalTurnStatus(event.event.status)
    ) {
      current.settled = true;
    }
  }
  const bgByToolId = new Map<string, BackgroundTask>();
  const bgByTaskId = new Map<string, BackgroundTask>();
  for (const bg of liveTasks?.settledBackgroundTasks ?? []) {
    if (bg.tool_use_id) bgByToolId.set(bg.tool_use_id, bg);
    bgByTaskId.set(bg.id, bg);
    bgByTaskId.set(bg.native_id, bg);
  }
  for (const bg of liveTasks?.backgroundTasks ?? []) {
    if (bg.tool_use_id) bgByToolId.set(bg.tool_use_id, bg);
    bgByTaskId.set(bg.id, bg);
    bgByTaskId.set(bg.native_id, bg);
  }
  const subagentByToolId = new Map<string, Subagent>();
  for (const sub of liveTasks?.tasks ?? []) {
    if (sub.tool_use_id) subagentByToolId.set(sub.tool_use_id, sub);
  }
  const persistedSubagentById = new Map<
    string,
    { toolUseId?: string; status?: SubagentStatus }
  >();
  const persistedSubagentByToolId = new Map<string, SubagentStatus>();
  const noticeBgToolIds = new Set<string>();
  let lastSeenToolId: string | undefined;
  for (const entry of events) {
    const ev = entry.event;
    if (ev.kind === "tool") {
      lastSeenToolId = ev.id;
    } else if (ev.kind === "tool_result") {
      if (lastSeenToolId === ev.id) lastSeenToolId = undefined;
    } else if (ev.kind === "notice") {
      if (
        /^命令已(?:在后台运行|转入后台(?:继续运行)?)，结果待确认/.test(ev.text)
      ) {
        const toolMatch = ev.text.match(/工具 ID：([^，）\s]+)/);
        const targetId = toolMatch?.[1] ?? lastSeenToolId;
        if (targetId) noticeBgToolIds.add(targetId);
      }
    } else if (ev.kind === "subagent") {
      const prev = persistedSubagentById.get(ev.update.id);
      const toolUseId = ev.update.tool_use_id ?? prev?.toolUseId;
      const status = ev.update.status ?? prev?.status;
      persistedSubagentById.set(ev.update.id, { toolUseId, status });
      if (toolUseId && status) {
        persistedSubagentByToolId.set(toolUseId, status);
      }
    }
  }
  const confirmedLive =
    liveTasks !== undefined &&
    liveTasks.confirmed !== false &&
    liveTasks.sessionStatus !== "unknown";
  const unresolvedBackgroundTasks = (liveTasks?.backgroundTasks ?? []).filter(
    (bg) =>
      bg.status === "running" ||
      bg.status === "paused" ||
      bg.status === "unknown",
  );
  const matchedToolIdsAcrossTurns = new Set<string>();
  const matchedBgIdsAcrossTurns = new Set<string>();
  const usedSyntheticKeys = new Set<number>();

  let persistedSubagentSig = "";
  if (persistedSubagentByToolId.size > 0) {
    const parts: string[] = [];
    for (const [toolId, status] of persistedSubagentByToolId) {
      parts.push(`${toolId}\0${status}`);
    }
    persistedSubagentSig = parts.join("\0");
  }
  const noticeBgSig =
    noticeBgToolIds.size > 0 ? Array.from(noticeBgToolIds).join("\0") : "";

  // Precompute whether any later group has an interrupt/unknown state in O(N).
  const hasLaterInterrupted = new Array<boolean>(groups.length).fill(false);
  let suffixInterrupted = false;
  for (let g = groups.length - 1; g >= 0; g--) {
    hasLaterInterrupted[g] = suffixInterrupted;
    if (
      groups[g].events.some((e) => {
        if (
          e.event.kind === "state" &&
          (e.event.status === "unknown" || e.event.status === "stopped")
        ) {
          return true;
        }
        if (e.event.kind === "turn_changes") {
          const record = allTurnChanges.get(e.event.changes.request_id);
          return Boolean(
            record &&
            record.firstSeq === e.seq &&
            record.latest.changes.interrupted,
          );
        }
        return false;
      })
    ) {
      suffixInterrupted = true;
    }
  }

  return groups.map((group, groupIndex) => {
    const isLatestGroup = groupIndex === groups.length - 1;
    const isHistorical = !isLatestGroup;
    const laterGroupInterrupted = hasLaterInterrupted[groupIndex];
    const anchor = group.events[0];
    if (isHistorical && anchor) {
      const cached = settledTurnCache.get(anchor);
      if (
        cached &&
        cached.autonomous === group.autonomous &&
        cached.events.length === group.events.length &&
        cached.receiptSig === receiptSig &&
        cached.turnChangesSig === turnChangesSig &&
        cached.liveTasks === liveTasks &&
        cached.persistedSubagentSig === persistedSubagentSig &&
        cached.noticeBgSig === noticeBgSig &&
        cached.laterGroupInterrupted === laterGroupInterrupted &&
        cached.events.every((event, index) => event === group.events[index])
      ) {
        for (const id of cached.matchedToolIds) {
          matchedToolIdsAcrossTurns.add(id);
        }
        for (const id of cached.matchedBgIds) {
          matchedBgIdsAcrossTurns.add(id);
        }
        return cached.turn;
      }
    }
    const {
      turn: built,
      matchedToolIds,
      matchedBgIds,
    } = buildSingleTurn(group.events, {
      receipts,
      allTurnChanges,
      liveTasks,
      bgByToolId,
      bgByTaskId,
      subagentByToolId,
      persistedSubagentByToolId,
      noticeBgToolIds,
      confirmedLive,
      unresolvedBackgroundTasks,
      matchedToolIdsAcrossTurns,
      matchedBgIdsAcrossTurns,
      usedSyntheticKeys,
      autonomous: group.autonomous,
      isLatestGroup,
      laterGroupInterrupted,
    });
    if (
      isHistorical &&
      anchor &&
      (built.status === "completed" ||
        built.status === "stopped" ||
        built.status === "failed")
    ) {
      settledTurnCache.set(anchor, {
        events: group.events,
        autonomous: group.autonomous,
        receiptSig,
        turnChangesSig,
        liveTasks,
        persistedSubagentSig,
        noticeBgSig,
        laterGroupInterrupted,
        matchedToolIds,
        matchedBgIds,
        turn: built,
      });
    }
    return built;
  });
}

export interface TurnRenderContext {
  turn: TranscriptTurn;
  isLatestTurn: boolean;
}

export function TurnTranscript({
  events,
  turns: suppliedTurns,
  askInSideChat,
  children,
}: {
  events: Event[];
  turns?: TranscriptTurn[];
  askInSideChat?: (quote: string) => void;
  children: (item: ActivityItem, context: TurnRenderContext) => ReactNode;
}) {
  const processMemory = useRef(new Map<string, boolean>());
  const turns = useMemo(
    () => suppliedTurns ?? turnTranscript(events),
    [events, suppliedTurns],
  );
  return turns.map((turn, turnIndex) => {
    const context: TurnRenderContext = {
      turn,
      isLatestTurn: turnIndex === turns.length - 1,
    };
    return (
      <MessageTurnContext.Provider key={turn.key} value={turn.key}>
        <div
          className="conversation-turn"
          data-turn-key={turn.user ? turn.key : undefined}
        >
          {turn.user && !turn.user.hidden && (
            <ImageGalleryItem id={turn.user.key}>
              {children(turn.user, context)}
            </ImageGalleryItem>
          )}
          {turn.stopped &&
            turn.processCount !== 1 &&
            (turn.processCount > 1 ||
            (turn.durationCompact && turn.durationCompact !== "0s") ? (
              <div
                className="turn-stop-summary"
                title="已执行的文件改动不会撤销。"
              >
                <CircleStop
                  size={14}
                  className="turn-process-icon turn-process-icon--warning"
                  aria-hidden="true"
                />
                <span className="turn-process-narrative">
                  {turn.stepCount > 0 ? `共 ${turn.stepCount} 步` : "思考推理"}
                </span>
                {turn.confirmedDiff && (
                  <>
                    <span className="turn-process-sep" aria-hidden="true">
                      ·
                    </span>
                    <DiffStat
                      added={turn.confirmedDiff.added}
                      removed={turn.confirmedDiff.removed}
                    />
                  </>
                )}
                {turn.durationCompact && turn.durationCompact !== "0s" && (
                  <>
                    <span className="turn-process-sep" aria-hidden="true">
                      ·
                    </span>
                    <span className="turn-process-duration">
                      {turn.durationCompact}
                    </span>
                  </>
                )}
                <span className="activity-status warning">已停止</span>
              </div>
            ) : (
              <div
                className="turn-stop-summary"
                title="已执行的文件改动不会撤销。"
              >
                已停止
              </div>
            ))}
          {turn.segments.map((segment) =>
            segment.process ? (
              <ProcessDisclosure
                key={`process:${segment.items[0].key}`}
                identity={`${turn.key}:${segment.items[0].key}`}
                memory={processMemory.current}
              >
                <ProcessSummary
                  items={segment.items}
                  duration={
                    turn.processCount === 1
                      ? turn.stopped
                        ? turn.durationCompact && turn.durationCompact !== "0s"
                          ? turn.durationCompact
                          : undefined
                        : turn.durationCompact || undefined
                      : undefined
                  }
                  diffOverride={
                    turn.processCount === 1
                      ? turn.authoritativeTurnDiff
                      : undefined
                  }
                  stopped={turn.stopped && turn.processCount === 1}
                  usage={turn.processCount === 1 ? turn.usage : null}
                  title={
                    turn.stopped ? "已执行的文件改动不会撤销。" : undefined
                  }
                />
                {() => (
                  <div className="turn-process-content">
                    {segment.items.map((item) => (
                      <ImageGalleryItem key={item.key} id={item.key}>
                        {children(item, context)}
                      </ImageGalleryItem>
                    ))}
                  </div>
                )}
              </ProcessDisclosure>
            ) : (
              <Fragment key={segment.items[0].key}>
                {segment.items.map((item) => (
                  <ImageGalleryItem key={item.key} id={item.key}>
                    {children(item, context)}
                    {item.key === turn.finalKey &&
                      item.type === "assistant" && (
                        <ReplyActions
                          text={turn.finalText!}
                          at={turn.finalAt}
                          askInSideChat={askInSideChat}
                        />
                      )}
                  </ImageGalleryItem>
                ))}
              </Fragment>
            ),
          )}
        </div>
      </MessageTurnContext.Provider>
    );
  });
}

export interface ProcessSummaryStats {
  narrative: string;
  diff?: { added: number; removed: number };
  pending: boolean;
  unconfirmed: boolean;
  stepCount: number;
}

function fieldStr(input: unknown, key: string): string {
  if (!input || typeof input !== "object" || Array.isArray(input)) return "";
  const val = (input as Record<string, unknown>)[key];
  return typeof val === "string" ? val : "";
}

export function summarizeProcessItems(
  items: readonly ActivityItem[],
  stopped = false,
): ProcessSummaryStats {
  const tools = collectTurnTools(items);
  let exploreCount = 0;
  let editCount = 0;
  let bashCount = 0;
  let bgBashCount = 0;
  let agentCount = 0;
  let otherCount = 0;
  let pendingCount = 0;
  let failedCount = 0;
  let unconfirmedCount = 0;
  const editedPaths = new Set<string>();

  for (const tool of tools) {
    const kind = tool.name.toLowerCase();
    if (tool.status === "pending") {
      pendingCount++;
      if (kind === "monitor" || (kind === "bash" && tool.background))
        bgBashCount++;
      else if (kind === "bash") bashCount++;
      else if (kind === "task" || kind === "agent" || kind === "subagent")
        agentCount++;
      else otherCount++;
      continue;
    }
    if (tool.status === "failed") {
      failedCount++;
      continue;
    }
    if (tool.status !== "completed") {
      unconfirmedCount++;
      continue;
    }
    if (kind === "read" || kind === "glob" || kind === "grep") {
      exploreCount++;
    } else if (kind === "edit" || kind === "multiedit" || kind === "write") {
      editCount++;
      const p =
        fieldStr(tool.input, "file_path") || fieldStr(tool.input, "path");
      if (p) editedPaths.add(p);
    } else if (kind === "monitor" || (kind === "bash" && tool.background)) {
      bgBashCount++;
    } else if (kind === "bash") {
      bashCount++;
    } else if (kind === "task" || kind === "agent" || kind === "subagent") {
      agentCount++;
    } else {
      otherCount++;
    }
  }

  const netDiff = netToolsDiffStat(tools);

  const clauses: string[] = [];
  if (exploreCount > 0) clauses.push(`探索 ${exploreCount} 处`);
  if (editCount > 0) {
    const fileCount = editedPaths.size || editCount;
    clauses.push(`编辑 ${fileCount} 个文件`);
  }
  if (bashCount > 0) clauses.push(`运行 ${bashCount} 条命令`);
  if (bgBashCount > 0) clauses.push(`后台运行 ${bgBashCount} 条命令`);
  if (agentCount > 0) clauses.push(`协同 ${agentCount} 个子智能体`);
  if (otherCount > 0 && clauses.length === 0) {
    clauses.push(`执行 ${otherCount} 项操作`);
  }
  if (failedCount > 0 && clauses.length > 0) {
    clauses.push(`${failedCount} 项失败`);
  }
  if (unconfirmedCount > 0 && clauses.length > 0) {
    clauses.push(`${unconfirmedCount} 项待确认`);
  }
  if (clauses.length === 0) {
    if (tools.length === 0) {
      clauses.push(stopped ? "执行已中断" : "思考推理");
    } else if (unconfirmedCount > 0) {
      clauses.push(`发起 ${unconfirmedCount} 项操作`);
    } else if (failedCount > 0) {
      clauses.push(`尝试 ${failedCount} 项操作未通过`);
    } else {
      clauses.push("执行过程");
    }
  }

  return {
    narrative: clauses.join(" · "),
    diff: netDiff,
    pending: pendingCount > 0,
    unconfirmed: unconfirmedCount > 0,
    stepCount: tools.length,
  };
}

export function ProcessSummary({
  label,
  items,
  duration,
  diffOverride,
  stopped = false,
  usage,
  title,
}: {
  label?: string;
  items?: readonly ActivityItem[];
  duration?: string;
  diffOverride?: {
    known: true;
    diff: { added: number; removed: number } | undefined;
  };
  stopped?: boolean;
  usage?: TurnUsage | null;
  title?: string;
}) {
  const stats = items ? summarizeProcessItems(items, stopped) : null;
  const effectiveDiff = diffOverride ? diffOverride.diff : stats?.diff;
  const narrative = stats ? stats.narrative : (label ?? "执行过程");
  const tooltipParts = [title ?? "展开查看完整过程"];
  if (stats && stats.stepCount > 0)
    tooltipParts.push(`共 ${stats.stepCount} 步`);
  if (usage?.output_tokens != null && usage.output_tokens > 0) {
    tooltipParts.push(
      `输出 ${usage.output_tokens.toLocaleString("zh-CN")} tokens`,
    );
  }
  return (
    <summary title={tooltipParts.join(" · ")}>
      {stopped ? (
        <CircleStop
          size={14}
          className="turn-process-icon turn-process-icon--warning"
          aria-hidden="true"
        />
      ) : (
        <TerminalPromptIcon size={14} className="turn-process-icon" />
      )}
      <span className="turn-process-narrative">{narrative}</span>
      {effectiveDiff && (
        <>
          <span className="turn-process-sep" aria-hidden="true">
            ·
          </span>
          <DiffStat
            added={effectiveDiff.added}
            removed={effectiveDiff.removed}
          />
        </>
      )}
      {duration && (
        <>
          <span className="turn-process-sep" aria-hidden="true">
            ·
          </span>
          <span className="turn-process-duration">{duration}</span>
        </>
      )}
      {stopped && <span className="activity-status warning">已停止</span>}
      <ChevronRight
        size={13.5}
        className="turn-process-chevron"
        aria-hidden="true"
      />
    </summary>
  );
}

export function ProcessDisclosure({
  children,
  identity,
  memory,
}: {
  children: [ReactNode, () => ReactNode];
  identity: string;
  memory: Map<string, boolean>;
}) {
  const [open, setOpen] = useState(() => memory.get(identity) ?? false);
  return (
    <details
      className="turn-process"
      open={open}
      onToggle={(e) => {
        const next = e.currentTarget.open;
        setOpen(next);
        // The owner survives live/complete transitions; its host/session key
        // isolates this bounded, in-memory history from other conversations.
        memory.delete(identity);
        memory.set(identity, next);
        if (memory.size > 256) memory.delete(memory.keys().next().value!);
      }}
    >
      {children[0]}
      {open && children[1]()}
    </details>
  );
}

export function formatCompactDuration(milliseconds: number): string {
  if (!Number.isFinite(milliseconds) || milliseconds < 0) return "";
  const totalSeconds = Math.floor(milliseconds / 1000);
  if (totalSeconds < 60) return `${totalSeconds}s`;
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}h ${String(minutes).padStart(2, "0")}m`;
  }
  return `${minutes}m ${String(seconds).padStart(2, "0")}s`;
}

export function formatElapsed(milliseconds: number) {
  if (!Number.isFinite(milliseconds) || milliseconds < 0) return "执行过程";
  const seconds = Math.floor(milliseconds / 1000);
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return `用时 ${hours ? `${hours}小时 ` : ""}${minutes ? `${minutes}分 ` : ""}${seconds % 60}秒`;
}
