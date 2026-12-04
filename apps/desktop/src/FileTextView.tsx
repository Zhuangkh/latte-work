import { FileQuestion, FileWarning } from "lucide-react";
import { CodeView } from "./CodeView";
import { MessageContent } from "./MessageContent";
import { Button, EmptyState } from "./ui";

export function isMarkdownFile(path: string) {
  return /\.(md|markdown)$/i.test(path);
}

export function isRichPreviewFile(path: string) {
  return /\.(pdf|png|jpe?g|gif|webp|mp4|webm)$/i.test(path);
}

export function isMissingFileError(error: string) {
  return /(no such file or directory|cannot find the (?:file|path) specified|\bos error 2\b|文件不存在|路径不存在)/i.test(
    error,
  );
}

export function FilePreviewError({
  error,
  onRetry,
}: {
  error: string;
  onRetry: () => void;
}) {
  const cleaned = error.replace(/^Error:\s*/i, "").trim();
  const missing = isMissingFileError(cleaned);
  return (
    <div className="workspace-file-empty">
      <EmptyState
        icon={missing ? <FileQuestion size={22} /> : <FileWarning size={22} />}
        title={missing ? "文件在本地不存在" : "无法预览此文件"}
        description={
          missing
            ? "未在当前目录找到该文件，可能尚未创建、已被移动或已删除。"
            : cleaned || "请检查文件权限或类型后重试。"
        }
        action={
          <Button variant="subtle" size="xs" onClick={onRetry}>
            重试
          </Button>
        }
      />
    </div>
  );
}

export function FileTextView({
  content,
  wrap = false,
  markdown = false,
}: {
  content: string;
  wrap?: boolean;
  markdown?: boolean;
}) {
  return markdown ? (
    <div
      className="workspace-markdown-preview markdown"
      role="region"
      aria-label="Markdown 预览"
      tabIndex={0}
    >
      <MessageContent text={content} />
    </div>
  ) : (
    <CodeView content={content} wrap={wrap} />
  );
}
