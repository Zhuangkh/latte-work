import { PanelLeft } from "lucide-react";
import { IconButton } from "./ui";

function isVisibleSidebarButton(button: HTMLButtonElement): boolean {
  if (button.disabled) return false;
  let current: HTMLElement | null = button;
  while (current) {
    if (
      current.hidden ||
      current.hasAttribute("inert") ||
      (current as HTMLElement & { inert?: boolean }).inert === true ||
      current.getAttribute("aria-hidden") === "true"
    ) {
      return false;
    }
    const style = window.getComputedStyle(current);
    if (style.display === "none" || style.visibility === "hidden") {
      return false;
    }
    current = current.parentElement;
  }
  return true;
}

export function findVisibleSidebarButton(
  selector: "[data-sidebar-trigger]" | "[data-sidebar-toggle]",
): HTMLButtonElement | null {
  return (
    Array.from(document.querySelectorAll<HTMLButtonElement>(selector)).find(
      isVisibleSidebarButton,
    ) ?? null
  );
}

/** Shared sidebar expand/collapse trigger pinned beside macOS traffic lights in both states. */
export function SidebarToggle({
  open = false,
  toggle,
}: {
  open?: boolean;
  toggle: () => void;
}) {
  const label = open ? "收起侧栏" : "展开侧栏";
  return (
    <IconButton
      size="sm"
      className="panel-toggle"
      data-sidebar-toggle={open ? "" : undefined}
      data-sidebar-trigger={!open ? "" : undefined}
      title={label}
      label={label}
      aria-expanded={open}
      aria-controls="project-sidebar"
      onClick={() => {
        const hadFocus =
          document.activeElement instanceof HTMLElement &&
          (document.activeElement.hasAttribute("data-sidebar-toggle") ||
            document.activeElement.hasAttribute("data-sidebar-trigger"));
        toggle();
        if (hadFocus) {
          requestAnimationFrame(() => {
            findVisibleSidebarButton(
              open ? "[data-sidebar-trigger]" : "[data-sidebar-toggle]",
            )?.focus();
          });
        }
      }}
    >
      <PanelLeft size={15.5} />
    </IconButton>
  );
}
