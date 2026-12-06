import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronRight, CircleAlert } from "lucide-react";
import { renderAnsiText, stripAnsi } from "./ansi";
import type { TurnUsage } from "./protocol";
import { Button } from "./ui";
import { parseTurnError } from "./turnError";

export interface TurnErrorRecoveryAction {
  label: string;
  disabled?: boolean;
  onClick: () => void;
}

export function TurnErrorRow({
  message,
  action,
  duration,
  stepCount,
  usage,
}: {
  message: string;
  action?: TurnErrorRecoveryAction;
  duration?: string;
  stepCount?: number;
  usage?: TurnUsage | null;
}) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  const cleanMessage = useMemo(() => stripAnsi(message), [message]);
  const parsed = useMemo(() => parseTurnError(cleanMessage), [cleanMessage]);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    };
  }, []);

  async function copyRaw() {
    try {
      await navigator.clipboard?.writeText(cleanMessage);
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => {
        setCopied(false);
        timerRef.current = null;
      }, 1600);
    } catch {
      // Ignore clipboard permission errors in restricted webviews.
    }
  }

  const tooltip = useMemo(() => {
    const parts = ["展开查看完整报错"];
    if (stepCount && stepCount > 0) parts.push(`共 ${stepCount} 步`);
    if (usage?.output_tokens != null && usage.output_tokens > 0) {
      parts.push(`输出 ${usage.output_tokens.toLocaleString("zh-CN")} tokens`);
    }
    return parts.join(" · ");
  }, [stepCount, usage]);

  return (
    <div className="turn-error-entry" data-open={open || undefined}>
      <div className="turn-error-bar">
        <button
          type="button"
          className="turn-error-toggle"
          title={tooltip}
          aria-expanded={open}
          onClick={() => setOpen((prev) => !prev)}
        >
          <CircleAlert
            size={14}
            className={`activity-icon activity-icon--${parsed.tone}`}
            aria-hidden="true"
          />
          <span className="turn-error-title">{parsed.title}</span>
          {parsed.detail && (
            <span className="turn-error-detail">· {parsed.detail}</span>
          )}
          {duration && (
            <>
              <span className="turn-process-sep" aria-hidden="true">
                ·
              </span>
              <span className="turn-error-meta">{duration}</span>
            </>
          )}
          {parsed.title !== "执行失败" && (
            <span
              className={`activity-status ${parsed.tone === "warning" ? "warning" : "failure"}`}
            >
              执行失败
            </span>
          )}
          <ChevronRight
            size={13}
            className="activity-chevron"
            aria-hidden="true"
          />
        </button>
        {action && (
          <Button
            size="xs"
            variant="subtle"
            className="turn-error-action"
            disabled={action.disabled}
            onClick={action.onClick}
          >
            {action.label}
          </Button>
        )}
      </div>
      {open && (
        <div className="activity-output">
          <div className="activity-well turn-error-well">
            <pre>{renderAnsiText(message)}</pre>
            <Button
              size="xs"
              variant="ghost"
              className="turn-error-copy"
              onClick={() => void copyRaw()}
            >
              {copied ? "已复制" : "复制"}
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
