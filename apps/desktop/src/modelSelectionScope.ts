import type { Effort, ProviderSelection } from "./protocol";

export const modelSelectionScope = (
  host: string,
  project: string | undefined,
  agent: string,
  model: string | null,
  effort: Effort | null,
  projectPath?: string,
  providerSelection?: ProviderSelection | null,
) => {
  const base =
    projectPath === undefined
      ? [host, project, agent, model, effort]
      : [host, project, projectPath, agent, model, effort];
  return JSON.stringify(
    providerSelection ? [...base, providerSelection] : base,
  );
};
