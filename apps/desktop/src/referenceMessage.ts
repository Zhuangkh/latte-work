import type { ComposerReference } from "./pasteAttachments";
import { attachmentKind } from "./attachmentKinds";

export const referenceMarker =
  "\n\n引用（相对项目；绝对路径在当前主机，按现有权限读取）：\n";
export const legacyReferenceMarker =
  "\n\n文件引用（相对路径基于当前项目根目录；绝对路径位于当前执行主机。仅引用路径，按当前权限读取）：\n";

function trimPreservingInlineOffsets(
  text: string,
  references: ComposerReference[],
): { trimmed: string; adjustOffset: (rawOffset: number) => number } {
  const inlineOffsets = references
    .filter(
      (entry) =>
        !entry.attachmentKind &&
        typeof entry.inlineOffset === "number" &&
        Number.isFinite(entry.inlineOffset),
    )
    .map((entry) =>
      Math.max(0, Math.min(text.length, Math.trunc(entry.inlineOffset!))),
    );

  if (inlineOffsets.length === 0) {
    const leading = text.length - text.trimStart().length;
    const trimmed = text.trim();
    return {
      trimmed,
      adjustOffset: (rawOffset) =>
        Math.max(0, Math.min(trimmed.length, Math.trunc(rawOffset) - leading)),
    };
  }

  const minChip = Math.min(...inlineOffsets);
  const maxChip = Math.max(...inlineOffsets);
  let start = 0;
  while (start < text.length) {
    const ch = text[start];
    if (ch === " " || ch === "\t" || ch === "\r") {
      start++;
      continue;
    }
    if (ch === "\n" && start < minChip) {
      start++;
      continue;
    }
    break;
  }
  let end = text.length;
  while (end > start) {
    const ch = text[end - 1];
    if (ch === " " || ch === "\t" || ch === "\r") {
      end--;
      continue;
    }
    if (ch === "\n" && end > maxChip) {
      end--;
      continue;
    }
    break;
  }
  const sliced = text.slice(start, end);
  if (!sliced.trim()) {
    return {
      trimmed: "",
      adjustOffset: () => 0,
    };
  }
  return {
    trimmed: sliced,
    adjustOffset: (rawOffset) =>
      Math.max(0, Math.min(sliced.length, Math.trunc(rawOffset) - start)),
  };
}

/** The same bounded manifest is sent to the Agent and persisted with the request. */
export function referencePrompt(text: string, references: ComposerReference[]) {
  if (!references.length) return text.trim();
  const { trimmed, adjustOffset } = trimPreservingInlineOffsets(
    text,
    references,
  );
  const body = trimmed || "请查看所附文件。";
  return `${body}${referenceMarker}${JSON.stringify(
    references.map((entry) => {
      const inlineOffset =
        !entry.attachmentKind &&
        typeof entry.inlineOffset === "number" &&
        Number.isFinite(entry.inlineOffset)
          ? adjustOffset(entry.inlineOffset)
          : undefined;
      return {
        path: entry.path,
        type: entry.directory ? "directory" : "file",
        ...(entry.name !== entry.path.split("/").at(-1)
          ? { name: entry.name }
          : {}),
        ...(!entry.directory && referenceKind(entry) !== "file"
          ? { kind: referenceKind(entry) }
          : {}),
        ...(inlineOffset !== undefined ? { offset: inlineOffset } : {}),
      };
    }),
  )}`;
}

export function referenceKind(entry: ComposerReference) {
  return entry.attachmentKind ?? attachmentKind(entry.name, entry.mimeType);
}

/** Only hide a complete App manifest; malformed or arbitrary prose stays intact. */
export function referenceMessage(text: string): {
  text: string;
  references: ComposerReference[];
} {
  const marker = [referenceMarker, legacyReferenceMarker]
    .map((value) => ({ value, index: text.lastIndexOf(value) }))
    .sort((a, b) => b.index - a.index)[0];
  const original = { text, references: [] };
  if (marker.index < 0) return original;
  const raw = text.slice(marker.index + marker.value.length);
  if (raw.length > 128 * 1024) return original;
  try {
    const entries: unknown = JSON.parse(raw);
    if (!Array.isArray(entries) || !entries.length || entries.length > 20)
      return original;
    const bodyText = text.slice(0, marker.index);
    const references: ComposerReference[] = [];
    for (const entry of entries) {
      if (
        !entry ||
        typeof entry !== "object" ||
        Array.isArray(entry) ||
        Object.keys(entry).some(
          (key) =>
            !["path", "type", "name", "kind", "mime_type", "offset"].includes(
              key,
            ),
        ) ||
        typeof entry.path !== "string" ||
        !entry.path ||
        entry.path.length > 4096 ||
        entry.path.includes("\0") ||
        !["file", "directory"].includes(entry.type) ||
        (entry.kind !== undefined &&
          !["image", "video", "file", "text"].includes(entry.kind)) ||
        (entry.name !== undefined &&
          (typeof entry.name !== "string" ||
            !entry.name ||
            entry.name.length > 256)) ||
        (entry.mime_type !== undefined &&
          (typeof entry.mime_type !== "string" ||
            entry.mime_type.length > 128)) ||
        (entry.offset !== undefined &&
          (typeof entry.offset !== "number" ||
            !Number.isSafeInteger(entry.offset) ||
            entry.offset < 0 ||
            entry.offset > 131072))
      )
        return original;
      references.push({
        path: entry.path,
        name: entry.name ?? entry.path.split("/").at(-1) ?? entry.path,
        directory: entry.type === "directory",
        attachmentKind: entry.kind,
        mimeType: entry.mime_type,
        ...(entry.offset !== undefined
          ? { inlineOffset: Math.min(entry.offset, bodyText.length) }
          : {}),
      });
    }
    return { text: bodyText, references };
  } catch {
    return original;
  }
}
