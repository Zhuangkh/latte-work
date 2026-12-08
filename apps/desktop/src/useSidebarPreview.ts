import { useRef } from "react";
import type { ComponentProps } from "react";

/** Hover-peek preview is disabled; sidebar visibility toggles solely on explicit click. */
export function useSidebarPreview({
  toggle,
}: {
  open: boolean;
  enabled: boolean;
  interactionLocked: boolean;
  toggle: () => void;
}) {
  const panel = useRef<HTMLElement>(null);
  const triggerProps: Pick<ComponentProps<"button">, "onClick"> = {
    onClick: toggle,
  };
  const panelProps: Partial<ComponentProps<"aside">> = {};
  return { visible: false, panel, pin: toggle, triggerProps, panelProps };
}

export type SidebarPreview = ReturnType<typeof useSidebarPreview>;
