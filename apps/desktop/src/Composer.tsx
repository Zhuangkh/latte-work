import { ImageGallery } from "./ImageGallery";
import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  ArrowLeft,
  Box,
  ChevronRight,
  Cpu,
  FileText,
  FileVideo,
  Folder,
  GitFork,
  MessageCircle,
  MessageSquare,
  Plus,
  Search,
  SlidersHorizontal,
  Terminal,
  X,
} from "lucide-react";
import { chooseReferencePath, message, request } from "./api";
import { useModelConfigVersion } from "./modelConfigVersion";
import type {
  AgentSlashCommand,
  FileEntry,
  ProviderSelection,
  SessionSummaryItem,
  SkillInfo,
} from "./protocol";
import type { ModelPickerHandle } from "./ModelPicker";
import {
  commandTitle,
  composerTrigger,
  appCommandAction,
  type AppCommandAction,
  hasCommandArguments,
  isAlwaysNativeCommand,
  isNativeSubagentCommand,
  leadingSlashCommand,
  recognizedComposerCommands,
  supportsSideChatAgent,
  subagentPanelAliases,
  subagentPanelArgumentNotice,
  unifiedComposerCommands,
  referencePrompt,
  type ComposerTrigger,
} from "./composerActions";

import {
  MAX_PASTE_FILE,
  clipboardFilePaths,
  importClipboardFile,
  isLongPaste,
  sessionReferencePath,
  storePastedFile,
  type ComposerReference,
} from "./pasteAttachments";
import {
  SessionChipTooltip,
  sessionHostBadgeLabel,
  useSessionMentions,
} from "./SessionMentions";
import { skillCreatorPrompt } from "./skillCreator";
import { dragHasFiles } from "./fileDrag";
import { AttachmentImage } from "./AttachmentImage";
import { referenceKind } from "./referenceMessage";
import {
  annotationPrompt,
  forwardedQuotePrompt,
  type Annotation,
} from "./annotations";
import {
  InlineReferenceInput,
  type InlineReferenceInputHandle,
  type InlineSelection,
} from "./InlineReferenceInput";
import { ComposerRichInput } from "./ComposerRichInput";
import { Badge } from "./ui";
import { ComposerWinterDecor } from "./WelcomeSnow";
import type { WelcomeEffect } from "./welcomeSnowStore";
import {
  hasRichComposerMarkdown,
  smartPasteTransform,
} from "./composerMarkdown";

export function composerReferenceScope(
  hostId: string,
  projectId: string | undefined,
  agent: string,
  projectPath?: string,
): string {
  return projectPath === undefined
    ? `${hostId}:${projectId}:${agent}`
    : `${hostId}:${projectId}:${agent}:${projectPath}`;
}

export function resolveComposerReferences(
  references: { scope: string; entries: ComposerReference[] },
  hostId: string,
  projectId: string | undefined,
  agent: string,
  projectPath?: string,
): ComposerReference[] {
  const scope = composerReferenceScope(hostId, projectId, agent, projectPath);
  if (references.scope === scope) return references.entries;
  const projectScopePrefix = `${hostId}:${projectId}:${agent}:`;
  if (
    projectPath !== undefined &&
    references.scope.startsWith(projectScopePrefix)
  ) {
    return references.entries.filter(
      (entry) => entry.path.startsWith("/") || !!entry.sessionRef,
    );
  }
  return references.entries.filter((entry) => !!entry.sessionRef);
}

const EXPANDED_TOOLBAR_CONTROL =
  '.composer-toolbar [aria-haspopup][aria-expanded="true"], .composer-toolbar [role="combobox"][aria-expanded="true"]';

export interface ComposerPrediction {
  /** Stable source identity, independent of the draft and suggestion text. */
  id: string;
  text: string;
}
interface Props {
  prediction?: ComposerPrediction | null;
  predictionBlocked?: boolean;
  onDismissPrediction?: (id: string) => void;
  welcomeEffect?: WelcomeEffect;
  winterDecor?: boolean;
  runningStream?: boolean;
  winterInstantExit?: boolean;
  skillCreator?: boolean;
  onRemoveSkillCreator?: () => void;
  focusRequest?: number;
  inputLabel?: string;
  sideChat?: boolean;
  context?: ReactNode;
  hasContext?: boolean;
  quotes?: string[];
  annotations?: Annotation[];
  referenceState?: { scope: string; entries: ComposerReference[] };
  onReferencesChange?: (value: {
    scope: string;
    entries: ComposerReference[];
  }) => void;
  agent: string;
  hostId: string;
  projectId?: string;
  projectPath?: string;
  sessionId?: string;
  providerSelection?: ProviderSelection | null;
  connected: boolean;
  disabled: boolean;
  sending: boolean;
  /** Presentation only: keep the submitted content until acknowledgement. */
  concealSubmitted?: boolean;
  hidden: boolean;
  value: string;
  onChange: (text: string) => void;
  placeholder: string;
  onSubmit: (prompt: string) => Promise<boolean>;
  onOpenSideChat?: (draft?: string) => boolean | Promise<boolean>;
  onOpenSubagents?: () => void;
  onOpenModelSettings?: ModelPickerHandle["openMenu"];
  toolbar: (
    submit: () => void,
    hasContent: boolean,
    localNavigation: AppCommandAction | null,
  ) => ReactNode;
}
type Option = {
  id: string;
  label: string;
  detail: string;
  badge?: string;
  section?: string;
  icon: "file" | "folder" | "back" | "command" | "session";
  uiAction?: AppCommandAction;
  choose: () => void;
};
export function Composer(props: Props) {
  const {
    agent,
    hostId,
    projectId,
    projectPath,
    sessionId,
    connected,
    disabled,
    sending,
    sideChat = false,
    concealSubmitted = false,
    hidden,
    value,
    onChange,
    onSubmit,
    placeholder,
    toolbar,
  } = props;
  const root = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const inlineInput = useRef<InlineReferenceInputHandle>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const pickerContext = useRef<string | null>(null);
  const [addMenu, setAddMenu] = useState(false);
  const [dragging, setDragging] = useState(false);
  const dragDepth = useRef(0);
  const [retryFiles, setRetryFiles] = useState<File[]>([]);
  const handledFocusRequest = useRef(0);
  useEffect(() => {
    if (
      props.focusRequest &&
      props.focusRequest !== handledFocusRequest.current &&
      !props.hidden
    ) {
      handledFocusRequest.current = props.focusRequest;
      if (inlineInput.current) inlineInput.current.focus();
      else input.current?.focus({ preventScroll: true });
    }
  }, [props.focusRequest, props.hidden]);
  // The conceal remount drops focus; restore it when the submission resolves
  // unless the user has already moved focus elsewhere.
  const concealedBefore = useRef(concealSubmitted);
  useEffect(() => {
    const wasConcealed = concealedBefore.current;
    concealedBefore.current = concealSubmitted;
    if (
      wasConcealed &&
      !concealSubmitted &&
      !hidden &&
      document.activeElement === document.body
    ) {
      if (inlineInput.current) inlineInput.current.focus();
      else input.current?.focus({ preventScroll: true });
    }
  }, [concealSubmitted, hidden]);
  const composing = useRef(false);
  const [imeActive, setImeActive] = useState(false);
  const ghost = useRef<HTMLDivElement>(null);
  const [dismissedPrediction, setDismissedPrediction] = useState<string | null>(
    null,
  );
  const [pickingFiles, setPickingFiles] = useState(false);
  const [toolbarMenuOpen, setToolbarMenuOpen] = useState(false);
  useEffect(() => {
    const element = root.current;
    if (!element) return;
    const update = () =>
      setToolbarMenuOpen(!!element.querySelector(EXPANDED_TOOLBAR_CONTROL));
    const observer = new MutationObserver(update);
    observer.observe(element, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["aria-expanded"],
    });
    update();
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    const element = fileInput.current;
    const cancel = () => {
      pickerContext.current = null;
      setPickingFiles(false);
    };
    element?.addEventListener("cancel", cancel);
    return () => element?.removeEventListener("cancel", cancel);
  }, []);
  const submitting = useRef(false);
  const scope = composerReferenceScope(hostId, projectId, agent, projectPath);
  const currentScope = useRef(scope);
  currentScope.current = scope;
  const [localReferences, setLocalReferences] = useState<{
    scope: string;
    entries: ComposerReference[];
  }>({ scope, entries: [] });
  const references = props.referenceState ?? localReferences;
  const setReferences = props.onReferencesChange ?? setLocalReferences;
  const attached = resolveComposerReferences(
    references,
    hostId,
    projectId,
    agent,
    projectPath,
  );
  const inlineAttached = attached.filter((entry) => !entry.attachmentKind);
  const separateAttached = attached.filter((entry) => !!entry.attachmentKind);
  const [trigger, setTrigger] = useState<ComposerTrigger | null>(null);
  const sessionMentions = useSessionMentions();
  const [sessionCandidates, setSessionCandidates] = useState<
    SessionSummaryItem[]
  >([]);
  const [hoveredSessionChip, setHoveredSessionChip] = useState<{
    anchor: HTMLElement;
    entry: ComposerReference;
  } | null>(null);
  const chipHoverTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (chipHoverTimer.current !== null) clearTimeout(chipHoverTimer.current);
    },
    [],
  );
  const [commands, setCommands] = useState<AgentSlashCommand[]>([]);
  const [commandsLoadedScope, setCommandsLoadedScope] = useState("");
  const sideAgent = !sideChat && supportsSideChatAgent(agent);
  const recognizedCommands = recognizedComposerCommands(
    commands,
    agent,
    sideChat,
    sideAgent,
  );
  const activeCommandTriggerStart =
    trigger?.kind === "commands" ? trigger.start : null;
  const richSyntax = hasRichComposerMarkdown(
    value,
    recognizedCommands,
    activeCommandTriggerStart,
  );
  const latchedRich = useRef(richSyntax);
  if (!imeActive) latchedRich.current = richSyntax;
  const richMode = !concealSubmitted && latchedRich.current;
  const inlineMode = !concealSubmitted && (richMode || !!inlineAttached.length);
  // The native editor may be replaced after the last reference is removed.
  // Restore the caret only after React has mounted the destination editor.
  const editorContext = JSON.stringify([scope, sessionId]);
  const pendingCaret = useRef<{
    context: string;
    offset: number;
    afterPath?: string;
  } | null>(null);
  function restoreCaret(offset: number, afterPath?: string) {
    pendingCaret.current = { context: editorContext, offset, afterPath };
  }
  useLayoutEffect(() => {
    composing.current = false;
    setImeActive(false);
  }, [editorContext, inlineMode, richMode, concealSubmitted]);
  function inputSelection(): InlineSelection | null {
    if (inlineMode && inlineInput.current)
      return inlineInput.current.selection();
    const element = input.current;
    return element
      ? {
          start: element.selectionStart,
          end: element.selectionEnd,
          afterPath: undefined,
          selectedPaths: [],
        }
      : {
          start: value.length,
          end: value.length,
          afterPath: undefined,
          selectedPaths: [],
        };
  }
  function focusInput(offset?: number, afterPath?: string) {
    if (inlineInput.current) {
      if (offset === undefined) inlineInput.current.focus();
      else inlineInput.current.setCaret(offset, afterPath);
    } else {
      input.current?.focus();
      if (offset !== undefined)
        input.current?.setSelectionRange(offset, offset);
    }
  }
  const [pasting, setPasting] = useState(false);
  useLayoutEffect(() => {
    const caret = pendingCaret.current;
    if (!caret) return;
    if (
      caret.context !== editorContext ||
      hidden ||
      disabled ||
      sending ||
      concealSubmitted
    ) {
      pendingCaret.current = null;
      return;
    }
    if (pasting) return;
    pendingCaret.current = null;
    focusInput(caret.offset, caret.afterPath);
  });
  const [pasteProgress, setPasteProgress] = useState("");
  const pasteOperation = useRef(0);
  const pasteBusy = useRef(false);
  const latestValue = useRef(value);
  latestValue.current = value;
  useEffect(() => {
    pasteOperation.current++;
    pasteBusy.current = false;
    setPasting(false);
    setPasteProgress("");
    setRetryFiles([]);
    pickerContext.current = null;
    setPickingFiles(false);
    setDragging(false);
    dragDepth.current = 0;
    return () => {
      pasteOperation.current++;
    };
  }, [scope, sessionId, hidden, disabled, sending, connected]);
  const [browse, setBrowse] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [selected, setSelected] = useState(0);
  const [entries, setEntries] = useState<FileEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [external, setExternal] = useState(false);
  const [externalPath, setExternalPath] = useState("");
  const [externalError, setExternalError] = useState("");
  const [externalBusy, setExternalBusy] = useState(false);
  const referenceOperation = useRef(0);
  const configVersion = useModelConfigVersion(hostId, agent);
  const activeProviderSelection = props.providerSelection ?? null;
  const catalogScope = activeProviderSelection
    ? `${scope}:${configVersion}:${JSON.stringify(activeProviderSelection)}`
    : `${scope}:${configVersion}`;
  const skillInfoCache = useRef(new Map<string, Promise<SkillInfo | null>>());
  const loadSkillInfo = useCallback(
    async (name: string): Promise<SkillInfo | null> => {
      if (!connected || !sessionId || hidden) return null;
      const cacheKey = `${catalogScope}:${sessionId}:${name}`;
      const existing = skillInfoCache.current.get(cacheKey);
      if (existing) return existing;
      const work = request(hostId, {
        method: "skill_info",
        session_id: sessionId,
        name,
      })
        .then((response) =>
          response.kind === "skill_info" ? response.skill : null,
        )
        .catch(() => {
          skillInfoCache.current.delete(cacheKey);
          return null;
        });
      skillInfoCache.current.set(cacheKey, work);
      if (skillInfoCache.current.size > 64) {
        const oldest = skillInfoCache.current.keys().next().value;
        if (oldest !== undefined) skillInfoCache.current.delete(oldest);
      }
      return work;
    },
    [catalogScope, connected, hidden, hostId, sessionId],
  );
  const currentContext = useRef("");
  const commandContext = `${catalogScope}:${sessionId}:${disabled}:${sending}:${hidden}:${connected}`;
  currentContext.current = commandContext;
  const modelCommandGeneration = useRef(0);
  useLayoutEffect(
    () => () => {
      modelCommandGeneration.current++;
    },
    [commandContext, value],
  );
  useEffect(
    () => () => {
      referenceOperation.current++;
    },
    [],
  );
  const [revision, retry] = useState(0);
  const listId = useId();
  const menu =
    !disabled &&
    !sending &&
    !hidden &&
    (addMenu || browse !== null || trigger !== null);
  const predictionKey = props.prediction
    ? JSON.stringify([editorContext, props.prediction.id])
    : null;
  const visiblePrediction =
    props.prediction?.text &&
    value === "" &&
    connected &&
    !disabled &&
    !sending &&
    !hidden &&
    !concealSubmitted &&
    !props.predictionBlocked &&
    !props.skillCreator &&
    !(props.hasContext ?? !!props.context) &&
    !props.quotes?.length &&
    !props.annotations?.length &&
    !attached.length &&
    !menu &&
    !toolbarMenuOpen &&
    !pasting &&
    !retryFiles.length &&
    !externalBusy &&
    !pickingFiles &&
    !dragging &&
    !imeActive &&
    dismissedPrediction !== predictionKey
      ? props.prediction
      : null;
  function dismissPrediction() {
    if (!visiblePrediction) return;
    setDismissedPrediction(predictionKey);
    props.onDismissPrediction?.(visiblePrediction.id);
  }
  useLayoutEffect(() => {
    const element = input.current;
    if (!element || hidden) return;
    function fit() {
      if (!element) return;
      element.style.height = "auto";
      element.style.height = `${Math.min(Math.max(element.scrollHeight, ghost.current?.scrollHeight ?? 0), 200)}px`;
    }
    fit();
    if (typeof ResizeObserver === "undefined") return;
    let width = element.clientWidth;
    const observer = new ResizeObserver(() => {
      if (element.clientWidth === width) return;
      width = element.clientWidth;
      fit();
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [value, hidden, concealSubmitted, inlineMode, visiblePrediction?.text]);
  const mode = addMenu ? "add" : browse !== null ? "files" : trigger?.kind;
  const query = browse !== null ? search : (trigger?.query ?? "");
  const slash = query.lastIndexOf("/");
  const path =
    mode === "files"
      ? (browse ?? (slash < 0 ? "" : query.slice(0, slash)))
      : "";
  const filter = (
    browse !== null ? search : slash < 0 ? query : query.slice(slash + 1)
  ).toLowerCase();
  function close() {
    if (
      !inlineMode &&
      input.current &&
      trigger?.kind === "commands" &&
      hasRichComposerMarkdown(value, recognizedCommands, null)
    ) {
      restoreCaret(input.current.selectionStart);
    }
    setAddMenu(false);
    referenceOperation.current++;
    setExternal(false);
    setExternalPath("");
    setExternalError("");
    setExternalBusy(false);
    setTrigger(null);
    setBrowse(null);
    setSearch("");
  }
  useEffect(() => {
    close();
    setCommands([]);
    setCommandsLoadedScope("");
    setNotice("");
    // A different project never inherits references; moving a project directory
    // drops stale project-relative references while keeping absolute attachments.
    if (references.scope !== scope) {
      setReferences({
        scope,
        entries: resolveComposerReferences(
          references,
          hostId,
          projectId,
          agent,
          projectPath,
        ),
      });
    }
  }, [catalogScope, scope]);
  useEffect(() => {
    if (!sending && !props.referenceState) {
      setReferences({ scope, entries: [] });
      close();
    }
  }, [sessionId]);
  useEffect(() => {
    if (hidden || disabled || sending) close();
  }, [hidden, disabled, sending]);
  useEffect(() => {
    if (!menu) return;
    const outside = (event: PointerEvent) => {
      if (!root.current?.contains(event.target as Node)) close();
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [menu]);
  useEffect(() => {
    if (!menu || mode === "add") return;
    let disposed = false;
    if (mode === "files") {
      setEntries([]);
    }
    setError("");
    setLoading(true);
    if (!connected || !projectId) {
      if (mode === "commands") {
        setCommands([]);
        setCommandsLoadedScope("");
      }
      setError("请先连接项目所在主机");
      setLoading(false);
      return;
    }
    // Debounce typed paths; the server enforces canonical project containment.
    const timer = window.setTimeout(() => {
      void request(
        hostId,
        mode === "commands"
          ? {
              method: "agent_commands",
              project_id: projectId,
              agent,
              ...(activeProviderSelection
                ? { provider_selection: activeProviderSelection }
                : {}),
            }
          : { method: "files", project_id: projectId, path },
      )
        .then((response) => {
          if (disposed) return;
          if (mode === "commands" && response.kind === "agent_commands") {
            setCommands(response.commands);
            setCommandsLoadedScope(catalogScope);
          } else if (mode === "files" && response.kind === "files")
            setEntries(response.entries);
          else throw new Error("响应格式不匹配，请更新项目所在主机的 Server");
        })
        .catch((cause) => {
          if (!disposed) {
            if (mode === "commands") {
              setCommands([]);
              setCommandsLoadedScope("");
            }
            setError(message(cause));
          }
        })
        .finally(() => {
          if (!disposed) setLoading(false);
        });
    }, 120);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
    };
  }, [
    menu,
    mode,
    hostId,
    projectId,
    projectPath,
    agent,
    connected,
    path,
    revision,
    sideChat,
    catalogScope,
  ]);
  useEffect(() => {
    const canSearchSessions =
      menu &&
      !addMenu &&
      mode === "files" &&
      browse === null &&
      slash < 0 &&
      !!sessionMentions;
    if (!canSearchSessions || !sessionMentions) {
      setSessionCandidates([]);
      return;
    }
    let disposed = false;
    const exclude = { hostId, sessionId };
    const limit = query.trim() ? 6 : 5;
    setSessionCandidates(
      sessionMentions.instantSessions(query, exclude, limit),
    );
    const timer = window.setTimeout(() => {
      void sessionMentions
        .searchSessions(query, exclude, limit)
        .then((items) => {
          if (!disposed) setSessionCandidates(items);
        })
        .catch(() => undefined);
    }, 80);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
    };
  }, [
    menu,
    addMenu,
    mode,
    browse,
    slash,
    query,
    hostId,
    sessionId,
    sessionMentions,
  ]);
  useEffect(() => {
    setSelected(0);
  }, [query, path, mode, entries, commands, sessionCandidates.length]);
  useEffect(() => {
    root.current
      ?.querySelector('[aria-selected="true"]')
      ?.scrollIntoView?.({ block: "nearest" });
  }, [selected]);
  function replaceTrigger(
    replacement: string,
    entry?: ComposerReference,
    range?: InlineSelection,
  ) {
    const selection = range ?? inputSelection();
    if (!selection) return false;
    const completing = range ? null : trigger;
    const start = completing?.start ?? selection.start;
    const end = completing?.end ?? selection.end;
    const afterIndex = attached.findIndex(
      (item) => item.path === selection.afterPath,
    );
    const selectedPaths = new Set(selection.selectedPaths);
    const next = value.slice(0, start) + replacement + value.slice(end);
    const caret = start + replacement.length;
    const delta = replacement.length - (end - start);
    let afterPath: string | undefined;
    if (entry || inlineAttached.length) {
      const shifted = attached.flatMap((item, index) => {
        if (selectedPaths.has(item.path)) return [];
        if (item.attachmentKind) return [item];
        const offset = Math.max(
          0,
          Math.min(value.length, item.inlineOffset ?? value.length),
        );
        const staysBefore =
          offset < start ||
          (offset === start && (completing !== null || index <= afterIndex));
        if (staysBefore && offset === caret) afterPath = item.path;
        return [
          {
            ...item,
            inlineOffset: staysBefore
              ? offset
              : offset >= end
                ? offset + delta
                : caret,
          },
        ];
      });
      if (entry && !shifted.some((item) => item.path === entry.path)) {
        shifted.push({ ...entry, inlineOffset: caret });
        afterPath = entry.path;
      }
      setReferences({ scope, entries: shifted });
    }
    restoreCaret(caret, afterPath);
    onChange(next);
    return true;
  }
  function attach(entry: ComposerReference) {
    if (attached.length >= 20) {
      setNotice("最多添加 20 个文件、目录或对话引用");
      return;
    }
    replaceTrigger("", entry);
    close();
    setNotice("");
  }
  function attachSessionItem(item: SessionSummaryItem) {
    attach({
      path: sessionReferencePath(item.host_id, item.session_id),
      name: item.title || "未命名对话",
      directory: false,
      sessionRef: {
        hostId: item.host_id,
        hostName: item.host_name,
        projectId: item.project_id,
        projectName: item.project_name || undefined,
        projectPath: item.project_path || undefined,
        sessionId: item.session_id,
        status: item.status,
      },
    });
  }
  async function addExternal(directory?: boolean) {
    if (externalBusy || !connected || !projectId) return;
    const context = currentContext.current;
    const operation = ++referenceOperation.current;
    const valid = () =>
      context === currentContext.current &&
      operation === referenceOperation.current;
    setExternalBusy(true);
    setExternalError("");
    try {
      const chosen =
        directory === undefined
          ? externalPath.trim()
          : await chooseReferencePath(directory);
      if (!valid() || !chosen) return;
      // The selected host validates native absolute paths before resolving them.
      // Its path rules may differ from the desktop OS (for example over SSH).
      const response = await request(hostId, {
        method: "resolve_reference",
        project_id: projectId,
        path: chosen,
      });
      if (!valid()) return;
      if (response.kind !== "file_reference")
        throw new Error("无法解析引用，请更新项目所在主机的 Server");
      attach(response.entry);
    } catch (cause) {
      if (valid()) setExternalError(message(cause));
    } finally {
      if (valid()) setExternalBusy(false);
    }
  }
  function navigate(next: string) {
    setBrowse(next);
    setSearch("");
  }
  function completeDirectory(entry: FileEntry) {
    if (browse !== null) {
      navigate(entry.path);
      return;
    }
    const selection = inputSelection();
    if (!selection) return;
    const start = trigger?.start ?? selection.start;
    const end = trigger?.end ?? selection.end;
    const replacement = `@${entry.path}/`;
    const next = value.slice(0, start) + replacement + value.slice(end);
    const caret = start + replacement.length;
    if (replaceTrigger(replacement)) {
      setTrigger(composerTrigger(next, caret));
    }
  }
  function command(name: string) {
    replaceTrigger(`/${name} `);
    close();
  }
  const panelAliases = [
    ...subagentPanelAliases,
    ...commands.filter(isNativeSubagentCommand).map((command) => command.name),
  ];
  const nativeCommands = sideChat
    ? commands.filter((command) => command.kind === "skill")
    : commands;
  const action = appCommandAction(value, nativeCommands, sideAgent);
  const localNavigation =
    sideChat && action !== "model" && action !== "effort" ? null : action;
  const groupedReferenceMenu =
    mode === "files" && browse === null && slash < 0 && !!sessionMentions;
  const sessionOptions: Option[] =
    mode === "files" && browse === null && slash < 0
      ? sessionCandidates.map((item) => {
          const hostLabel = sessionHostBadgeLabel(
            item.host_id,
            item.host_name,
            hostId,
          );
          return {
            id: `session:${item.host_id}:${item.session_id}`,
            label: item.title || "未命名对话",
            detail: hostLabel ?? "",
            section: groupedReferenceMenu ? "对话" : undefined,
            icon: "session" as const,
            choose: () => attachSessionItem(item),
          };
        })
      : [];
  const fileOptions: Option[] =
    !loading && !error
      ? entries
          .filter((item) => item.name.toLowerCase().includes(filter))
          .map((item) => ({
            id: `entry:${item.path}`,
            label: item.name,
            detail: path || "",
            section: groupedReferenceMenu ? "文件" : undefined,
            icon: item.directory ? ("folder" as const) : ("file" as const),
            choose: () =>
              item.directory && browse !== null
                ? navigate(item.path)
                : attach(item),
          }))
      : [];
  const options: Option[] =
    mode === "commands"
      ? unifiedComposerCommands(
          nativeCommands,
          sideAgent,
          !!props.onOpenSideChat,
        )
          .filter(
            (item) =>
              !sideChat ||
              item.ui_action === "model" ||
              item.ui_action === "effort" ||
              item.kind === "skill",
          )
          .filter((item) =>
            `${item.name} ${commandTitle(item, agent)} ${item.description} ${item.ui_action === "subagents" ? panelAliases.join(" ") : ""}`
              .toLowerCase()
              .includes(query.toLowerCase()),
          )
          .sort(
            (a, b) =>
              Number(b.name.toLowerCase() === query.toLowerCase()) -
                Number(a.name.toLowerCase() === query.toLowerCase()) ||
              Number(!!b.ui_action) - Number(!!a.ui_action),
          )
          .map((item) => {
            const title = commandTitle(item, agent);
            const rawDetail =
              `${item.argument_hint} ${item.description}`.trim();
            return {
              id: item.name,
              label: title,
              detail:
                title !== item.name
                  ? [title, rawDetail].filter(Boolean).join(" · ")
                  : rawDetail,
              badge: item.kind === "skill" ? "技能" : undefined,
              icon: "command" as const,
              uiAction: item.ui_action,
              choose: () => command(item.name),
            };
          })
      : [
          ...(browse !== null && path
            ? [
                {
                  id: "parent",
                  label: "上一级",
                  detail: path,
                  icon: "back" as const,
                  choose: () =>
                    navigate(path.split("/").slice(0, -1).join("/")),
                },
              ]
            : []),
          ...(browse !== null && !loading && !error && path
            ? [
                {
                  id: "attach-folder",
                  label: "引用此文件夹",
                  detail: path,
                  icon: "folder" as const,
                  choose: () =>
                    attach({
                      name: path.split("/").at(-1)!,
                      path,
                      directory: true,
                    }),
                },
              ]
            : []),
          ...sessionOptions,
          ...fileOptions,
        ];
  const index = Math.min(selected, Math.max(0, options.length - 1));
  const autocomplete = {
    "aria-autocomplete": "list" as const,
    "aria-controls": menu && !addMenu ? listId : undefined,
    "aria-expanded": menu && !addMenu,
    "aria-activedescendant":
      menu && !addMenu && options.length ? `${listId}-${index}` : undefined,
  };
  useEffect(() => {
    if (addMenu)
      root.current
        ?.querySelector<HTMLButtonElement>(".composer-add-menu button")
        ?.focus();
  }, [addMenu]);
  async function storeAttachments(
    files: File[],
    paths: string[],
    valid: () => boolean,
    longText = false,
    insertionOffset = value.length,
  ) {
    if (!connected || !projectId)
      throw new Error("请先连接项目所在主机，再添加附件");
    const count = paths.length || files.length;
    if (attached.length + count > 20)
      throw new Error("最多添加 20 个附件或引用");
    if (files.some((file) => file.size > MAX_PASTE_FILE))
      throw new Error("单个附件不能超过 64 MiB");
    const added: ComposerReference[] = [];
    for (let i = 0; i < count; i++) {
      if (!valid()) return;
      const label = `正在保存附件 ${i + 1}/${count}`;
      setPasteProgress(`${label}…`);
      const entry = paths.length
        ? await importClipboardFile(hostId, projectId, paths[i])
        : await storePastedFile(
            files[i],
            hostId,
            valid,
            (percent) => {
              if (valid())
                setPasteProgress(
                  percent === 100 && hostId !== "local"
                    ? `正在上传到远程主机 ${i + 1}/${count}…`
                    : `${label} · ${percent}%`,
                );
            },
            longText ? "text" : undefined,
          );
      if (!valid()) return;
      added.push(
        entry.attachmentKind
          ? entry
          : { ...entry, inlineOffset: insertionOffset },
      );
    }
    const pathsSeen = new Set(attached.map((entry) => entry.path));
    const unique = added.filter((entry) => {
      if (pathsSeen.has(entry.path)) return false;
      pathsSeen.add(entry.path);
      return true;
    });
    const lastInline = unique.filter((entry) => !entry.attachmentKind).at(-1);
    if (lastInline) restoreCaret(insertionOffset, lastInline.path);
    setReferences({ scope, entries: [...attached, ...unique] });
    return !!lastInline;
  }
  async function addFiles(files: File[], retrying = false) {
    if (
      !files.length ||
      disabled ||
      sending ||
      hidden ||
      pasteBusy.current ||
      externalBusy
    )
      return;
    if (retryFiles.length && !retrying) {
      setNotice("请先重试或移除未添加附件");
      return;
    }
    const context = currentContext.current;
    const operation = ++pasteOperation.current;
    const valid = () =>
      context === currentContext.current &&
      operation === pasteOperation.current;
    pasteBusy.current = true;
    setPasting(true);
    setNotice("");
    setRetryFiles([]);
    close();
    try {
      await storeAttachments(files, [], valid);
    } catch (cause) {
      if (valid()) {
        setNotice(`${message(cause)}（未添加本次附件，草稿已保留）`);
        setRetryFiles(files);
      }
    } finally {
      if (valid()) {
        pasteBusy.current = false;
        setPasting(false);
        setPasteProgress("");
        focusInput();
      }
    }
  }
  function dropFiles(event: React.DragEvent<HTMLDivElement>) {
    if (!dragHasFiles(event.dataTransfer)) return;
    event.preventDefault();
    event.stopPropagation();
    dragDepth.current = 0;
    setDragging(false);
    if (disabled || sending || hidden || pasteBusy.current || externalBusy)
      return;
    const directories = Array.from(event.dataTransfer.items ?? []).some(
      (item) => item.webkitGetAsEntry?.()?.isDirectory,
    );
    if (directories) {
      setNotice(
        "暂不支持上传文件夹，请选择其中的文件；工作区目录可通过引用添加",
      );
      return;
    }
    void addFiles(Array.from(event.dataTransfer.files));
  }
  async function paste(event: React.ClipboardEvent<HTMLElement>) {
    event.preventDefault();
    if (
      disabled ||
      sending ||
      pasteBusy.current ||
      externalBusy ||
      composing.current
    )
      return;
    const files = Array.from(event.clipboardData.files);
    const text = event.clipboardData.getData("text/plain");
    const hasHtmlType = Array.from(event.clipboardData.types ?? []).includes(
      "text/html",
    );
    const html = hasHtmlType ? event.clipboardData.getData("text/html") : "";
    const selection = inputSelection();
    if (!selection) return;
    let restoresCaret = false;
    const context = currentContext.current;
    const operation = ++pasteOperation.current;
    const valid = () =>
      context === currentContext.current &&
      operation === pasteOperation.current;
    pasteBusy.current = true;
    setPasting(true);
    setNotice("");
    setPasteProgress("正在读取剪贴板…");
    close();
    try {
      const nativePaths = await clipboardFilePaths();
      // A clipboard manager may replace the pasteboard after the paste event.
      // Keep the event's text snapshot authoritative unless it describes files.
      const textLines = text.trim().split(/\r?\n/);
      const paths =
        !text.trim() ||
        (textLines.length === nativePaths.length &&
          nativePaths.every((path, index) => {
            const line = textLines[index];
            return (
              line === path ||
              line === path.split("/").at(-1) ||
              line === `file://${path}` ||
              line === `file://${encodeURI(path)}`
            );
          }))
          ? nativePaths
          : [];
      if (!valid()) return;
      const transformed =
        !paths.length && !files.length
          ? smartPasteTransform({
              clipboardText: text,
              clipboardHtml: html,
              hasHtmlType,
              currentValue: value,
              selectionStart: selection.start,
              selectionEnd: selection.end,
            })
          : null;
      const effectiveText = transformed ?? text;
      const longText =
        !paths.length && !files.length && isLongPaste(effectiveText);
      if (!paths.length && !files.length && !longText) {
        if (!effectiveText) throw new Error("剪贴板中没有可粘贴的文本或文件");
        if (latestValue.current !== value)
          throw new Error("输入内容已变化，请重新粘贴");
        restoresCaret = replaceTrigger(
          effectiveText.replace(/\r\n?/g, "\n"),
          undefined,
          selection,
        );
        return;
      }
      const items = longText
        ? [
            new File([effectiveText], `粘贴文本-${Date.now()}.txt`, {
              type: "text/plain",
            }),
          ]
        : files;
      restoresCaret = !!(await storeAttachments(
        items,
        paths,
        valid,
        longText,
        selection.start,
      ));
    } catch (cause) {
      if (valid())
        setNotice(`${message(cause)}（未添加本次附件，剪贴板内容未改变）`);
    } finally {
      if (valid()) {
        pasteBusy.current = false;
        setPasting(false);
        setPasteProgress("");
        if (!restoresCaret)
          requestAnimationFrame(() => {
            if (valid()) focusInput();
          });
      }
    }
  }
  async function submit() {
    if (
      disabled ||
      sending ||
      submitting.current ||
      pasteBusy.current ||
      retryFiles.length
    )
      return;
    if (localNavigation) {
      await openAppCommand(localNavigation);
      return;
    }
    const nativeCommand = leadingSlashCommand(value);
    const knownEntry = nativeCommand
      ? commands.find((command) => command.name === nativeCommand)
      : undefined;
    if (sideChat && action) {
      setNotice("侧边聊天不支持 Agent 原生命令，可调用技能或输入普通消息。");
      return;
    }
    if (
      sideChat &&
      nativeCommand &&
      (knownEntry !== undefined
        ? knownEntry.kind !== "skill"
        : commandsLoadedScope === catalogScope ||
          nativeCommand === "review" ||
          (isAlwaysNativeCommand(nativeCommand) &&
            (agent === "claude" || nativeCommand !== "init")))
    ) {
      setNotice("侧边聊天不支持 Agent 原生命令，可调用技能或输入普通消息。");
      return;
    }
    if (
      sideChat &&
      nativeCommand &&
      !knownEntry &&
      (!connected || !projectId)
    ) {
      setNotice("请先连接项目所在主机");
      return;
    }
    const knownNonSkill =
      !!nativeCommand &&
      (knownEntry !== undefined
        ? knownEntry.kind !== "skill"
        : commandsLoadedScope === catalogScope &&
          isAlwaysNativeCommand(nativeCommand));
    if (knownNonSkill && props.quotes?.length) {
      setNotice("请先移除引用的文本片段，再使用 Agent 原生命令。");
      return;
    }
    if (knownNonSkill && props.annotations?.length) {
      setNotice("请先移除注释，再使用 Agent 原生命令。");
      return;
    }
    if (knownNonSkill && attached.length) {
      setNotice("Agent 命令使用原生参数，请先移除项目引用，避免改变命令含义。");
      return;
    }
    if (
      !value.trim() &&
      !attached.length &&
      !props.hasContext &&
      !props.quotes?.length
    )
      return;
    const owner = scope;
    const commandContext = currentContext.current;
    submitting.current = true;
    close();
    try {
      let catalog = commands;
      if (
        nativeCommand &&
        !knownEntry &&
        commandsLoadedScope !== catalogScope &&
        (sideChat ||
          agent !== "opencode" ||
          props.quotes?.length ||
          props.annotations?.length ||
          attached.length)
      ) {
        try {
          const response = await request(hostId, {
            method: "agent_commands",
            agent,
            project_id: projectId!,
            ...(activeProviderSelection
              ? { provider_selection: activeProviderSelection }
              : {}),
          });
          if (response.kind !== "agent_commands")
            throw new Error("无法读取原生命令列表");
          catalog = response.commands;
          if (
            currentScope.current === owner &&
            currentContext.current === commandContext
          ) {
            setCommands(response.commands);
            setCommandsLoadedScope(catalogScope);
          }
        } catch (cause) {
          if (
            currentScope.current !== owner ||
            currentContext.current !== commandContext
          )
            return;
          if (sideChat) throw cause;
          if (props.quotes?.length) {
            setNotice("请先移除引用的文本片段，再使用 Agent 原生命令。");
            return;
          }
          if (props.annotations?.length) {
            setNotice("请先移除注释，再使用 Agent 原生命令。");
            return;
          }
          if (agent !== "opencode") {
            if (attached.length) {
              setNotice(
                "Agent 命令使用原生参数，请先移除项目引用，避免改变命令含义。",
              );
              return;
            }
            throw cause;
          }
        }
        if (
          currentScope.current !== owner ||
          currentContext.current !== commandContext
        )
          return;
      }
      const uiAction = appCommandAction(value, catalog, sideAgent);
      if (
        uiAction &&
        (!sideChat || uiAction === "model" || uiAction === "effort")
      ) {
        await openAppCommand(uiAction);
        return;
      }
      const matched = nativeCommand
        ? catalog.find((command) => command.name === nativeCommand)
        : undefined;
      const isSkill = matched?.kind === "skill";
      if (sideChat && nativeCommand && !isSkill) {
        setNotice("侧边聊天不支持 Agent 原生命令，可调用技能或输入普通消息。");
        return;
      }
      if (nativeCommand && !isSkill && (agent !== "opencode" || matched)) {
        if (props.quotes?.length) {
          setNotice("请先移除引用的文本片段，再使用 Agent 原生命令。");
          return;
        }
        if (props.annotations?.length) {
          setNotice("请先移除注释，再使用 Agent 原生命令。");
          return;
        }
        if (attached.length) {
          setNotice(
            "Agent 命令使用原生参数，请先移除项目引用，避免改变命令含义。",
          );
          return;
        }
      }
      const baseText = props.skillCreator ? skillCreatorPrompt(value) : value;
      const skillPrefixLen = baseText.length - value.length;
      const formattedQuotes =
        !sideChat && props.quotes?.length
          ? props.quotes.map((quote) =>
              quote
                .split("\n")
                .map((line) => `> ${line}`)
                .join("\n"),
            )
          : [];
      const trimmedBase = baseText.trim();
      const baseLeading = baseText.length - baseText.trimStart().length;
      const quoteBlock = formattedQuotes.join("\n\n");
      const quotedText = formattedQuotes.length
        ? isSkill
          ? [trimmedBase, ...formattedQuotes].filter(Boolean).join("\n\n")
          : [
              quoteBlock,
              trimmedBase ||
                (props.annotations?.length || attached.length
                  ? ""
                  : "请结合以上侧边聊天内容继续。"),
            ]
              .filter(Boolean)
              .join("\n\n")
        : baseText;
      const positionedReferences = attached.map((entry) => {
        if (entry.attachmentKind) {
          return entry;
        }
        const rawInlineOffset = entry.inlineOffset ?? value.length;
        if (!formattedQuotes.length) {
          return {
            ...entry,
            inlineOffset: rawInlineOffset + skillPrefixLen,
          };
        }
        const offsetInTrimmedBase = Math.max(
          0,
          Math.min(
            trimmedBase.length,
            rawInlineOffset + skillPrefixLen - baseLeading,
          ),
        );
        const quotePrefixLen = isSkill
          ? 0
          : quoteBlock.length + (quoteBlock && trimmedBase ? 2 : 0);
        return {
          ...entry,
          inlineOffset: quotePrefixLen + offsetInTrimmedBase,
        };
      });
      const withQuoteManifest = formattedQuotes.length
        ? forwardedQuotePrompt(quotedText, {
            count: formattedQuotes.length,
            placement: isSkill ? "trailing" : "leading",
          })
        : quotedText;
      const prompt = referencePrompt(
        annotationPrompt(withQuoteManifest, props.annotations ?? []),
        positionedReferences,
      );
      if (
        (props.annotations?.length || (!sideChat && props.quotes?.length)) &&
        new TextEncoder().encode(prompt).length > 128 * 1024
      )
        throw new Error(
          props.quotes?.length
            ? "消息、引用文本与注释总内容过长，请缩短后再发送。"
            : "消息与注释总内容过长，请缩短后再发送。",
        );
      if (sessionMentions && attached.some((entry) => !!entry.sessionRef)) {
        await sessionMentions.stageSessionSnapshots(hostId, attached);
      }
      if (await onSubmit(prompt)) {
        if (!props.referenceState && currentScope.current === owner)
          setReferences({ scope: owner, entries: [] });
        setNotice("");
      }
    } catch (cause) {
      if (currentScope.current === owner) setNotice(message(cause));
    } finally {
      submitting.current = false;
    }
  }
  async function openAppCommand(action: AppCommandAction) {
    close();
    if (action === "side") {
      if (!props.onOpenSideChat) {
        setNotice(
          "侧边聊天需要已开始的 Claude Code、Codex 或 Traex 主会话，且执行主机的 Server 须支持此功能。",
        );
        return;
      }
      const owner = currentContext.current;
      submitting.current = true;
      try {
        if (
          (await props.onOpenSideChat(value.trim().replace(/^\/\S+\s*/, ""))) &&
          currentContext.current === owner &&
          latestValue.current === value
        ) {
          onChange("");
          setNotice("");
        }
      } finally {
        submitting.current = false;
      }
      return;
    }
    if (action === "subagents") {
      if (!props.onOpenSubagents) {
        setNotice("无法打开子智能体面板");
        return;
      }
      props.onOpenSubagents();
    } else {
      const generation = modelCommandGeneration.current;
      const isCurrent = () => modelCommandGeneration.current === generation;
      const result = props.onOpenModelSettings
        ? props.onOpenModelSettings(action, isCurrent)
        : "无法打开模型设置";
      const error = result instanceof Promise ? await result : result;
      if (!isCurrent()) return;
      if (error) {
        setNotice(error);
        return;
      }
    }
    if (hasCommandArguments(value))
      setNotice(
        action === "subagents"
          ? subagentPanelArgumentNotice
          : `已打开${action === "model" ? "模型" : "思考强度"}菜单；请在菜单中选择，输入内容已保留。`,
      );
    else {
      onChange("");
      setNotice("");
    }
  }
  function keys(event: React.KeyboardEvent) {
    if (
      event.nativeEvent.isComposing ||
      composing.current ||
      event.keyCode === 229
    )
      return;
    if (menu) {
      if (addMenu && event.key !== "Escape") return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        close();
        focusInput();
        return;
      }
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        setSelected(
          (index + (event.key === "ArrowDown" ? 1 : -1) + options.length) %
            Math.max(1, options.length),
        );
        return;
      }
      if (
        (event.key === "Enter" && !event.shiftKey) ||
        (event.key === "Tab" &&
          !event.shiftKey &&
          !event.ctrlKey &&
          !event.metaKey &&
          !event.altKey)
      ) {
        event.preventDefault();
        const option = options[index];
        const entry = entries.find(
          (item) => `entry:${item.path}` === option?.id,
        );
        if (event.key === "Tab") {
          if (entry?.directory) completeDirectory(entry);
          else if (entry) attach(entry);
          else option?.choose();
        } else if (entry) {
          attach(entry);
        } else {
          option?.choose();
        }
        return;
      }
    }
    if (
      !menu &&
      visiblePrediction &&
      !submitting.current &&
      !pasteBusy.current &&
      !root.current?.querySelector(EXPANDED_TOOLBAR_CONTROL)
    ) {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        dismissPrediction();
        return;
      }
      if (
        event.key === "Tab" &&
        !event.shiftKey &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        latestValue.current === "" &&
        input.current?.value === ""
      ) {
        event.preventDefault();
        dismissPrediction();
        replaceTrigger(visiblePrediction.text, undefined, {
          start: 0,
          end: 0,
          selectedPaths: [],
        });
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void submit();
    }
  }
  return (
    <div
      className={`composer ${!connected ? "disabled" : ""}${dragging ? " composer-dragging" : ""}`}
      ref={root}
      onDragEnter={(event) => {
        if (!dragHasFiles(event.dataTransfer)) return;
        event.preventDefault();
        if (
          !disabled &&
          !sending &&
          !hidden &&
          !pasteBusy.current &&
          !externalBusy
        ) {
          dragDepth.current++;
          setDragging(true);
        }
      }}
      onDragOver={(event) => {
        if (!dragHasFiles(event.dataTransfer)) return;
        event.preventDefault();
        event.dataTransfer.dropEffect =
          disabled || sending || hidden || pasting || externalBusy
            ? "none"
            : "copy";
      }}
      onDragLeave={(event) => {
        event.preventDefault();
        dragDepth.current = Math.max(0, dragDepth.current - 1);
        if (!dragDepth.current) setDragging(false);
      }}
      onDrop={dropFiles}
      onMouseOver={(event) => {
        const target = event.target as Element | null;
        const chip = target?.closest<HTMLElement>(
          "[data-session-reference-path]",
        );
        if (!chip) return;
        const refPath = chip.dataset.sessionReferencePath;
        const entry = inlineAttached.find(
          (item) => item.path === refPath && !!item.sessionRef,
        );
        if (!entry?.sessionRef) return;
        if (hoveredSessionChip?.anchor === chip) return;
        if (chipHoverTimer.current !== null)
          clearTimeout(chipHoverTimer.current);
        chipHoverTimer.current = setTimeout(() => {
          chipHoverTimer.current = null;
          if (chip.isConnected) {
            setHoveredSessionChip({ anchor: chip, entry });
          }
        }, 350);
      }}
      onMouseOut={(event) => {
        const target = event.target as Element | null;
        const chip = target?.closest<HTMLElement>(
          "[data-session-reference-path]",
        );
        if (!chip) return;
        const related = event.relatedTarget as Node | null;
        if (related && chip.contains(related)) return;
        if (chipHoverTimer.current !== null) {
          clearTimeout(chipHoverTimer.current);
          chipHoverTimer.current = null;
        }
        setHoveredSessionChip((prev) => (prev?.anchor === chip ? null : prev));
      }}
      onClickCapture={(event) => {
        const target = event.target as Element | null;
        if (target?.closest("button[data-remove-reference]")) {
          setHoveredSessionChip(null);
          return;
        }
        const chip = target?.closest<HTMLElement>(
          "[data-session-reference-path]",
        );
        if (!chip || !sessionMentions) return;
        const refPath = chip.dataset.sessionReferencePath;
        const entry = inlineAttached.find(
          (item) => item.path === refPath && !!item.sessionRef,
        );
        if (entry?.sessionRef) {
          event.preventDefault();
          event.stopPropagation();
          setHoveredSessionChip(null);
          void sessionMentions.openSessionReference(entry.sessionRef);
        }
      }}
    >
      {(props.winterDecor !== undefined ||
        props.runningStream !== undefined) && (
        <ComposerWinterDecor
          effect={props.welcomeEffect}
          active={!!props.winterDecor && !menu && !dragging}
          runningStream={!!props.runningStream && !menu && !dragging}
          instantExit={props.winterInstantExit}
        />
      )}
      <input
        type="file"
        multiple
        hidden
        ref={fileInput}
        aria-label="选择本机附件"
        onChange={(event) => {
          const files = Array.from(event.currentTarget.files ?? []);
          event.currentTarget.value = "";
          if (pickerContext.current === currentContext.current)
            void addFiles(files);
          pickerContext.current = null;
          setPickingFiles(false);
        }}
      />
      {dragging && (
        <div className="composer-drop-hint" role="status">
          松开以添加附件
        </div>
      )}
      {menu && addMenu && (
        <div
          className="composer-menu composer-add-menu"
          role="menu"
          aria-label="添加文件"
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              keys(event);
              return;
            }
            if (event.key === "Tab") {
              close();
              return;
            }
            if (event.key === "ArrowDown" || event.key === "ArrowUp") {
              event.preventDefault();
              const buttons = Array.from(
                event.currentTarget.querySelectorAll<HTMLButtonElement>(
                  "button:not(:disabled)",
                ),
              );
              const index = buttons.indexOf(
                document.activeElement as HTMLButtonElement,
              );
              buttons[
                (index +
                  (event.key === "ArrowDown" ? 1 : -1) +
                  buttons.length) %
                  buttons.length
              ]?.focus();
            }
          }}
        >
          <button
            role="menuitem"
            disabled={
              !connected || !projectId || pasting || !!retryFiles.length
            }
            onClick={() => {
              pickerContext.current = currentContext.current;
              setPickingFiles(true);
              close();
              fileInput.current?.click();
            }}
          >
            <FileText size={16} />
            <span>
              添加本机文件…<small>从这台电脑选择文件，可多选</small>
            </span>
          </button>
          <button
            role="menuitem"
            disabled={!connected || !projectId || pasting}
            onClick={() => {
              close();
              setBrowse("");
              focusInput();
            }}
          >
            <Folder size={16} />
            <span>
              引用工作区文件…
              <small>
                {hostId === "local"
                  ? "浏览本机工作区，仅引用路径"
                  : "浏览远程工作区，仅引用路径"}
              </small>
            </span>
          </button>
        </div>
      )}
      {menu && !addMenu && (
        <div
          className={`composer-menu${mode === "commands" ? " composer-command-menu" : ""}`}
          onKeyDown={keys}
        >
          {external && mode === "files" ? (
            <div
              className="composer-external-path"
              onKeyDown={(event) => {
                event.stopPropagation();
                if (event.key === "Escape") {
                  close();
                  focusInput();
                }
                if (
                  event.key === "Enter" &&
                  !event.nativeEvent.isComposing &&
                  event.keyCode !== 229
                ) {
                  event.preventDefault();
                  void addExternal();
                }
              }}
            >
              <label className="composer-menu-search">
                <Folder size={14} aria-hidden="true" />
                <input
                  autoFocus
                  aria-label="引用绝对路径"
                  placeholder={
                    hostId === "local"
                      ? "/Users/你/文件或目录"
                      : "/home/user/文件或目录（远程主机）"
                  }
                  value={externalPath}
                  onChange={(event) => setExternalPath(event.target.value)}
                  disabled={externalBusy}
                />
              </label>
              <button
                disabled={externalBusy || !externalPath.trim() || !connected}
                onClick={() => void addExternal()}
              >
                {externalBusy ? "正在检查…" : "添加引用"}
              </button>
            </div>
          ) : (
            browse !== null && (
              <label className="composer-menu-search">
                <Search size={14} aria-hidden="true" />
                <input
                  autoFocus
                  aria-label="搜索当前目录"
                  placeholder={path ? `筛选 ${path}…` : "搜索当前目录…"}
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                  aria-controls={listId}
                  aria-activedescendant={
                    options.length ? `${listId}-${index}` : undefined
                  }
                />
              </label>
            )
          )}
          <div
            hidden={external && mode === "files"}
            role="listbox"
            id={listId}
            aria-label={mode === "commands" ? "斜杠命令" : "项目引用"}
            className="composer-menu-list"
          >
            {options.map((option, i) => {
              const Icon =
                option.icon === "session"
                  ? MessageCircle
                  : option.icon === "folder"
                    ? Folder
                    : option.icon === "file"
                      ? FileText
                      : option.icon === "back"
                        ? ArrowLeft
                        : option.badge
                          ? Box
                          : option.uiAction === "model"
                            ? Cpu
                            : option.uiAction === "effort"
                              ? SlidersHorizontal
                              : option.uiAction === "subagents"
                                ? GitFork
                                : option.uiAction === "side"
                                  ? MessageSquare
                                  : Terminal;
              const folderEntry =
                option.icon === "folder" && option.id.startsWith("entry:")
                  ? entries.find((item) => `entry:${item.path}` === option.id)
                  : undefined;
              const showSection =
                option.section && option.section !== options[i - 1]?.section;
              return (
                <Fragment key={option.id}>
                  {showSection && (
                    <div
                      className="composer-menu-section-label"
                      role="presentation"
                    >
                      {option.section}
                    </div>
                  )}
                  <div
                    id={`${listId}-${i}`}
                    title={
                      option.id.startsWith("entry:")
                        ? option.id.slice(6)
                        : option.icon === "command"
                          ? [option.id, option.detail]
                              .filter(Boolean)
                              .join(" · ")
                          : `${option.label} ${option.detail}`.trim()
                    }
                    role="option"
                    aria-selected={i === index}
                    onMouseEnter={() => setSelected(i)}
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={option.choose}
                    className={`composer-menu-option${option.icon === "session" ? " composer-menu-option--session" : ""}`}
                  >
                    <Icon
                      size={option.icon === "session" ? 15 : 14.5}
                      strokeWidth={1.75}
                      aria-hidden="true"
                    />
                    <span className="composer-menu-option-primary">
                      {option.icon === "command" ? option.id : option.label}
                    </span>
                    {option.badge && (
                      <Badge className="composer-command-badge">
                        {option.badge}
                      </Badge>
                    )}
                    {option.detail && <small>{option.detail}</small>}
                    {folderEntry && (
                      <span
                        className="composer-menu-folder-drill"
                        aria-hidden="true"
                        onClick={(event) => {
                          event.stopPropagation();
                          completeDirectory(folderEntry);
                        }}
                      >
                        {i === index && (
                          <span className="composer-menu-hint">Tab</span>
                        )}
                        <ChevronRight size={13.5} />
                      </span>
                    )}
                  </div>
                </Fragment>
              );
            })}
            {loading && (
              <>
                {groupedReferenceMenu && sessionOptions.length > 0 && (
                  <div
                    className="composer-menu-section-label"
                    role="presentation"
                  >
                    文件
                  </div>
                )}
                <p role="status">
                  {mode === "commands"
                    ? "正在读取命令与技能…"
                    : "正在读取项目目录…"}
                </p>
              </>
            )}
            {error && !sessionOptions.length && (
              <div className="composer-menu-error" role="alert">
                {error}
                <button onClick={() => retry((n) => n + 1)}>重试</button>
              </div>
            )}
            {!loading && !error && !options.length && (
              <p>
                没有匹配项
                {mode === "files" && "，可输入目录路径继续查找"}
                {mode === "commands" &&
                  !sideChat &&
                  "，以当前 Agent 返回的命令与技能为准"}
              </p>
            )}
          </div>
          {mode === "files" && (
            <div
              className="composer-reference-actions"
              onKeyDown={(event) => {
                event.stopPropagation();
                if (event.key === "Escape") {
                  close();
                  focusInput();
                }
              }}
            >
              {externalError && <p role="alert">{externalError}</p>}
              {hostId === "local" && external && (
                <>
                  <button
                    disabled={externalBusy || !connected}
                    onClick={() => void addExternal(false)}
                  >
                    <FileText size={14.5} />
                    选择文件并引用…
                  </button>
                  <button
                    disabled={externalBusy || !connected}
                    onClick={() => void addExternal(true)}
                  >
                    <Folder size={14.5} />
                    选择文件夹并引用…
                  </button>
                </>
              )}
              <button
                disabled={externalBusy}
                onClick={() => {
                  setExternal((current) => !current);
                  setExternalError("");
                }}
              >
                <Folder size={14.5} aria-hidden="true" />
                {external
                  ? "返回项目目录"
                  : hostId === "local"
                    ? "引用本机路径…"
                    : "引用远程路径…"}
              </button>
            </div>
          )}
        </div>
      )}
      {props.skillCreator && !concealSubmitted && (
        <div
          className="composer-skill-preset"
          role="group"
          aria-label="已选择技能"
        >
          <span title="Continue 内置的技能创建指引；发送需求后创建全局技能">
            <Box size={16} />
            Skill Creator
            <button
              disabled={sending || pasting}
              aria-label="移除 Skill Creator"
              onClick={() => {
                props.onRemoveSkillCreator?.();
                focusInput();
              }}
            >
              <X size={13} />
            </button>
          </span>
        </div>
      )}
      <ImageGallery scope={scope} active={!hidden}>
        {!!separateAttached.length && !concealSubmitted && (
          <div className="composer-references" aria-label="已添加附件和引用">
            {separateAttached.map((entry) => (
              <span key={entry.path} title={entry.path}>
                <small className="composer-reference-kind">
                  {entry.attachmentKind ? "附件" : "引用"}
                </small>
                {!entry.directory && referenceKind(entry) === "image" ? (
                  <AttachmentImage
                    reference={entry}
                    variant="chip"
                    hostId={hostId}
                    projectId={projectId}
                    projectPath={projectPath}
                    sessionId={sessionId}
                    connected={connected}
                    active={!hidden}
                    onOpen={close}
                  />
                ) : (
                  <>
                    {entry.directory ? (
                      <Folder size={14} />
                    ) : entry.attachmentKind === "video" ? (
                      <FileVideo size={14} />
                    ) : (
                      <FileText size={14} />
                    )}
                    <span>
                      {entry.attachmentKind && !entry.directory
                        ? entry.name
                        : entry.path}
                    </span>
                  </>
                )}
                <button
                  disabled={sending || pasting}
                  aria-label={`${entry.attachmentKind ? "移除附件" : "移除引用"} ${entry.path}`}
                  onClick={() =>
                    setReferences({
                      scope,
                      entries: attached.filter(
                        (item) => item.path !== entry.path,
                      ),
                    })
                  }
                >
                  <X size={13} />
                </button>
              </span>
            ))}
          </div>
        )}
        {!concealSubmitted && props.context}
        {inlineMode ? (
          richMode ? (
            <ComposerRichInput
              key={`${editorContext}:rich`}
              ref={inlineInput}
              value={value}
              references={inlineAttached}
              currentHostId={hostId}
              recognizedCommands={recognizedCommands}
              activeCommandTriggerStart={activeCommandTriggerStart}
              label={props.inputLabel ?? "任务输入"}
              placeholder={placeholder}
              disabled={disabled || sending || pasting}
              autocomplete={autocomplete}
              onEdit={(text, entries, caret) => {
                if (
                  caret &&
                  !hasRichComposerMarkdown(text, recognizedCommands, null)
                )
                  restoreCaret(caret.start, caret.afterPath);
                if (text !== value) onChange(text);
                const paths = new Map(
                  entries.map((entry) => [entry.path, entry]),
                );
                const next = attached
                  .map((entry) =>
                    entry.attachmentKind ? entry : paths.get(entry.path),
                  )
                  .filter((entry): entry is ComposerReference => !!entry);
                if (
                  next.length !== attached.length ||
                  next.some(
                    (entry, index) =>
                      entry.inlineOffset !== attached[index].inlineOffset,
                  )
                )
                  setReferences({ scope, entries: next });
                setNotice("");
              }}
              onPaste={(event) => void paste(event)}
              onKeyDown={keys}
              onInputState={(text, offset) => {
                setBrowse(null);
                setAddMenu(false);
                setTrigger(
                  composing.current ? null : composerTrigger(text, offset),
                );
              }}
              onCompositionStart={() => {
                composing.current = true;
                setImeActive(true);
                close();
              }}
              onCompositionEnd={(text, offset) => {
                composing.current = false;
                setImeActive(false);
                const nextTrigger = composerTrigger(text, offset);
                const nextCmdStart =
                  nextTrigger?.kind === "commands" ? nextTrigger.start : null;
                if (
                  !hasRichComposerMarkdown(
                    text,
                    recognizedCommands,
                    nextCmdStart,
                  )
                )
                  restoreCaret(Math.max(0, offset));
                setTrigger(nextTrigger);
              }}
              renderImage={(entry) => (
                <AttachmentImage
                  reference={entry}
                  variant="chip"
                  hostId={hostId}
                  projectId={projectId}
                  projectPath={projectPath}
                  sessionId={sessionId}
                  connected={connected}
                  active={!hidden}
                  onOpen={close}
                />
              )}
              loadSkillInfo={loadSkillInfo}
            />
          ) : (
            <InlineReferenceInput
              key={editorContext}
              ref={inlineInput}
              value={value}
              references={inlineAttached}
              currentHostId={hostId}
              label={props.inputLabel ?? "任务输入"}
              disabled={disabled || sending || pasting}
              autocomplete={autocomplete}
              onEdit={(text, entries, caret) => {
                const nextTrigger =
                  caret && !composing.current
                    ? composerTrigger(text, caret.start)
                    : null;
                const nextCmdStart =
                  nextTrigger?.kind === "commands" ? nextTrigger.start : null;
                if (
                  caret &&
                  (!entries.length ||
                    hasRichComposerMarkdown(
                      text,
                      recognizedCommands,
                      nextCmdStart,
                    ))
                )
                  restoreCaret(caret.start, caret.afterPath);
                if (text !== value) onChange(text);
                const paths = new Map(
                  entries.map((entry) => [entry.path, entry]),
                );
                const next = attached
                  .map((entry) =>
                    entry.attachmentKind ? entry : paths.get(entry.path),
                  )
                  .filter((entry): entry is ComposerReference => !!entry);
                if (
                  next.length !== attached.length ||
                  next.some(
                    (entry, index) =>
                      entry.inlineOffset !== attached[index].inlineOffset,
                  )
                )
                  setReferences({ scope, entries: next });
                setNotice("");
              }}
              onPaste={(event) => void paste(event)}
              onKeyDown={keys}
              onInputState={(text, offset) => {
                setBrowse(null);
                setAddMenu(false);
                setTrigger(
                  composing.current ? null : composerTrigger(text, offset),
                );
              }}
              onCompositionStart={() => {
                composing.current = true;
                setImeActive(true);
                close();
              }}
              onCompositionEnd={(text, offset) => {
                composing.current = false;
                setImeActive(false);
                const nextTrigger = composerTrigger(text, offset);
                const nextCmdStart =
                  nextTrigger?.kind === "commands" ? nextTrigger.start : null;
                if (
                  hasRichComposerMarkdown(
                    text,
                    recognizedCommands,
                    nextCmdStart,
                  )
                )
                  restoreCaret(offset);
                setTrigger(nextTrigger);
              }}
              renderImage={(entry) => (
                <AttachmentImage
                  reference={entry}
                  variant="chip"
                  hostId={hostId}
                  projectId={projectId}
                  projectPath={projectPath}
                  sessionId={sessionId}
                  connected={connected}
                  active={!hidden}
                  onOpen={close}
                />
              )}
            />
          )
        ) : (
          <div className="composer-editor">
            {visiblePrediction && (
              <div
                className="composer-prediction"
                id={`${listId}-prediction-body`}
                ref={ghost}
                /* Explicitly described by the editor, not a separate browse stop. */
                aria-hidden="true"
              >
                {visiblePrediction.text}
              </div>
            )}
            <textarea
              ref={input}
              /* Remount across conceal transitions: a fresh node carries no IME
           composition state, so an engine cannot replay the submitted text
           into the cleared field after re-enabling it. */
              key={concealSubmitted ? "concealed" : "editing"}
              rows={1}
              aria-label={props.inputLabel ?? "任务输入"}
              {...autocomplete}
              placeholder={visiblePrediction ? "" : placeholder}
              aria-describedby={
                visiblePrediction
                  ? `${listId}-prediction-body ${listId}-prediction-hint`
                  : undefined
              }
              value={concealSubmitted ? "" : value}
              disabled={disabled || sending || pasting}
              onPaste={(event) => void paste(event)}
              onChange={(event) => {
                const nextValue = event.target.value;
                const caretOffset = event.target.selectionStart;
                const nextTrigger = composing.current
                  ? null
                  : composerTrigger(nextValue, caretOffset);
                const nextCmdStart =
                  nextTrigger?.kind === "commands" ? nextTrigger.start : null;
                if (
                  !composing.current &&
                  hasRichComposerMarkdown(
                    nextValue,
                    recognizedCommands,
                    nextCmdStart,
                  )
                ) {
                  restoreCaret(caretOffset);
                }
                onChange(nextValue);
                setNotice("");
                setBrowse(null);
                setAddMenu(false);
                setTrigger(nextTrigger);
              }}
              onClick={(event) => {
                const el = event.currentTarget;
                setTrigger(composerTrigger(el.value, el.selectionStart));
                setBrowse(null);
              }}
              onKeyUp={(event) => {
                if (
                  ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)
                )
                  setTrigger(
                    composerTrigger(
                      event.currentTarget.value,
                      event.currentTarget.selectionStart,
                    ),
                  );
              }}
              onCompositionStart={() => {
                composing.current = true;
                setImeActive(true);
                close();
              }}
              onCompositionEnd={(event) => {
                composing.current = false;
                setImeActive(false);
                setTrigger(
                  composerTrigger(
                    event.currentTarget.value,
                    event.currentTarget.selectionStart,
                  ),
                );
              }}
              onKeyDown={keys}
            />
          </div>
        )}
      </ImageGallery>
      {pasting && (
        <div className="composer-notice" role="status">
          {pasteProgress}
        </div>
      )}
      {notice && (
        <div className="composer-notice" role="status">
          {notice}
        </div>
      )}
      {!!retryFiles.length && !pasting && (
        <div className="composer-attachment-retry">
          <button
            disabled={disabled || sending || !connected}
            onClick={() => void addFiles(retryFiles, true)}
          >
            重试添加附件
          </button>
          <button
            disabled={disabled || sending}
            onClick={() => {
              setRetryFiles([]);
              setNotice("");
            }}
          >
            移除未添加附件
          </button>
        </div>
      )}
      <div className="composer-toolbar">
        {visiblePrediction && (
          <span
            className="composer-prediction-hint"
            id={`${listId}-prediction-hint`}
          >
            Tab 插入
          </span>
        )}
        <button
          className="icon-button composer-add"
          title="添加附件或引用工作区文件"
          aria-label="添加文件"
          aria-haspopup="menu"
          aria-expanded={menu && addMenu}
          disabled={disabled || sending || pasting}
          onClick={() => {
            const open = !menu;
            close();
            setAddMenu(open);
          }}
        >
          <Plus size={16} />
        </button>
        {toolbar(
          () => void submit(),
          !pasting &&
            !retryFiles.length &&
            (!!value.trim() ||
              !!attached.length ||
              !!props.hasContext ||
              !!props.quotes?.length),
          localNavigation,
        )}
      </div>
      {hoveredSessionChip && hoveredSessionChip.entry.sessionRef && !menu && (
        <SessionChipTooltip
          anchor={hoveredSessionChip.anchor}
          title={hoveredSessionChip.entry.name}
          sessionRef={
            sessionMentions
              ? sessionMentions.resolveSessionMeta(
                  hoveredSessionChip.entry.sessionRef,
                )
              : hoveredSessionChip.entry.sessionRef
          }
          canOpen={!!sessionMentions}
        />
      )}
    </div>
  );
}
