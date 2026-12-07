import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  Bell,
  CircleAlert,
  CircleHelp,
  CircleCheck,
  Info,
  X,
} from "lucide-react";
import { message } from "./api";
import {
  clearAllStatusNotices,
  dismissStatusNotice,
  useStatusSnapshot,
  type StatusNotice,
} from "./statusNotices";
import { Button, IconButton } from "./ui";

const icons = {
  error: CircleAlert,
  warning: CircleHelp,
  info: Info,
  success: CircleCheck,
};
const labels = {
  error: "错误",
  warning: "注意",
  info: "状态",
  success: "完成",
};

export function StatusCenter({
  onOpenChange,
}: {
  onOpenChange?: (open: boolean) => void;
} = {}) {
  const { notices, total } = useStatusSnapshot();
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [actionError, setActionError] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const popup = useRef<HTMLDivElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const actionsInFlight = useRef(new Set<string>());
  useEffect(() => {
    onOpenChange?.(open);
    return () => onOpenChange?.(false);
  }, [open, onOpenChange]);
  useEffect(() => {
    if (!open) return;
    closeButton.current?.focus();
    const outside = (event: PointerEvent) => {
      if (
        !popup.current?.contains(event.target as Node) &&
        !trigger.current?.contains(event.target as Node)
      )
        setOpen(false);
    };
    const keyboard = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopImmediatePropagation();
        setOpen(false);
        trigger.current?.focus();
      }
    };
    const resize = () => setOpen(false);
    const focusOutside = (event: FocusEvent) => {
      if (
        !popup.current?.contains(event.target as Node) &&
        !trigger.current?.contains(event.target as Node)
      )
        setOpen(false);
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("focusin", focusOutside);
    window.addEventListener("keydown", keyboard, true);
    window.addEventListener("resize", resize);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("focusin", focusOutside);
      window.removeEventListener("keydown", keyboard, true);
      window.removeEventListener("resize", resize);
    };
  }, [open]);
  async function act(notice: StatusNotice) {
    if (!notice.action || actionsInFlight.current.has(notice.id)) return;
    actionsInFlight.current.add(notice.id);
    setBusy(notice.id);
    setActionError("");
    try {
      await notice.action.run();
    } catch (cause) {
      setActionError(message(cause));
    } finally {
      actionsInFlight.current.delete(notice.id);
      setBusy(null);
    }
  }
  const rect = trigger.current?.getBoundingClientRect();
  return (
    <>
      <IconButton
        ref={trigger}
        size="sm"
        active={open}
        className="panel-toggle status-center-trigger"
        data-level={notices[0]?.level}
        label={total ? `状态提示（${total}）` : "状态提示"}
        aria-haspopup="dialog"
        aria-expanded={open}
        title={total ? `${total} 条状态提示` : "状态提示"}
        onClick={() => setOpen((value) => !value)}
      >
        <Bell size={15.5} />
        {total > 0 && (
          <span className="status-center-count" aria-hidden="true">
            {total > 99 ? "99+" : total}
          </span>
        )}
      </IconButton>
      <span className="visually-hidden" role="status" aria-live="polite">
        {total ? `有 ${total} 条状态提示` : "当前没有状态提示"}
      </span>
      {open &&
        rect &&
        createPortal(
          <div
            ref={popup}
            role="dialog"
            aria-label="状态提示"
            className="status-center-popover"
            style={{
              right: Math.min(
                Math.max(8, window.innerWidth - rect.right),
                Math.max(
                  8,
                  window.innerWidth - Math.min(360, window.innerWidth - 16) - 8,
                ),
              ),
              top: rect.bottom + 8,
              maxHeight: Math.max(0, window.innerHeight - rect.bottom - 24),
            }}
          >
            <header>
              <strong>状态提示</strong>
              <div className="status-center-header-actions">
                {total > 0 && (
                  <Button
                    variant="ghost"
                    size="xs"
                    className="status-center-clear-all"
                    onClick={() => {
                      setActionError("");
                      clearAllStatusNotices();
                      closeButton.current?.focus();
                    }}
                  >
                    全部清理
                  </Button>
                )}
                <IconButton
                  ref={closeButton}
                  size="xs"
                  label="关闭状态提示"
                  onClick={() => {
                    setOpen(false);
                    trigger.current?.focus();
                  }}
                >
                  <X size={14} />
                </IconButton>
              </div>
            </header>
            {total === 0 && (
              <p className="status-center-empty">当前没有状态提示</p>
            )}
            <ul>
              {notices.map((notice) => {
                const Icon = icons[notice.level];
                return (
                  <li key={notice.id} data-level={notice.level}>
                    <div className="status-center-title">
                      <Icon size={15} aria-label={labels[notice.level]} />
                      <strong>{notice.title}</strong>
                      <IconButton
                        size="xs"
                        className="status-center-dismiss"
                        label={`清除 ${notice.title}`}
                        title="清除此提示"
                        onClick={() => {
                          setActionError("");
                          dismissStatusNotice(notice.id);
                          closeButton.current?.focus();
                        }}
                      >
                        <X size={13} />
                      </IconButton>
                    </div>
                    <p>{notice.detail}</p>
                    {notice.action && (
                      <Button
                        variant="subtle"
                        size="xs"
                        disabled={!!busy || notice.pending}
                        onClick={() => void act(notice)}
                      >
                        {busy === notice.id || notice.pending
                          ? "处理中…"
                          : notice.action.label}
                      </Button>
                    )}
                  </li>
                );
              })}
            </ul>
            {total > notices.length && (
              <p className="status-center-empty">
                仅显示前 {notices.length} 条提示。
              </p>
            )}
            {actionError && (
              <p className="status-center-action-error" role="alert">
                {actionError}
              </p>
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
