import { forwardRef } from "react";

/** Keep accessible text stable while the dots and label share one visual cycle. */
export const WorkingStatus = forwardRef<
  HTMLDivElement,
  {
    label: string;
    animated: boolean;
  }
>(function WorkingStatus({ label, animated }, ref) {
  return (
    <div ref={ref} className="working" role="status" data-animated={animated}>
      <span className="working-dots" aria-hidden="true">
        <i />
        <i />
        <i />
      </span>
      <span className="working-label">{label.replace(/…$/, "")}</span>
    </div>
  );
});
