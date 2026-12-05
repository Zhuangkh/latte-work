import { useEffect, useId, useRef, useState } from "react";
import { message } from "./api";
import { Button, Dialog, Field, NoticeBanner, TextInput } from "./ui";

export function SideChatRenameDialog({
  open,
  initialTitle,
  onSave,
  onClose,
}: {
  open: boolean;
  initialTitle: string;
  onSave: (title: string) => Promise<void>;
  onClose: () => void;
}) {
  const [title, setTitle] = useState(initialTitle);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const formId = useId();
  const inputId = useId();
  const opener = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (!open) return;
    opener.current = document.activeElement as HTMLElement | null;
    setTitle(initialTitle);
    setBusy(false);
    setError("");
    return () => {
      if (opener.current?.isConnected) opener.current.focus();
    };
  }, [open, initialTitle]);

  async function submit() {
    const trimmed = title.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    setError("");
    try {
      await onSave(trimmed);
      onClose();
    } catch (cause) {
      setError(message(cause));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={open}
      size="sm"
      ariaLabel="重命名侧边聊天"
      title="重命名侧边聊天"
      busy={busy}
      onClose={() => {
        if (!busy) onClose();
      }}
      footer={
        <>
          <Button
            variant="subtle"
            size="md"
            disabled={busy}
            onClick={() => {
              if (!busy) onClose();
            }}
          >
            取消
          </Button>
          <Button
            type="submit"
            form={formId}
            variant="primary"
            size="md"
            busy={busy}
            disabled={busy || !title.trim()}
          >
            {busy ? "保存中…" : "保存"}
          </Button>
        </>
      }
    >
      <form
        id={formId}
        onSubmit={(event) => {
          event.preventDefault();
          void submit();
        }}
        style={{
          display: "flex",
          flexDirection: "column",
          gap: "var(--space-3)",
        }}
      >
        <Field label="会话名称" htmlFor={inputId}>
          <TextInput
            id={inputId}
            autoFocus
            required
            maxLength={100}
            value={title}
            onChange={(event) => setTitle(event.target.value)}
            disabled={busy}
          />
        </Field>
        {error && <NoticeBanner tone="danger">{error}</NoticeBanner>}
      </form>
    </Dialog>
  );
}
