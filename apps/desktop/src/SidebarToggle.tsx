import { PanelLeft } from "lucide-react";
import type { SidebarPreview } from "./useSidebarPreview";
import { IconButton } from "./ui";

/** The collapsed trigger is shared by conversation and merged workspace headers. */
export function SidebarToggle({
  toggle,
  preview,
}: {
  toggle: () => void;
  preview?: SidebarPreview;
}) {
  const label = preview?.visible ? "固定侧栏" : "展开侧栏";
  return (
    <IconButton
      size="sm"
      active={Boolean(preview?.visible)}
      className="panel-toggle"
      data-sidebar-trigger
      title={label}
      label={label}
      aria-expanded={preview?.visible ?? false}
      aria-controls="project-sidebar"
      onClick={toggle}
      {...preview?.triggerProps}
    >
      <PanelLeft size={15.5} />
    </IconButton>
  );
}
