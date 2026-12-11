import {
  useEffect,
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type Ref,
} from "react";
import { createPortal } from "react-dom";
import {
  Check,
  ChevronDown,
  ChevronRight,
  Plug,
  Search,
  SlidersHorizontal,
} from "lucide-react";
import type { Effort } from "./protocol";
import type { SelectOption } from "./Select";
import { Segmented } from "./ui";

export interface ModelSelectorHandle {
  openMenu: (target: "model" | "effort", refresh?: boolean) => boolean;
}

export type ModelOption = SelectOption & {
  contextWindow?: number | null;
  variants?: ModelOption[];
  unavailable?: boolean;
};

export type ProviderMenuOption = {
  value: string;
  label: string;
};

const MODEL_POPOVER_WIDTH = 268;
const MODEL_POPOVER_HEIGHT = 244;
const EFFORT_POPOVER_WIDTH = 184;

function is1MVariant(variant: ModelOption): boolean {
  return (
    variant.value.endsWith("[1m]") ||
    variant.label.trim().toUpperCase() === "1M" ||
    variant.contextWindow === 1_000_000
  );
}

function find1MVariant(variants?: ModelOption[]): ModelOption | undefined {
  if (!variants || variants.length < 2) return undefined;
  return variants.slice(1).find(is1MVariant);
}

function isContextTierOption(option: ModelOption): boolean {
  return Boolean(find1MVariant(option.variants));
}

function formatCompactContextWindow(
  tokens: number | null | undefined,
): string | null {
  if (!tokens || !Number.isFinite(tokens) || tokens <= 0) return null;
  if (tokens >= 1_000_000 && tokens % 1_000_000 === 0) {
    return `${tokens / 1_000_000}M`;
  }
  if (tokens >= 1_000_000) {
    return `${Number((tokens / 1_000_000).toFixed(1))}M`;
  }
  if (tokens >= 1_000) {
    return `${Math.round(tokens / 1_000)}K`;
  }
  return `${tokens}`;
}

function formatSupportedContexts(option: ModelOption): string {
  const tier1M = find1MVariant(option.variants);
  if (tier1M) {
    const baseLabel =
      formatCompactContextWindow(
        option.contextWindow ?? option.variants?.[0]?.contextWindow ?? 200_000,
      ) ?? "200K";
    const highLabel =
      formatCompactContextWindow(tier1M.contextWindow ?? 1_000_000) ?? "1M";
    return `${baseLabel}  ${highLabel}`;
  }
  if (option.variants?.length) {
    const labels = Array.from(
      new Set(
        option.variants
          .map((v) => formatCompactContextWindow(v.contextWindow))
          .filter((item): item is string => Boolean(item)),
      ),
    );
    return labels.length ? labels.join("  ") : "未提供";
  }
  return formatCompactContextWindow(option.contextWindow) ?? "未提供";
}

function closedModelTriggerLabel(
  options: ModelOption[],
  value: string,
): { label: string; title: string } {
  if (!value) {
    const defaultOption = options.find((option) => option.value === "");
    return {
      label: defaultOption?.label ?? "default",
      title: defaultOption?.label ?? "default",
    };
  }
  for (const option of options) {
    if (option.unavailable) {
      if (option.value === value) {
        return { label: "模型不可用", title: `模型不可用：${value}` };
      }
      continue;
    }
    if (option.value === value) {
      return { label: option.label, title: option.label };
    }
    if (option.variants?.length) {
      const matched = option.variants.find((v) => v.value === value);
      if (matched) {
        if (isContextTierOption(option) && is1MVariant(matched)) {
          const label = option.label.endsWith("[1m]")
            ? option.label
            : `${option.label}[1m]`;
          return { label, title: label };
        }
        const label = `${option.label} / ${matched.label}`;
        return { label, title: label };
      }
    }
  }
  // Without a confirmed catalog (loading, refresh error, or provider auth),
  // preserve the persisted ID rather than falsely declaring it unavailable.
  return { label: value, title: value };
}

/**
 * Separated Model popover (with optional in-place Provider switcher and bottom
 * 200K / 1M context segmented bar) and fixed-width Effort picker.
 */
export function ModelSelector({
  value,
  options,
  onChange,
  effort,
  levels,
  canResetEffort = false,
  onEffortChange,
  providerLabel = "Model",
  providerValue,
  providerOptions,
  allowProviderSwitch = false,
  onProviderChange,
  onOpen,
  notice,
  status,
  disabled,
  ref,
}: {
  value: string;
  options: ModelOption[];
  onChange: (value: string) => void;
  effort: Effort | null;
  levels: Effort[];
  canResetEffort?: boolean;
  onEffortChange: (value: Effort | null) => void;
  providerLabel?: string;
  providerValue?: string;
  providerOptions?: ProviderMenuOption[];
  allowProviderSwitch?: boolean;
  onProviderChange?: (providerValue: string) => void;
  onOpen?: () => void;
  notice?: string;
  status?: string;
  disabled: boolean;
  ref?: Ref<ModelSelectorHandle>;
}) {
  useImperativeHandle(ref, () => ({
    openMenu,
  }));

  const [activeMenu, setActiveMenu] = useState<"model" | "effort" | null>(null);
  const [pickingProvider, setPickingProvider] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [hint, setHint] = useState<{
    option: ModelOption;
    label: string;
    anchor: HTMLButtonElement;
  } | null>(null);
  const hintTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hintCard = useRef<HTMLDivElement>(null);
  const [hintPosition, setHintPosition] = useState({ left: 0, top: 0 });

  const modelOpen = activeMenu === "model";
  const effortOpen = activeMenu === "effort";
  const canSwitchProvider =
    allowProviderSwitch &&
    Boolean(providerOptions && providerOptions.length > 0);

  function hideHint() {
    if (hintTimer.current !== null) clearTimeout(hintTimer.current);
    hintTimer.current = null;
    setHint(null);
  }

  function showHint(
    anchor: HTMLButtonElement,
    option: ModelOption,
    label = option.label,
  ) {
    hideHint();
    if (pickingProvider) return;
    hintTimer.current = setTimeout(() => {
      hintTimer.current = null;
      if (anchor.isConnected) setHint({ anchor, option, label });
    }, 350);
  }

  useEffect(() => {
    if (!modelOpen || disabled || status || pickingProvider) hideHint();
  }, [modelOpen, disabled, status, pickingProvider]);

  useEffect(() => {
    if (!canSwitchProvider && pickingProvider) {
      setPickingProvider(false);
    }
  }, [canSwitchProvider, pickingProvider]);

  useEffect(
    () => () => {
      if (hintTimer.current !== null) clearTimeout(hintTimer.current);
    },
    [],
  );

  // Non-1M native backend modes (e.g. Traex Standard / Max) preserve mode submenu support.
  const [submenuTarget, setSubmenuTarget] = useState<string | null>(null);
  const variantParent = options.find(
    (o) => !isContextTierOption(o) && `model:${o.value}` === submenuTarget,
  );
  const variantOptions = variantParent?.variants;
  const variantLabel = (variant: ModelOption) =>
    variantParent ? `${variantParent.label} / ${variant.label}` : variant.label;
  const canChooseEffort = levels.length > 0 || canResetEffort;
  const submenuOpen =
    modelOpen && !pickingProvider && !status && Boolean(variantOptions?.length);
  const focusSubmenu = useRef(false);

  const trigger = useRef<HTMLButtonElement>(null);
  const effortTrigger = useRef<HTMLButtonElement>(null);
  const providerTrigger = useRef<HTMLButtonElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const submenu = useRef<HTMLDivElement>(null);
  const effortMenu = useRef<HTMLDivElement>(null);
  const id = useId();

  const anchor = () =>
    Array.from(
      menu.current?.querySelectorAll<HTMLButtonElement>(
        "[data-variant-model]",
      ) ?? [],
    ).find(
      (button) => `model:${button.dataset.variantModel}` === submenuTarget,
    );

  const [position, setPosition] = useState({
    left: 0,
    top: 0,
    width: MODEL_POPOVER_WIDTH,
    height: MODEL_POPOVER_HEIGHT,
  });
  const [effortPosition, setEffortPosition] = useState({
    left: 0,
    top: 0,
    width: EFFORT_POPOVER_WIDTH,
    maxHeight: 280,
  });
  const [subPosition, setSubPosition] = useState({
    left: 0,
    top: 0,
    maxHeight: 280,
  });

  useLayoutEffect(() => {
    if (!hint || !hintCard.current) return;
    const row = hint.anchor.getBoundingClientRect();
    const card = hintCard.current.getBoundingClientRect();
    const menuRect = menu.current?.getBoundingClientRect();
    const subRect = submenu.current?.getBoundingClientRect();
    const rightBound = Math.max(
      row.right,
      menuRect?.right ?? 0,
      subRect && subRect.left > (menuRect?.left ?? 0) ? subRect.right : 0,
    );
    const leftBound = Math.min(
      row.left,
      menuRect?.left ?? window.innerWidth,
      subRect && subRect.left < (menuRect?.left ?? window.innerWidth)
        ? subRect.left
        : window.innerWidth,
    );
    const leftCandidate = leftBound - card.width - 8;
    const rightCandidate = rightBound + 8;
    setHintPosition({
      left: Math.max(
        8,
        Math.min(
          leftCandidate >= 8
            ? leftCandidate
            : rightCandidate + card.width <= window.innerWidth - 8
              ? rightCandidate
              : row.right + 8,
          window.innerWidth - card.width - 8,
        ),
      ),
      top: Math.max(8, Math.min(row.top, window.innerHeight - card.height - 8)),
    });
  }, [hint, submenuOpen]);

  const { label: selectedLabel, title: selectedTitle } =
    closedModelTriggerLabel(options, value);
  const effortToken =
    effort && (levels.includes(effort) || canResetEffort) ? effort : "auto";
  const visibleOptions = status ? [] : options;
  const statusMessage = status ?? notice;
  const normalizedQuery = searchQuery.trim().toLowerCase();

  const filteredModels = normalizedQuery
    ? visibleOptions.filter(
        (o) =>
          o.label.toLowerCase().includes(normalizedQuery) ||
          o.value.toLowerCase().includes(normalizedQuery) ||
          (o.description?.toLowerCase().includes(normalizedQuery) ?? false),
      )
    : visibleOptions;

  const filteredProviders = (providerOptions ?? []).filter(
    (p) => !normalizedQuery || p.label.toLowerCase().includes(normalizedQuery),
  );

  // Context tier state (`200K` vs `1M`)
  const hasAny1MOption = options.some(isContextTierOption);
  const selectedBaseOption = options.find(
    (o) =>
      o.value === value || Boolean(o.variants?.some((v) => v.value === value)),
  );
  const selected1MVariant = selectedBaseOption
    ? find1MVariant(selectedBaseOption.variants)
    : undefined;
  const currentIs1M = Boolean(
    (selected1MVariant && selected1MVariant.value === value) ||
    value.endsWith("[1m]"),
  );

  function openMenu(target: "model" | "effort" = "model", refresh = true) {
    if (disabled || (target === "effort" && !canChooseEffort)) return false;
    hideHint();
    setSubmenuTarget(null);
    setPickingProvider(false);
    setSearchQuery("");
    if (target === "model") {
      if (!modelOpen && refresh) onOpen?.();
      setActiveMenu("model");
    } else {
      setActiveMenu("effort");
    }
    return true;
  }

  function close(restoreFocus = true) {
    const previous = activeMenu;
    hideHint();
    setActiveMenu(null);
    setPickingProvider(false);
    setSearchQuery("");
    showSubmenu(null);
    if (restoreFocus) {
      if (previous === "effort" && effortTrigger.current) {
        effortTrigger.current.focus();
      } else {
        trigger.current?.focus();
      }
    }
  }

  function focusSubmenuItem() {
    (
      submenu.current?.querySelector<HTMLButtonElement>(
        '[aria-checked="true"]',
      ) ??
      submenu.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")
    )?.focus();
  }

  function showSubmenu(target: string | null, moveFocus = false) {
    focusSubmenu.current = moveFocus;
    setSubmenuTarget(target);
    if (moveFocus && target === submenuTarget && submenu.current) {
      focusSubmenuItem();
      focusSubmenu.current = false;
    }
  }

  useEffect(() => {
    if (disabled) {
      setActiveMenu(null);
      setPickingProvider(false);
      setSearchQuery("");
      showSubmenu(null);
    }
  }, [disabled]);

  useEffect(() => {
    if (effortOpen && !canChooseEffort) {
      setActiveMenu(null);
    }
  }, [effortOpen, canChooseEffort]);

  // Fixed-size Model Popover anchored 6px directly above the Model button
  useLayoutEffect(() => {
    if (!modelOpen || !trigger.current) return;
    const box = trigger.current.getBoundingClientRect();
    const width = Math.min(MODEL_POPOVER_WIDTH, window.innerWidth - 16);
    const above = Math.max(0, box.top - 14);
    const below = Math.max(0, window.innerHeight - box.bottom - 14);
    const up = above >= MODEL_POPOVER_HEIGHT || above >= below;
    const available = up ? above : below;
    const height = Math.min(
      MODEL_POPOVER_HEIGHT,
      available > 0 ? Math.max(160, available) : MODEL_POPOVER_HEIGHT,
    );
    setPosition({
      left: Math.max(
        8,
        Math.min(box.right - width, window.innerWidth - width - 8),
      ),
      top: up ? Math.max(8, box.top - height - 6) : box.bottom + 6,
      width,
      height,
    });
  }, [modelOpen]);

  // Focus initial checked option when Model Popover opens or switches between Provider/Model views
  useLayoutEffect(() => {
    if (!modelOpen || !menu.current) return;
    if (document.activeElement === searchInput.current) return;
    const listRoot = menu.current.querySelector(".model-menu-options");
    const initialTarget =
      listRoot?.querySelector<HTMLButtonElement>('[aria-checked="true"]') ??
      listRoot?.querySelector<HTMLButtonElement>("button:not(:disabled)") ??
      menu.current;
    initialTarget?.focus({ preventScroll: true });
    if (initialTarget instanceof HTMLButtonElement) {
      initialTarget.scrollIntoView({ block: "nearest" });
    }
  }, [modelOpen, pickingProvider, Boolean(status), options.length]);

  // Effort Popover anchored 6px directly above the Effort button
  useLayoutEffect(() => {
    if (!effortOpen) return;
    const source = effortTrigger.current ?? trigger.current;
    if (!source) return;
    const box = source.getBoundingClientRect();
    const width = Math.min(EFFORT_POPOVER_WIDTH, window.innerWidth - 16);
    const estimatedHeight = Math.min(280, (levels.length + 1) * 32 + 44);
    const above = Math.max(0, box.top - 14);
    const below = Math.max(0, window.innerHeight - box.bottom - 14);
    const up = above >= estimatedHeight || above >= below;
    const maxHeight = Math.min(
      estimatedHeight,
      (up ? above : below) || estimatedHeight,
    );
    setEffortPosition({
      left: Math.max(
        8,
        Math.min(box.right - width, window.innerWidth - width - 8),
      ),
      top: up ? Math.max(8, box.top - maxHeight - 6) : box.bottom + 6,
      width,
      maxHeight,
    });
    const initialTarget =
      effortMenu.current?.querySelector<HTMLButtonElement>(
        '[aria-checked="true"]',
      ) ??
      effortMenu.current?.querySelector<HTMLButtonElement>(
        "button:not(:disabled)",
      ) ??
      effortMenu.current;
    initialTarget?.focus({ preventScroll: true });
  }, [effortOpen, levels.length]);

  useLayoutEffect(() => {
    const source = anchor();
    if (!submenuOpen || !source || !menu.current) return;
    const row = source.getBoundingClientRect();
    const parent = menu.current.getBoundingClientRect();
    const maxHeight = Math.min(
      (variantOptions?.length ?? 0) * 34 + 10,
      window.innerHeight - 16,
    );
    const width = 224;
    const gap = 6;
    setSubPosition({
      left: Math.max(
        8,
        Math.min(
          parent.left >= width + gap + 8
            ? parent.left - width - gap
            : parent.right + gap,
          window.innerWidth - width - 8,
        ),
      ),
      top: Math.max(
        8,
        Math.min(row.bottom - maxHeight, window.innerHeight - maxHeight - 8),
      ),
      maxHeight,
    });
    if (focusSubmenu.current) {
      focusSubmenuItem();
      focusSubmenu.current = false;
    }
  }, [submenuTarget, submenuOpen, position]);

  useEffect(() => {
    if (!activeMenu) return;
    const outside = (e: PointerEvent) => {
      if (
        ![
          trigger.current,
          effortTrigger.current,
          menu.current,
          submenu.current,
          effortMenu.current,
        ].some((el) => el?.contains(e.target as Node))
      ) {
        close(false);
      }
    };
    const resize = () => close();
    const key = (e: KeyboardEvent) => {
      if (e.isComposing) return;
      const activeEl = document.activeElement as HTMLElement | null;
      const inSearch = activeEl === searchInput.current;
      if (
        inSearch &&
        [" ", "Home", "End", "ArrowLeft", "ArrowRight"].includes(e.key)
      ) {
        return;
      }
      if (
        ![
          "ArrowDown",
          "ArrowUp",
          "ArrowLeft",
          "ArrowRight",
          "Home",
          "End",
          "Escape",
          "Tab",
          "Enter",
          " ",
        ].includes(e.key)
      ) {
        return;
      }
      hideHint();
      e.stopImmediatePropagation();

      if (effortOpen) {
        if (e.key === "Tab") {
          close(false);
          return;
        }
        e.preventDefault();
        if (e.key === "Escape") {
          close();
          return;
        }
        if (e.key === "ArrowLeft" || e.key === "ArrowRight") return;
        const buttons = Array.from(
          effortMenu.current?.querySelectorAll<HTMLButtonElement>(
            "button[role='menuitemradio']:not(:disabled)",
          ) ?? [],
        );
        if (!buttons.length) return;
        const index = buttons.indexOf(activeEl as HTMLButtonElement);
        if (e.key === "Enter" || e.key === " ") {
          (buttons[index] ?? buttons[0])?.click();
          return;
        }
        const next =
          e.key === "Home"
            ? 0
            : e.key === "End"
              ? buttons.length - 1
              : index < 0
                ? 0
                : (index + (e.key === "ArrowDown" ? 1 : -1) + buttons.length) %
                  buttons.length;
        buttons[next]?.focus();
        buttons[next]?.scrollIntoView({ block: "nearest" });
        return;
      }

      const listOptions = Array.from(
        menu.current
          ?.querySelector(".model-menu-options")
          ?.querySelectorAll<HTMLButtonElement>(
            "button[role='menuitemradio']:not(:disabled)",
          ) ?? [],
      );
      const contextRadios = Array.from(
        menu.current
          ?.querySelector(".model-menu-context-bar")
          ?.querySelectorAll<HTMLButtonElement>(
            "button[role='radio']:not(:disabled)",
          ) ?? [],
      );
      const preferredListOption =
        listOptions.find((btn) => btn === activeEl) ??
        listOptions.find(
          (btn) => btn.getAttribute("aria-checked") === "true",
        ) ??
        listOptions[0];
      const preferredContextRadio =
        contextRadios.find((btn) => btn === activeEl) ??
        contextRadios.find(
          (btn) => btn.getAttribute("aria-checked") === "true",
        ) ??
        contextRadios[0];
      const inContextBar = Boolean(
        activeEl && contextRadios.includes(activeEl as HTMLButtonElement),
      );

      if (e.key === "Tab") {
        const zones: HTMLElement[] = [];
        if (providerTrigger.current && !providerTrigger.current.disabled) {
          zones.push(providerTrigger.current);
        }
        if (searchInput.current && !searchInput.current.disabled) {
          zones.push(searchInput.current);
        }
        if (preferredListOption) {
          zones.push(preferredListOption);
        }
        if (preferredContextRadio) {
          zones.push(preferredContextRadio);
        }
        if (!zones.length) {
          close(false);
          return;
        }
        e.preventDefault();
        showSubmenu(null);
        const currentZoneIdx = zones.findIndex(
          (zone) =>
            zone === activeEl ||
            (zone === preferredListOption &&
              (listOptions.includes(activeEl as HTMLButtonElement) ||
                Boolean(submenu.current?.contains(activeEl)))) ||
            (zone === preferredContextRadio && inContextBar),
        );
        const delta = e.shiftKey ? -1 : 1;
        const nextZoneIdx =
          currentZoneIdx < 0
            ? e.shiftKey
              ? zones.length - 1
              : 0
            : (currentZoneIdx + delta + zones.length) % zones.length;
        const target = zones[nextZoneIdx];
        target?.focus();
        if (target instanceof HTMLButtonElement) {
          target.scrollIntoView({ block: "nearest" });
        }
        return;
      }

      e.preventDefault();
      if (e.key === "Escape") {
        if (inSearch && searchQuery.length > 0) {
          setSearchQuery("");
          return;
        }
        if (submenuOpen) {
          anchor()?.focus();
          hideHint();
          showSubmenu(null);
          return;
        }
        if (pickingProvider) {
          setPickingProvider(false);
          setSearchQuery("");
          providerTrigger.current?.focus();
          return;
        }
        close();
        return;
      }

      if (inContextBar) {
        if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
          const currentIdx = Math.max(
            0,
            contextRadios.indexOf(activeEl as HTMLButtonElement),
          );
          const nextIdx =
            (currentIdx +
              (e.key === "ArrowRight" ? 1 : -1) +
              contextRadios.length) %
            contextRadios.length;
          const nextRadio = contextRadios[nextIdx];
          nextRadio?.focus();
          nextRadio?.click();
          return;
        }
        if (e.key === "Enter" || e.key === " ") {
          (activeEl as HTMLButtonElement).click();
          return;
        }
        if (e.key === "Home") {
          contextRadios[0]?.focus();
          contextRadios[0]?.click();
          return;
        }
        if (e.key === "End") {
          const last = contextRadios[contextRadios.length - 1];
          last?.focus();
          last?.click();
          return;
        }
      }

      if (e.key === "ArrowLeft") {
        if (submenuOpen) {
          anchor()?.focus();
          hideHint();
          showSubmenu(null);
        }
        return;
      }
      if (e.key === "ArrowRight") {
        const model = activeEl?.dataset.variantModel;
        if (model) showSubmenu(`model:${model}`, true);
        return;
      }

      const inSubmenu = submenu.current?.contains(activeEl);
      if (inSubmenu) {
        const subButtons = Array.from(
          submenu.current?.querySelectorAll<HTMLButtonElement>(
            "button[role='menuitemradio']:not(:disabled)",
          ) ?? [],
        );
        if (!subButtons.length) return;
        const index = subButtons.indexOf(activeEl as HTMLButtonElement);
        if (e.key === "Enter" || e.key === " ") {
          (subButtons[index] ?? subButtons[0])?.click();
          return;
        }
        const next =
          e.key === "Home"
            ? 0
            : e.key === "End"
              ? subButtons.length - 1
              : index < 0
                ? 0
                : (index +
                    (e.key === "ArrowDown" ? 1 : -1) +
                    subButtons.length) %
                  subButtons.length;
        subButtons[next]?.focus();
        subButtons[next]?.scrollIntoView({ block: "nearest" });
        return;
      }

      const verticalStops: HTMLButtonElement[] = [];
      if (providerTrigger.current && !providerTrigger.current.disabled) {
        verticalStops.push(providerTrigger.current);
      }
      verticalStops.push(...listOptions);
      if (preferredContextRadio) {
        verticalStops.push(preferredContextRadio);
      }
      if (!verticalStops.length) return;

      const index = verticalStops.indexOf(activeEl as HTMLButtonElement);
      if (e.key === "Enter" || e.key === " ") {
        if (providerTrigger.current && activeEl === providerTrigger.current) {
          providerTrigger.current.click();
          return;
        }
        const target =
          index >= 0
            ? verticalStops[index]
            : (preferredListOption ?? verticalStops[0]);
        target?.click();
        return;
      }

      const next =
        e.key === "Home"
          ? listOptions.length > 0
            ? verticalStops.indexOf(listOptions[0])
            : 0
          : e.key === "End"
            ? listOptions.length > 0
              ? verticalStops.indexOf(listOptions[listOptions.length - 1])
              : verticalStops.length - 1
            : index < 0
              ? e.key === "ArrowUp"
                ? verticalStops.length - 1
                : listOptions.length > 0
                  ? verticalStops.indexOf(listOptions[0])
                  : 0
              : (index +
                  (e.key === "ArrowDown" ? 1 : -1) +
                  verticalStops.length) %
                verticalStops.length;
      verticalStops[next]?.focus();
      verticalStops[next]?.scrollIntoView({ block: "nearest" });
      showSubmenu(null);
    };

    document.addEventListener("pointerdown", outside);
    window.addEventListener("keydown", key, true);
    window.addEventListener("resize", resize);
    window.addEventListener("blur", hideHint);
    return () => {
      document.removeEventListener("pointerdown", outside);
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("resize", resize);
      window.removeEventListener("blur", hideHint);
    };
  }, [
    activeMenu,
    effortOpen,
    submenuTarget,
    submenuOpen,
    pickingProvider,
    searchQuery,
    levels.length,
    options,
  ]);

  return (
    <>
      <button
        ref={trigger}
        type="button"
        className="select-trigger model-select-trigger"
        aria-label="Model"
        title={selectedTitle}
        aria-haspopup="menu"
        aria-expanded={modelOpen}
        aria-controls={modelOpen ? id : undefined}
        disabled={disabled}
        onClick={() => (modelOpen ? close() : openMenu("model"))}
        onKeyDown={(e) => {
          if (["ArrowDown", "ArrowUp"].includes(e.key)) {
            e.preventDefault();
            openMenu("model");
          }
        }}
      >
        <span>{selectedLabel}</span>
        <ChevronDown size={13.5} aria-hidden="true" />
      </button>

      {canChooseEffort && (
        <button
          ref={effortTrigger}
          type="button"
          className="select-trigger effort-select-trigger"
          aria-label="Reasoning effort"
          title={`思考强度: ${effortToken}`}
          aria-haspopup="menu"
          aria-expanded={effortOpen}
          aria-controls={effortOpen ? `${id}-effort` : undefined}
          disabled={disabled}
          onClick={() => (effortOpen ? close() : openMenu("effort", false))}
          onKeyDown={(e) => {
            if (["ArrowDown", "ArrowUp"].includes(e.key)) {
              e.preventDefault();
              openMenu("effort", false);
            }
          }}
        >
          <SlidersHorizontal size={13.5} aria-hidden="true" />
          <span className="effort-trigger-label">{effortToken}</span>
          <ChevronDown size={13.5} aria-hidden="true" />
        </button>
      )}

      {modelOpen &&
        createPortal(
          <>
            <div
              ref={menu}
              id={id}
              role="menu"
              tabIndex={-1}
              aria-label="Model"
              className="select-popover compact model-menu"
              style={position}
              onScrollCapture={hideHint}
            >
              {canSwitchProvider ? (
                <button
                  ref={providerTrigger}
                  type="button"
                  className="model-provider-trigger"
                  data-expanded={pickingProvider || undefined}
                  aria-expanded={pickingProvider}
                  aria-label="切换模型提供商"
                  onClick={() => {
                    hideHint();
                    showSubmenu(null);
                    setSearchQuery("");
                    setPickingProvider((prev) => !prev);
                  }}
                >
                  <span className="model-provider-trigger-main">
                    <Plug size={13.5} aria-hidden="true" />
                    <span>{providerLabel}</span>
                  </span>
                  <ChevronDown
                    size={13.5}
                    className="model-provider-chevron"
                    aria-hidden="true"
                  />
                </button>
              ) : (
                <div
                  className="select-menu-title model-provider-static"
                  role="presentation"
                >
                  {providerLabel}
                </div>
              )}

              <div className="model-menu-divider" role="separator" />

              {(!status || pickingProvider) && (
                <label className="model-menu-search">
                  <Search size={13} aria-hidden="true" />
                  <input
                    ref={searchInput}
                    type="text"
                    value={searchQuery}
                    spellCheck={false}
                    autoComplete="off"
                    autoCorrect="off"
                    autoCapitalize="off"
                    aria-label={pickingProvider ? "搜索提供商" : "搜索模型"}
                    placeholder={pickingProvider ? "搜索提供商…" : "搜索模型…"}
                    onChange={(e) => {
                      hideHint();
                      showSubmenu(null);
                      setSearchQuery(e.target.value);
                    }}
                  />
                </label>
              )}

              <div className="model-menu-options" role="presentation">
                {pickingProvider && canSwitchProvider ? (
                  filteredProviders.length > 0 ? (
                    filteredProviders.map((provider) => {
                      const isChecked = provider.value === providerValue;
                      return (
                        <button
                          key={provider.value}
                          type="button"
                          role="menuitemradio"
                          aria-checked={isChecked}
                          tabIndex={-1}
                          onMouseEnter={(e) =>
                            e.currentTarget.focus({ preventScroll: true })
                          }
                          onClick={() => {
                            hideHint();
                            onProviderChange?.(provider.value);
                            setPickingProvider(false);
                            setSearchQuery("");
                          }}
                        >
                          <span className="model-option-name">
                            {provider.label}
                          </span>
                          {isChecked && (
                            <Check
                              size={14}
                              className="model-option-check"
                              aria-hidden="true"
                            />
                          )}
                        </button>
                      );
                    })
                  ) : (
                    <div className="model-menu-status" role="status">
                      没有匹配的提供商
                    </div>
                  )
                ) : (
                  <>
                    {statusMessage && (
                      <div className="model-menu-status" role="status">
                        {statusMessage}
                      </div>
                    )}
                    {!status &&
                      visibleOptions.length > 0 &&
                      filteredModels.length === 0 && (
                        <div className="model-menu-status" role="status">
                          没有匹配的模型
                        </div>
                      )}
                    {filteredModels.map((o) => {
                      const tier1M = find1MVariant(o.variants);
                      const hasModeSubmenu = Boolean(
                        o.variants?.length && !tier1M,
                      );
                      const isChecked =
                        o.value === value ||
                        Boolean(o.variants?.some((v) => v.value === value));
                      return (
                        <button
                          key={o.value}
                          type="button"
                          role="menuitemradio"
                          data-variant-model={
                            hasModeSubmenu ? o.value : undefined
                          }
                          aria-haspopup={hasModeSubmenu ? "menu" : undefined}
                          aria-expanded={
                            hasModeSubmenu
                              ? submenuTarget === `model:${o.value}`
                              : undefined
                          }
                          aria-controls={
                            hasModeSubmenu &&
                            submenuTarget === `model:${o.value}`
                              ? `${id}-variants`
                              : undefined
                          }
                          aria-checked={isChecked}
                          aria-describedby={
                            hint?.option === o ? `${id}-details` : undefined
                          }
                          tabIndex={-1}
                          onFocus={(e) => showHint(e.currentTarget, o)}
                          onBlur={hideHint}
                          onMouseLeave={hideHint}
                          onMouseEnter={(e) => {
                            showSubmenu(
                              hasModeSubmenu ? `model:${o.value}` : null,
                            );
                            e.currentTarget.focus({ preventScroll: true });
                            showHint(e.currentTarget, o);
                          }}
                          onClick={() => {
                            hideHint();
                            if (hasModeSubmenu) {
                              showSubmenu(`model:${o.value}`, true);
                            } else {
                              const nextValue =
                                currentIs1M && tier1M ? tier1M.value : o.value;
                              onChange(nextValue);
                              close();
                            }
                          }}
                        >
                          <span className="model-option-name">{o.label}</span>
                          {o.description && (
                            <span className="model-option-alias">
                              {o.description}
                            </span>
                          )}
                          {isChecked && (
                            <Check
                              size={14}
                              className="model-option-check"
                              aria-hidden="true"
                            />
                          )}
                          {hasModeSubmenu && (
                            <ChevronRight
                              size={14}
                              className="model-option-chevron"
                              aria-hidden="true"
                            />
                          )}
                        </button>
                      );
                    })}
                  </>
                )}
              </div>

              {!pickingProvider && hasAny1MOption && (
                <>
                  <div className="model-menu-divider" role="separator" />
                  <div className="model-menu-context-bar">
                    <span className="model-menu-context-label">上下文</span>
                    <Segmented
                      label="上下文窗口"
                      value={currentIs1M && selected1MVariant ? "1m" : "200k"}
                      options={[
                        { value: "200k", label: "200K" },
                        {
                          value: "1m",
                          label: "1M",
                          disabled: Boolean(status) || !selected1MVariant,
                        },
                      ]}
                      onChange={(tier) => {
                        if (!selectedBaseOption) return;
                        if (tier === "1m" && selected1MVariant) {
                          onChange(selected1MVariant.value);
                        } else if (tier === "200k") {
                          onChange(selectedBaseOption.value);
                        }
                      }}
                    />
                  </div>
                </>
              )}
            </div>

            {submenuOpen && (
              <div
                ref={submenu}
                id={`${id}-variants`}
                role="menu"
                aria-label="Model mode"
                className="select-popover compact model-effort-menu"
                style={{ ...subPosition, width: 224 }}
                onScrollCapture={hideHint}
              >
                {variantOptions?.map((variant) => {
                  const isVariantChecked = variant.value === value;
                  return (
                    <button
                      key={variant.value}
                      type="button"
                      role="menuitemradio"
                      aria-checked={isVariantChecked}
                      tabIndex={-1}
                      aria-label={[variant.label, variant.description]
                        .filter(Boolean)
                        .join(" ")}
                      aria-describedby={
                        hint?.option === variant ? `${id}-details` : undefined
                      }
                      onFocus={(e) =>
                        showHint(
                          e.currentTarget,
                          variant,
                          variantLabel(variant),
                        )
                      }
                      onBlur={hideHint}
                      onMouseLeave={hideHint}
                      onMouseEnter={(e) => {
                        e.currentTarget.focus({ preventScroll: true });
                        showHint(
                          e.currentTarget,
                          variant,
                          variantLabel(variant),
                        );
                      }}
                      onClick={() => {
                        onChange(variant.value);
                        close();
                      }}
                    >
                      <span className="model-option-name">{variant.label}</span>
                      {variant.description && (
                        <span className="model-effort-value">
                          {variant.description}
                        </span>
                      )}
                      {isVariantChecked && (
                        <Check
                          size={14}
                          className="model-option-check"
                          aria-hidden="true"
                        />
                      )}
                    </button>
                  );
                })}
              </div>
            )}

            {hint && !pickingProvider && (
              <div
                ref={hintCard}
                id={`${id}-details`}
                role="tooltip"
                className="model-details-tooltip"
                style={hintPosition}
              >
                <div className="model-details-name">{hint.label}</div>
                {hint.option.value && hint.option.value !== hint.label && (
                  <div className="model-details-id">{hint.option.value}</div>
                )}
                <div className="model-details-context">
                  <span>支持的上下文：</span>
                  <span className="model-details-tiers">
                    {formatSupportedContexts(hint.option)}
                  </span>
                </div>
              </div>
            )}
          </>,
          document.body,
        )}

      {effortOpen &&
        canChooseEffort &&
        createPortal(
          <div
            ref={effortMenu}
            id={`${id}-effort`}
            role="menu"
            tabIndex={-1}
            aria-label="Reasoning effort"
            className="select-popover compact model-effort-popover"
            style={effortPosition}
          >
            <div
              className="select-menu-title model-provider-static"
              role="presentation"
            >
              思考强度
            </div>
            <div className="model-menu-divider" role="separator" />
            <div className="model-effort-options" role="presentation">
              {([null, ...levels] as (Effort | null)[]).map((level) => {
                const isLevelChecked =
                  level === effort || (!effort && level === null);
                return (
                  <button
                    key={level ?? "auto"}
                    type="button"
                    role="menuitemradio"
                    aria-checked={isLevelChecked}
                    aria-label={level ?? "auto 跟随 Agent"}
                    tabIndex={-1}
                    onMouseEnter={(e) =>
                      e.currentTarget.focus({ preventScroll: true })
                    }
                    onClick={() => {
                      onEffortChange(level);
                      close();
                    }}
                  >
                    <span className="model-option-name">{level ?? "auto"}</span>
                    {level === null && (
                      <span className="model-option-alias">跟随 Agent</span>
                    )}
                    {isLevelChecked && (
                      <Check
                        size={14}
                        className="model-option-check"
                        aria-hidden="true"
                      />
                    )}
                  </button>
                );
              })}
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
