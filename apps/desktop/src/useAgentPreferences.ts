import { useState } from "react";
import type { Effort, ProviderSelection, Session } from "./protocol";
import { readStorageItem } from "./storageMigration";

export type Selection = {
  providerSelection: ProviderSelection | null;
  model: string | null;
  effort: Effort | null;
  permissionMode: string | null;
};

type TransientModelEntry = {
  draftScope: string;
  conversationKey: string;
  host: string;
  projectId: string;
  agent: string;
  model: string;
};

type TransientProviderEntry = {
  draftScope: string;
  conversationKey: string;
  host: string;
  projectId: string;
  agent: string;
  providerSelection: ProviderSelection | null;
};

type HookState = {
  source: string;
  conversationKey: string;
  selection: Selection;
  error: string;
  transientModels: TransientModelEntry[];
  transientProviders: TransientProviderEntry[];
};

const empty: Selection = {
  providerSelection: null,
  model: null,
  effort: null,
  permissionMode: null,
};
const levels = new Set(["low", "medium", "high", "xhigh", "max"]);
const MAX_TRANSIENT_SCOPES = 64;

const legacyKey = (host: string, agent: string) =>
  `continue.agent-selection.v1:${JSON.stringify([host, agent])}`;
const projectKey = (host: string, projectId: string, agent: string) =>
  `continue.project-selection.v1:${JSON.stringify([host, projectId, agent])}`;

function parseProviderSelection(value: unknown): ProviderSelection | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const candidate = value as Record<string, unknown>;
  if (candidate.mode === "cli") return { mode: "cli" };
  if (
    candidate.mode === "provider" &&
    typeof candidate.provider_id === "string" &&
    candidate.provider_id.trim().length > 0 &&
    candidate.provider_id.length <= 128 &&
    !/[\u0000-\u001f]/.test(candidate.provider_id)
  ) {
    return { mode: "provider", provider_id: candidate.provider_id };
  }
  return null;
}

function parseSelection(raw: string | null): Selection {
  try {
    if (!raw || raw.length > 4096) return empty;
    const value: unknown = JSON.parse(raw);
    if (!value || typeof value !== "object" || Array.isArray(value))
      return empty;
    const { providerSelection, model, effort, permissionMode } =
      value as Partial<Selection> & { providerSelection?: unknown };
    return {
      providerSelection: parseProviderSelection(providerSelection),
      model:
        typeof model === "string" &&
        model.trim() &&
        model.length <= 256 &&
        !/[\u0000-\u001f]/.test(model)
          ? model
          : null,
      effort: effort && levels.has(effort) ? effort : null,
      permissionMode:
        typeof permissionMode === "string" &&
        /^[a-zA-Z][a-zA-Z0-9_-]{0,63}$/.test(permissionMode)
          ? permissionMode
          : null,
    };
  } catch {
    return empty;
  }
}

function read(
  host: string,
  projectId: string | undefined,
  agent: string,
): Selection {
  try {
    if (projectId) {
      const scoped = readStorageItem(projectKey(host, projectId, agent));
      if (scoped !== null) return parseSelection(scoped);
    }
    return parseSelection(readStorageItem(legacyKey(host, agent)));
  } catch {
    return empty;
  }
}

function upsertTransientModel(
  entries: TransientModelEntry[],
  draftScope: string,
  conversationKey: string,
  host: string,
  projectId: string,
  agent: string,
  model: string | null,
): TransientModelEntry[] {
  const withoutScope = entries.filter(
    (entry) => entry.draftScope !== draftScope,
  );
  if (!model) return withoutScope;
  const trimmed =
    withoutScope.length >= MAX_TRANSIENT_SCOPES
      ? withoutScope.slice(withoutScope.length - MAX_TRANSIENT_SCOPES + 1)
      : withoutScope;
  return [
    ...trimmed,
    { draftScope, conversationKey, host, projectId, agent, model },
  ];
}

function upsertTransientProvider(
  entries: TransientProviderEntry[],
  draftScope: string,
  conversationKey: string,
  host: string,
  projectId: string,
  agent: string,
  providerSelection: ProviderSelection | null,
): TransientProviderEntry[] {
  const withoutScope = entries.filter(
    (entry) => entry.draftScope !== draftScope,
  );
  const trimmed =
    withoutScope.length >= MAX_TRANSIENT_SCOPES
      ? withoutScope.slice(withoutScope.length - MAX_TRANSIENT_SCOPES + 1)
      : withoutScope;
  return [
    ...trimmed,
    {
      draftScope,
      conversationKey,
      host,
      projectId,
      agent,
      providerSelection,
    },
  ];
}

function initialSelection(
  host: string,
  projectId: string | undefined,
  agent: string,
  session: Session | undefined,
  draftScope: string,
  transientModels: TransientModelEntry[],
  transientProviders: TransientProviderEntry[],
): Selection {
  if (session) {
    return {
      providerSelection: session.provider_selection ?? null,
      model: session.model,
      effort: session.effort,
      permissionMode: session.permission_mode ?? null,
    };
  }
  const stored = read(host, projectId, agent);
  const transientModel = transientModels.find(
    (entry) => entry.draftScope === draftScope,
  );
  const transientProvider = transientProviders.find(
    (entry) => entry.draftScope === draftScope,
  );
  return {
    ...stored,
    ...(transientProvider
      ? { providerSelection: transientProvider.providerSelection }
      : {}),
    ...(transientModel ? { model: transientModel.model } : {}),
  };
}

/**
 * Remember explicit New Chat choices per `(host, projectId, agent)` (falling back on read
 * to legacy `(host, agent)` storage), without inferring overrides from CLI defaults.
 */
export function useAgentPreferences(
  host: string,
  agent: string,
  projectId: string | undefined,
  session: Session | undefined,
  sending: boolean,
  conversationKey?: string,
) {
  const normalizedConversationKey = conversationKey ?? "";
  const normalizedProjectId = projectId ?? "";
  const draftScope = JSON.stringify([
    normalizedConversationKey,
    host,
    agent,
    normalizedProjectId,
  ]);
  const source = JSON.stringify([
    normalizedConversationKey,
    host,
    agent,
    projectId,
    session?.id,
    session?.provider_selection,
    session?.model,
    session?.effort,
    session?.permission_mode,
  ]);
  const [state, setState] = useState<HookState>(() => ({
    source,
    conversationKey: normalizedConversationKey,
    selection: initialSelection(
      host,
      projectId,
      agent,
      session,
      draftScope,
      [],
      [],
    ),
    error: "",
    transientModels: [],
    transientProviders: [],
  }));

  let active = state;
  if (state.source !== source) {
    // Persisting the first prompt creates a Session before its send is accepted.
    // Keep the in-flight draft's choices until that transition is complete.
    const nextTransientModels = session
      ? state.transientModels.filter(
          (entry) =>
            entry.conversationKey !== normalizedConversationKey &&
            entry.conversationKey !== state.conversationKey,
        )
      : state.transientModels;
    const nextTransientProviders = session
      ? state.transientProviders.filter(
          (entry) =>
            entry.conversationKey !== normalizedConversationKey &&
            entry.conversationKey !== state.conversationKey,
        )
      : state.transientProviders;
    active = sending
      ? {
          ...state,
          source,
          conversationKey: normalizedConversationKey,
          selection: session
            ? {
                ...state.selection,
                providerSelection: session.provider_selection ?? null,
              }
            : state.selection,
          transientModels: nextTransientModels,
          transientProviders: nextTransientProviders,
        }
      : {
          source,
          conversationKey: normalizedConversationKey,
          selection: initialSelection(
            host,
            projectId,
            agent,
            session,
            draftScope,
            nextTransientModels,
            nextTransientProviders,
          ),
          error: "",
          transientModels: nextTransientModels,
          transientProviders: nextTransientProviders,
        };
    setState(active);
  }

  function choose(patch: Partial<Selection>) {
    let nextError = "";
    try {
      // Write to the per-project preference slot when a project is selected,
      // seeding from existing stored fields so unrelated fields stay intact.
      const targetStorageKey = projectId
        ? projectKey(host, projectId, agent)
        : legacyKey(host, agent);
      localStorage.setItem(
        targetStorageKey,
        JSON.stringify({ ...read(host, projectId, agent), ...patch }),
      );
    } catch {
      nextError = "本次选择已生效，但无法保存；重启后可能丢失。";
    }
    setState((current) => ({
      ...current,
      selection: { ...current.selection, ...patch },
      error: nextError,
      transientModels:
        "model" in patch || "providerSelection" in patch
          ? current.transientModels.filter(
              (entry) =>
                !(
                  entry.host === host &&
                  entry.agent === agent &&
                  (!projectId || entry.projectId === normalizedProjectId)
                ),
            )
          : current.transientModels,
      transientProviders:
        "providerSelection" in patch
          ? current.transientProviders.filter(
              (entry) =>
                !(
                  entry.host === host &&
                  entry.agent === agent &&
                  (!projectId || entry.projectId === normalizedProjectId)
                ),
            )
          : current.transientProviders,
    }));
  }

  return {
    ...active.selection,
    providerSelection: session
      ? (session.provider_selection ?? null)
      : active.selection.providerSelection,
    error: active.error,
    chooseProviderSelection: (providerSelection: ProviderSelection | null) =>
      choose({ providerSelection, model: null }),
    chooseModel: (model: string | null) => choose({ model }),
    choosePermissionMode: (permissionMode: string | null) =>
      choose({ permissionMode }),
    chooseEffort: (effort: Effort | null) => choose({ effort }),
    // Capability refreshes and initial Provider fallbacks are not user choices
    // and must not erase remembered selections in localStorage, while keeping
    // the settled effective model across project round-trips on the same draft.
    replaceUnsupportedProviderSelection: (
      providerSelection: ProviderSelection | null,
    ) =>
      setState((current) => ({
        ...current,
        selection: {
          ...current.selection,
          providerSelection,
          model: null,
        },
        transientProviders: session
          ? current.transientProviders
          : upsertTransientProvider(
              current.transientProviders,
              draftScope,
              normalizedConversationKey,
              host,
              normalizedProjectId,
              agent,
              providerSelection,
            ),
        transientModels: current.transientModels.filter(
          (entry) => entry.draftScope !== draftScope,
        ),
      })),
    replaceUnsupportedModel: (model: string | null) =>
      setState((current) => ({
        ...current,
        selection: { ...current.selection, model },
        transientModels: session
          ? current.transientModels
          : upsertTransientModel(
              current.transientModels,
              draftScope,
              normalizedConversationKey,
              host,
              normalizedProjectId,
              agent,
              model,
            ),
      })),
    clearUnsupportedEffort: () =>
      setState((current) => ({
        ...current,
        selection: { ...current.selection, effort: null },
      })),
  };
}
