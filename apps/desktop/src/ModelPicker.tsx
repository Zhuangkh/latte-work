import {
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type Ref,
} from "react";
import * as api from "./api";
import { useModelConfigVersion } from "./modelConfigVersion";
import { modelOptions } from "./modelOptions";
import { modelSelectionScope } from "./modelSelectionScope";
import {
  ModelSelector,
  type ModelOption,
  type ModelSelectorHandle,
  type ProviderMenuOption,
} from "./ModelSelector";
import type {
  Effort,
  ProviderProtocol,
  ProviderSelection,
  Response,
} from "./protocol";
import { useStatusIssues } from "./statusNotices";

const { request, message } = api;

function getAgentProvidersFn():
  ((hostId: string) => Promise<Response>) | undefined {
  try {
    return typeof api.agentProviders === "function"
      ? api.agentProviders
      : undefined;
  } catch {
    return undefined;
  }
}

function getAuthorizeHostProviderFn():
  | ((hostId: string, agent: string, providerId: string) => Promise<void>)
  | undefined {
  try {
    return typeof api.authorizeHostProvider === "function"
      ? api.authorizeHostProvider
      : undefined;
  } catch {
    return undefined;
  }
}

export interface ModelPickerHandle {
  /** Null means opened; an error preserves the command draft. */
  openMenu: (
    target: "model" | "effort",
    isCurrent?: () => boolean,
  ) => string | null | Promise<string | null>;
}

type Catalog = Extract<Response, { kind: "models" }>;
type ProvidersCatalog = Extract<Response, { kind: "providers" }>;
type SettledModelEntry = {
  conversationKey: string;
  hostId: string;
  projectId: string;
  agent: string;
  model: string;
};

const CLI_PROVIDER_LABEL = "沿用 Agent CLI 配置";
const effortContextChanged = "模型设置已变化，请重新打开思考强度菜单。";
const MAX_SETTLED_SCOPES = 64;

function sameProviderSelection(
  a: ProviderSelection | null | undefined,
  b: ProviderSelection | null | undefined,
): boolean {
  if (!a && !b) return true;
  if (!a || !b || a.mode !== b.mode) return false;
  if (a.mode === "cli" && b.mode === "cli") return true;
  return (
    a.mode === "provider" &&
    b.mode === "provider" &&
    a.provider_id === b.provider_id
  );
}

function updateSettledModels(
  current: Record<string, SettledModelEntry>,
  scope: string,
  conversationKey: string,
  hostId: string,
  projectId: string,
  agent: string,
  model: string | null,
  clearProjectScope = false,
): Record<string, SettledModelEntry> {
  const shouldDrop = ([key, entry]: [string, SettledModelEntry]) =>
    key === scope ||
    (clearProjectScope &&
      entry.hostId === hostId &&
      entry.agent === agent &&
      (!projectId || entry.projectId === projectId));
  if (!model) {
    if (!Object.entries(current).some(shouldDrop)) return current;
    return Object.fromEntries(
      Object.entries(current).filter((item) => !shouldDrop(item)),
    );
  }
  const existing = current[scope];
  if (
    !clearProjectScope &&
    existing &&
    existing.model === model &&
    existing.conversationKey === conversationKey
  ) {
    return current;
  }
  const entries = Object.entries(current).filter((item) => !shouldDrop(item));
  const trimmed =
    entries.length >= MAX_SETTLED_SCOPES
      ? entries.slice(entries.length - MAX_SETTLED_SCOPES + 1)
      : entries;
  return Object.fromEntries([
    ...trimmed,
    [scope, { conversationKey, hostId, projectId, agent, model }],
  ]);
}

function pruneConversationEntries(
  current: Record<string, SettledModelEntry>,
  firstConversationKey: string,
  secondConversationKey: string,
): Record<string, SettledModelEntry> {
  const entries = Object.entries(current);
  const kept = entries.filter(
    ([, entry]) =>
      entry.conversationKey !== firstConversationKey &&
      entry.conversationKey !== secondConversationKey,
  );
  return kept.length === entries.length ? current : Object.fromEntries(kept);
}

export function ModelPicker({
  hostId,
  projectId,
  projectPath,
  agent,
  conversationKey,
  connected,
  settingsOpen,
  isNewTask = false,
  preserveUnavailableModel = false,
  providerProtocols,
  providerLocked,
  providerSelection,
  lockedProviderName,
  onProviderSelectionChange,
  onProviderSelectionFallback,
  onResolvedProviderChange,
  value,
  onChange,
  onProviderFallback,
  effort,
  onEffortChange,
  onEffortInvalid,
  disabled,
  onReadyChange,
  ref,
}: {
  hostId: string;
  projectId?: string;
  projectPath?: string;
  agent: string;
  conversationKey?: string;
  connected: boolean;
  settingsOpen: boolean;
  isNewTask?: boolean;
  preserveUnavailableModel?: boolean;
  providerProtocols?: readonly ProviderProtocol[];
  providerLocked?: boolean;
  providerSelection?: ProviderSelection | null;
  lockedProviderName?: string | null;
  onProviderSelectionChange?: (selection: ProviderSelection | null) => void;
  onProviderSelectionFallback?: (selection: ProviderSelection | null) => void;
  onResolvedProviderChange?: (resolved: {
    selection: ProviderSelection | null;
    name: string | null;
  }) => void;
  value: string | null;
  onChange: (model: string | null) => void;
  onProviderFallback?: (model: string | null) => void;
  effort: Effort | null;
  onEffortChange: (effort: Effort | null) => void;
  onEffortInvalid?: () => void;
  disabled: boolean;
  onReadyChange?: (state: { scope: string; ready: boolean }) => void;
  ref?: Ref<ModelPickerHandle>;
}) {
  const selector = useRef<ModelSelectorHandle>(null);
  const configVersion = useModelConfigVersion(hostId, agent);
  const normalizedConversationKey = conversationKey ?? "";
  const normalizedProjectId = projectId ?? "";
  const isProviderLocked = providerLocked ?? preserveUnavailableModel;
  const activeProviderSelection = providerSelection ?? null;
  const baseScopeItems =
    projectPath === undefined
      ? [hostId, projectId, agent]
      : [hostId, projectId, projectPath, agent];
  const scope = JSON.stringify(
    activeProviderSelection
      ? [...baseScopeItems, activeProviderSelection]
      : baseScopeItems,
  );
  const conversationScope = JSON.stringify([scope, normalizedConversationKey]);
  const latestScope = useRef({
    conversationScope,
    conversationKey: normalizedConversationKey,
    preserveUnavailableModel,
    hostId,
    projectId: normalizedProjectId,
    agent,
  });
  latestScope.current = {
    conversationScope,
    conversationKey: normalizedConversationKey,
    preserveUnavailableModel,
    hostId,
    projectId: normalizedProjectId,
    agent,
  };

  const [loaded, setCatalog] = useState<{
    scope: string;
    configVersion: number;
    model: string | null;
    catalog: Catalog;
  }>();
  const [providersState, setProvidersState] = useState<{
    hostId: string;
    configVersion: number;
    status: "loaded" | "unavailable" | "error";
    catalog?: ProvidersCatalog;
    error?: string;
  }>();
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const [loading, setLoading] = useState(false);
  const [settledRetry, setSettledRetry] = useState(-1);
  const providerAuthScopeKey = JSON.stringify([
    hostId,
    normalizedProjectId,
    agent,
    normalizedConversationKey,
  ]);
  const activeProviderAuthRef = useRef<{
    scopeKey: string;
    cancelled: boolean;
  } | null>(null);
  const [trackedAuthScope, setTrackedAuthScope] =
    useState(providerAuthScopeKey);
  const [pendingProviderAuth, setPendingProviderAuth] = useState<{
    scopeKey: string;
    targetId: string;
    status: "pending" | "error";
    error?: string;
  } | null>(null);
  if (trackedAuthScope !== providerAuthScopeKey) {
    setTrackedAuthScope(providerAuthScopeKey);
    if (pendingProviderAuth !== null) {
      setPendingProviderAuth(null);
    }
  } else if (isProviderLocked && pendingProviderAuth !== null) {
    setPendingProviderAuth(null);
  }
  useLayoutEffect(() => {
    return () => {
      if (activeProviderAuthRef.current) {
        activeProviderAuthRef.current.cancelled = true;
        activeProviderAuthRef.current = null;
      }
    };
  }, [providerAuthScopeKey, isProviderLocked]);
  const currentProviderAuth =
    !isProviderLocked &&
    trackedAuthScope === providerAuthScopeKey &&
    pendingProviderAuth?.scopeKey === providerAuthScopeKey
      ? pendingProviderAuth
      : null;
  const providerAuthLoading = currentProviderAuth?.status === "pending";
  const providerAuthError =
    currentProviderAuth?.status === "error"
      ? (currentProviderAuth.error ?? "无法授权当前主机使用所选 Provider")
      : "";
  const lastResolvedSelectionRef = useRef<ProviderSelection | null>(null);
  const [settledModels, setSettledModels] = useState<
    Record<string, SettledModelEntry>
  >({});
  const [draftTracking, setDraftTracking] = useState({
    preserveUnavailableModel,
    conversationKey: normalizedConversationKey,
  });

  if (
    draftTracking.preserveUnavailableModel !== preserveUnavailableModel ||
    draftTracking.conversationKey !== normalizedConversationKey
  ) {
    const exitedDraftKey =
      !draftTracking.preserveUnavailableModel && preserveUnavailableModel
        ? draftTracking.conversationKey
        : null;
    setDraftTracking({
      preserveUnavailableModel,
      conversationKey: normalizedConversationKey,
    });
    if (exitedDraftKey !== null) {
      setSettledModels((current) =>
        pruneConversationEntries(
          current,
          exitedDraftKey,
          normalizedConversationKey,
        ),
      );
      if (
        loaded &&
        loaded.configVersion === configVersion &&
        loaded.scope !== scope &&
        sameProviderSelection(
          lastResolvedSelectionRef.current,
          activeProviderSelection,
        )
      ) {
        setCatalog({ ...loaded, scope });
      }
    }
  }

  // Load compatible App Providers for New Chat Provider switching & Default Provider resolution
  const supportsAppProviders = Boolean(providerProtocols?.length);
  const fetchAgentProviders =
    !isProviderLocked && supportsAppProviders
      ? getAgentProvidersFn()
      : undefined;
  useEffect(() => {
    if (!fetchAgentProviders || !connected || settingsOpen) {
      return;
    }
    let disposed = false;
    void Promise.resolve()
      .then(() => fetchAgentProviders(hostId))
      .then((res) => {
        if (disposed) return;
        if (res && res.kind === "providers") {
          setProvidersState({
            hostId,
            configVersion,
            status: "loaded",
            catalog: res,
          });
        } else {
          setProvidersState({
            hostId,
            configVersion,
            status: "unavailable",
          });
        }
      })
      .catch((err) => {
        if (disposed) return;
        if (err instanceof TypeError && !("__TAURI_INTERNALS__" in window)) {
          setProvidersState({
            hostId,
            configVersion,
            status: "unavailable",
          });
          return;
        }
        setProvidersState({
          hostId,
          configVersion,
          status: "error",
          error: message(err) || "无法加载 Provider 配置",
        });
      });
    return () => {
      disposed = true;
    };
  }, [
    fetchAgentProviders,
    hostId,
    configVersion,
    connected,
    settingsOpen,
    retry,
  ]);

  const currentProvidersEntry =
    providersState?.hostId === hostId &&
    providersState.configVersion === configVersion
      ? providersState
      : undefined;
  const currentProvidersCatalog =
    currentProvidersEntry?.status === "loaded"
      ? currentProvidersEntry.catalog
      : undefined;
  const providersLoading = Boolean(
    fetchAgentProviders && connected && !settingsOpen && !currentProvidersEntry,
  );
  const providersError =
    !isProviderLocked &&
    activeProviderSelection === null &&
    currentProvidersEntry?.status === "error"
      ? (currentProvidersEntry.error ?? "无法加载 Provider 配置")
      : "";

  const compatibleProviders =
    currentProvidersCatalog && providerProtocols?.length
      ? currentProvidersCatalog.providers.filter((p) =>
          providerProtocols.includes(p.protocol),
        )
      : [];

  // If a remembered per-project Provider was deleted or is incompatible with this Agent,
  // fall back transiently to Environment Default Provider / CLI without erasing storage.
  const staleRememberedProvider = Boolean(
    !isProviderLocked &&
    currentProvidersCatalog &&
    activeProviderSelection?.mode === "provider" &&
    !compatibleProviders.some(
      (p) => p.id === activeProviderSelection.provider_id,
    ),
  );

  useEffect(() => {
    if (staleRememberedProvider) {
      (onProviderSelectionFallback ?? onProviderSelectionChange)?.(null);
    }
  }, [
    staleRememberedProvider,
    onProviderSelectionFallback,
    onProviderSelectionChange,
  ]);

  const settled = Boolean(
    value && settledModels[conversationScope]?.model === value,
  );
  const cached =
    loaded?.scope === scope && loaded.configVersion === configVersion
      ? loaded
      : undefined;
  const catalog = cached?.catalog;
  // The catalog covers every model, but effort levels describe the queried model.
  const matchesSelectedModel = cached?.model === value;
  const effortLevels = matchesSelectedModel
    ? catalog?.effort_levels
    : undefined;
  const effectiveError = providerAuthError || error || providersError;

  function selectProviderOption(nextId: string) {
    if (isProviderLocked || !onProviderSelectionChange) return;
    if (activeProviderAuthRef.current) {
      activeProviderAuthRef.current.cancelled = true;
      activeProviderAuthRef.current = null;
    }
    const authScope = providerAuthScopeKey;
    if (nextId === "cli") {
      setPendingProviderAuth(null);
      setError("");
      onProviderSelectionChange({ mode: "cli" });
      return;
    }
    const authFn = getAuthorizeHostProviderFn();
    if (authFn && hostId !== "local") {
      const op = { scopeKey: authScope, cancelled: false };
      activeProviderAuthRef.current = op;
      setError("");
      setPendingProviderAuth({
        scopeKey: authScope,
        targetId: nextId,
        status: "pending",
      });
      let authPromise: Promise<void>;
      try {
        authPromise = Promise.resolve(authFn(hostId, agent, nextId));
      } catch (syncErr) {
        authPromise = Promise.reject(syncErr);
      }
      void authPromise
        .then(() => {
          if (op.cancelled || activeProviderAuthRef.current !== op) {
            return;
          }
          activeProviderAuthRef.current = null;
          setPendingProviderAuth(null);
          onProviderSelectionChange({
            mode: "provider",
            provider_id: nextId,
          });
        })
        .catch((err) => {
          if (op.cancelled || activeProviderAuthRef.current !== op) {
            return;
          }
          activeProviderAuthRef.current = null;
          if (err instanceof TypeError && !("__TAURI_INTERNALS__" in window)) {
            setPendingProviderAuth(null);
            onProviderSelectionChange({
              mode: "provider",
              provider_id: nextId,
            });
            return;
          }
          setPendingProviderAuth({
            scopeKey: authScope,
            targetId: nextId,
            status: "error",
            error: message(err) || "无法授权当前主机使用所选 Provider",
          });
        });
      return;
    }
    setPendingProviderAuth(null);
    setError("");
    onProviderSelectionChange({ mode: "provider", provider_id: nextId });
  }

  const effortCommand = useRef<{
    scope: string;
    model: string | null;
    retry: number;
    isCurrent?: () => boolean;
    resolve: (error: string | null) => void;
  } | null>(null);

  useEffect(
    () => () => {
      effortCommand.current?.resolve("思考强度菜单已关闭，请重试。");
      effortCommand.current = null;
    },
    [],
  );

  useStatusIssues([
    {
      id: `models:${hostId}:${projectId}:${agent}`,
      title: "模型列表刷新失败",
      error: connected && !settingsOpen ? effectiveError : "",
      pending:
        connected &&
        !settingsOpen &&
        (loading || providersLoading || providerAuthLoading),
      action: {
        label: "重新加载模型",
        run: () => {
          if (currentProviderAuth?.status === "error") {
            selectProviderOption(currentProviderAuth.targetId);
            return;
          }
          setRetry((v) => v + 1);
        },
      },
    },
  ]);

  useEffect(() => {
    if (!connected || settingsOpen || staleRememberedProvider) return;
    let disposed = false;
    setError("");
    setLoading(true);
    void request(hostId, {
      method: "models",
      agent,
      model: value,
      project_id: projectId ?? null,
      ...(activeProviderSelection
        ? { provider_selection: activeProviderSelection }
        : {}),
    })
      .then((result) => {
        if (result.kind !== "models") throw new Error("无法加载模型列表");
        if (!disposed) {
          setCatalog({ scope, configVersion, model: value, catalog: result });
          const activeScope = latestScope.current;
          if (
            !activeScope.preserveUnavailableModel &&
            value &&
            result.models.includes(value)
          ) {
            setSettledModels((current) =>
              updateSettledModels(
                current,
                activeScope.conversationScope,
                activeScope.conversationKey,
                activeScope.hostId,
                activeScope.projectId,
                activeScope.agent,
                value,
              ),
            );
          }
        }
      })
      .catch((e) => {
        if (!disposed) setError(message(e) || "无法加载模型列表");
      })
      .finally(() => {
        if (!disposed) {
          setSettledRetry(retry);
          setLoading(false);
        }
      });
    return () => {
      disposed = true;
    };
  }, [
    hostId,
    projectId,
    projectPath,
    agent,
    scope,
    configVersion,
    connected,
    settingsOpen,
    staleRememberedProvider,
    retry,
    value,
  ]);

  const usableCatalog =
    !loading && !settingsOpen && connected && (error || matchesSelectedModel)
      ? catalog
      : undefined;
  // Cached choices can be submitted after a failed refresh. Leave automatic
  // model and effort changes to a successful refresh.
  const freshCatalog = error ? undefined : usableCatalog;

  useEffect(() => {
    if (
      !preserveUnavailableModel &&
      value &&
      freshCatalog?.models.includes(value)
    ) {
      setSettledModels((current) =>
        updateSettledModels(
          current,
          conversationScope,
          normalizedConversationKey,
          hostId,
          normalizedProjectId,
          agent,
          value,
        ),
      );
    }
  }, [
    preserveUnavailableModel,
    conversationScope,
    normalizedConversationKey,
    hostId,
    normalizedProjectId,
    agent,
    value,
    freshCatalog,
  ]);

  useEffect(() => {
    if (freshCatalog && effort && !freshCatalog.effort_levels.includes(effort))
      onEffortInvalid?.();
  }, [freshCatalog, effort, onEffortInvalid]);

  const providerFallback =
    freshCatalog?.provider != null &&
    (!value ||
      (!preserveUnavailableModel &&
        !settled &&
        !freshCatalog.models.includes(value)))
      ? freshCatalog.models.includes(freshCatalog.default_model ?? "")
        ? freshCatalog.default_model
        : (freshCatalog.models[0] ?? null)
      : undefined;

  useEffect(() => {
    if (providerFallback !== undefined && providerFallback !== value) {
      if (providerFallback && !preserveUnavailableModel) {
        setSettledModels((current) =>
          updateSettledModels(
            current,
            conversationScope,
            normalizedConversationKey,
            hostId,
            normalizedProjectId,
            agent,
            providerFallback,
          ),
        );
      }
      (onProviderFallback ?? onChange)(providerFallback);
    }
  }, [
    providerFallback,
    value,
    preserveUnavailableModel,
    conversationScope,
    normalizedConversationKey,
    hostId,
    normalizedProjectId,
    agent,
    onProviderFallback,
    onChange,
  ]);

  // Resolve effective Provider selection + display name for New Chat lock & header display
  const defaultBoundProvider = (() => {
    if (!currentProvidersCatalog || !supportsAppProviders) return undefined;
    const boundId = currentProvidersCatalog.bindings.find(
      (b) => b.agent === agent,
    )?.provider_id;
    return boundId
      ? compatibleProviders.find((p) => p.id === boundId)
      : undefined;
  })();

  const resolvedProvider: {
    selection: ProviderSelection | null;
    name: string | null;
  } = (() => {
    if (isProviderLocked) {
      const name =
        lockedProviderName ??
        catalog?.provider ??
        (activeProviderSelection?.mode === "cli" ? CLI_PROVIDER_LABEL : null);
      return { selection: activeProviderSelection, name };
    }
    if (currentProviderAuth) {
      const matched = compatibleProviders.find(
        (p) => p.id === currentProviderAuth.targetId,
      );
      return {
        selection: null,
        name: matched?.name ?? null,
      };
    }
    if (activeProviderSelection?.mode === "cli") {
      return { selection: { mode: "cli" }, name: CLI_PROVIDER_LABEL };
    }
    if (activeProviderSelection?.mode === "provider") {
      const matched = compatibleProviders.find(
        (p) => p.id === activeProviderSelection.provider_id,
      );
      return {
        selection: activeProviderSelection,
        name: matched?.name ?? catalog?.provider ?? null,
      };
    }
    if (defaultBoundProvider) {
      return {
        selection: {
          mode: "provider",
          provider_id: defaultBoundProvider.id,
        },
        name: defaultBoundProvider.name,
      };
    }
    if (supportsAppProviders && fetchAgentProviders) {
      if (
        !currentProvidersEntry ||
        currentProvidersEntry.status === "error" ||
        catalog?.provider != null
      ) {
        return {
          selection: null,
          name: catalog?.provider ?? null,
        };
      }
      return {
        selection: { mode: "cli" },
        name: CLI_PROVIDER_LABEL,
      };
    }
    if (providerProtocols !== undefined) {
      if (catalog?.provider != null) {
        return {
          selection: null,
          name: catalog.provider,
        };
      }
      return {
        selection: { mode: "cli" },
        name: CLI_PROVIDER_LABEL,
      };
    }
    return {
      selection: null,
      name: catalog?.provider ?? null,
    };
  })();

  const needsDefaultProviderResolution =
    !isProviderLocked &&
    supportsAppProviders &&
    activeProviderSelection === null;
  const defaultProviderSettled =
    !needsDefaultProviderResolution || resolvedProvider.selection !== null;

  lastResolvedSelectionRef.current = resolvedProvider.selection;

  useEffect(() => {
    onResolvedProviderChange?.(resolvedProvider);
  }, [
    resolvedProvider.selection?.mode,
    resolvedProvider.selection?.mode === "provider"
      ? resolvedProvider.selection.provider_id
      : "",
    resolvedProvider.name,
    onResolvedProviderChange,
  ]);

  const readyScope = modelSelectionScope(
    hostId,
    projectId,
    agent,
    value,
    effort,
    projectPath,
    activeProviderSelection,
  );
  const ready =
    !currentProviderAuth &&
    !staleRememberedProvider &&
    defaultProviderSettled &&
    !!usableCatalog &&
    providerFallback === undefined &&
    (!value || usableCatalog.models.includes(value)) &&
    (!effort || effortLevels?.includes(effort) === true);
  const canResetEffort =
    !!usableCatalog && !!error && !!effort && !effortLevels?.includes(effort);

  useEffect(() => {
    onReadyChange?.({ scope: readyScope, ready });
  }, [readyScope, ready, onReadyChange]);

  useImperativeHandle(
    ref,
    () => ({
      openMenu(target, isCurrent) {
        if (disabled) return "当前无法调整模型或思考强度，请在任务结束后选择。";
        if (!connected) return "主机未连接，请连接后选择模型或思考强度。";
        if (settingsOpen) return "模型设置尚未就绪，请稍后重试。";
        if (target === "model")
          return selector.current?.openMenu("model")
            ? null
            : "无法打开模型设置。";
        const pending = effortCommand.current;
        if (pending && pending.isCurrent?.() !== false)
          return "正在刷新思考强度，请稍候。";
        pending?.resolve(effortContextChanged);
        return new Promise<string | null>((resolve) => {
          effortCommand.current = {
            scope,
            model: value,
            retry: retry + 1,
            isCurrent,
            resolve,
          };
          setLoading(true);
          setRetry((v) => v + 1);
        });
      },
    }),
    [disabled, connected, settingsOpen, scope, value, retry],
  );

  useEffect(() => {
    const pending = effortCommand.current;
    if (!pending) return;
    let outcome: string | null;
    if (
      pending.isCurrent?.() === false ||
      pending.scope !== scope ||
      pending.model !== value ||
      disabled ||
      !connected ||
      settingsOpen
    ) {
      outcome = effortContextChanged;
    } else if (
      loading ||
      settledRetry < pending.retry ||
      (providerFallback !== undefined && providerFallback !== value)
    ) {
      return;
    } else if (!effortLevels?.length && !canResetEffort) {
      outcome = error
        ? "思考强度刷新失败，请重新打开后重试。"
        : "当前 Agent 或模型不支持调整思考强度。";
    } else {
      outcome = selector.current?.openMenu("effort", false)
        ? null
        : "无法打开思考强度菜单。";
    }
    effortCommand.current = null;
    pending.resolve(outcome);
  }, [
    scope,
    value,
    disabled,
    connected,
    settingsOpen,
    loading,
    settledRetry,
    providerFallback,
    effortLevels,
    canResetEffort,
    error,
  ]);

  const options = modelOptions(
    catalog?.models ?? [],
    catalog?.model_labels,
    agent === "claude" || catalog?.provider != null,
    (agent === "opencode" || agent === "agy") && isNewTask
      ? catalog?.default_model
      : null,
  ).filter((option) => catalog?.provider == null || option.value !== "");

  const groupedOptions: ModelOption[] = options
    .filter(
      (option) =>
        !Object.values(catalog?.model_variants ?? {}).some((variants) =>
          variants?.slice(1).some((variant) => variant.model === option.value),
        ),
    )
    .map((option) => ({
      ...option,
      contextWindow: catalog?.model_variants?.[option.value]?.find(
        (variant) => variant.model === option.value,
      )?.context_window,
      variants: catalog?.model_variants?.[option.value]?.map((variant) => ({
        value: variant.model,
        label: variant.label,
        contextWindow: variant.context_window,
        description: variant.context_window
          ? `${new Intl.NumberFormat("en", { notation: "compact" }).format(variant.context_window)} context`
          : undefined,
      })),
    }));

  if (
    value &&
    freshCatalog &&
    providerFallback === undefined &&
    !freshCatalog.models.includes(value)
  ) {
    groupedOptions.push({
      value,
      label: `${value} (unavailable)`,
      contextWindow: undefined,
      variants: undefined,
      unavailable: true,
    });
  }

  const hasProviderContext =
    providerProtocols !== undefined ||
    isProviderLocked ||
    Boolean(lockedProviderName) ||
    Boolean(activeProviderSelection) ||
    Boolean(catalog?.provider);

  const headerProviderLabel = hasProviderContext
    ? (resolvedProvider.name ??
      catalog?.provider ??
      lockedProviderName ??
      CLI_PROVIDER_LABEL)
    : "Model";

  const providerMenuOptions: ProviderMenuOption[] | undefined =
    !isProviderLocked && supportsAppProviders && currentProvidersCatalog
      ? [
          { value: "cli", label: CLI_PROVIDER_LABEL },
          ...compatibleProviders.map((p) => ({ value: p.id, label: p.name })),
        ]
      : undefined;

  const activeProviderMenuValue = currentProviderAuth
    ? currentProviderAuth.targetId
    : resolvedProvider.selection?.mode === "provider"
      ? resolvedProvider.selection.provider_id
      : "cli";

  return (
    <div className="model-picker">
      <ModelSelector
        ref={selector}
        value={providerFallback ?? value ?? ""}
        options={currentProviderAuth ? [] : groupedOptions}
        onChange={(id) => {
          const next = id || null;
          setSettledModels((current) =>
            updateSettledModels(
              current,
              conversationScope,
              normalizedConversationKey,
              hostId,
              normalizedProjectId,
              agent,
              next,
              true,
            ),
          );
          onChange(next);
        }}
        effort={effort}
        levels={effortLevels ?? []}
        canResetEffort={canResetEffort}
        onEffortChange={onEffortChange}
        providerLabel={headerProviderLabel}
        providerValue={activeProviderMenuValue}
        providerOptions={providerMenuOptions}
        allowProviderSwitch={
          !isProviderLocked &&
          supportsAppProviders &&
          Boolean(providerMenuOptions && providerMenuOptions.length > 1)
        }
        onProviderChange={selectProviderOption}
        onOpen={() => {
          if (currentProviderAuth?.status === "error") {
            selectProviderOption(currentProviderAuth.targetId);
            return;
          }
          if (loading || providersLoading || providerAuthLoading) return;
          setLoading(true);
          setRetry((v) => v + 1);
        }}
        notice={
          usableCatalog && !currentProviderAuth && effectiveError
            ? "刷新失败，使用上次列表"
            : undefined
        }
        status={
          usableCatalog && defaultProviderSettled && !currentProviderAuth
            ? undefined
            : !(loading || providersLoading || providerAuthLoading) &&
                effectiveError
              ? "模型刷新失败，重新打开可重试"
              : "正在刷新模型…"
        }
        disabled={disabled || settingsOpen || !connected}
      />
    </div>
  );
}
