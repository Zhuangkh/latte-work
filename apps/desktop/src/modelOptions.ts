import type { SelectOption } from "./Select";

export function modelOptions(
  models: string[],
  labels?: Partial<Record<string, string>>,
  showAliases = true,
  defaultModel?: string | null,
): SelectOption[] {
  const nativeDefault =
    defaultModel && models.includes(defaultModel)
      ? labels?.[defaultModel]
      : undefined;
  return [
    {
      value: "",
      label: nativeDefault ? `default · ${nativeDefault}` : "default",
      ...(nativeDefault && defaultModel ? { description: defaultModel } : {}),
    },
    ...models.map((model) => ({
      value: model,
      label: labels?.[model] || model,
      description:
        showAliases && labels?.[model] && labels[model] !== model
          ? model.charAt(0).toUpperCase() + model.slice(1)
          : undefined,
    })),
  ];
}
