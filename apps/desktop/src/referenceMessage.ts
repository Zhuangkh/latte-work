import type {
  ComposerReference,
  SessionReferenceMeta,
} from "./pasteAttachments";
import type { Status } from "./protocol";
import { attachmentKind, sessionReferencePath } from "./attachmentKinds";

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

function encodeSessionReferenceUri(s: SessionReferenceMeta): string {
  const params = new URLSearchParams();
  if (s.hostName) params.set("h", s.hostName.slice(0, 128));
  if (s.projectId) params.set("p", s.projectId.slice(0, 128));
  if (s.projectName) params.set("pn", s.projectName.slice(0, 256));
  if (s.projectPath) params.set("pp", s.projectPath.slice(0, 1024));
  if (s.status) params.set("st", s.status);
  params.set("cli", `latte-continue show ${s.hostId}/${s.sessionId}`);
  const qs = params.toString();
  return `${sessionReferencePath(s.hostId, s.sessionId)}${qs ? `?${qs}` : ""}`;
}

function nonEmptyStr(value: unknown, maxLen: number): string | undefined {
  return typeof value === "string" && value.length > 0 && value.length <= maxLen
    ? value
    : undefined;
}

function decodePart(raw: string | undefined): string {
  if (!raw) return "";
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

/** The same bounded manifest is sent to the Agent and persisted with the request. */
export function referencePrompt(text: string, references: ComposerReference[]) {
  if (!references.length) return text.trim();
  const { trimmed, adjustOffset } = trimPreservingInlineOffsets(
    text,
    references,
  );
  const hasFiles = references.some((entry) => !entry.sessionRef);
  const body =
    trimmed ||
    (hasFiles ? "请查看所附文件。" : "请结合所引用的对话上下文处理。");
  return `${body}${referenceMarker}${JSON.stringify(
    references.map((entry) => {
      const inlineOffset =
        !entry.attachmentKind &&
        typeof entry.inlineOffset === "number" &&
        Number.isFinite(entry.inlineOffset)
          ? adjustOffset(entry.inlineOffset)
          : undefined;
      if (entry.sessionRef) {
        // Use the v1-compatible `type: "file"` + `session://` URI envelope so
        // even unupgraded Continue clients hide the manifest and render a chip.
        return {
          path: encodeSessionReferenceUri(entry.sessionRef),
          type: "file",
          name: entry.name || "对话引用",
          ...(inlineOffset !== undefined ? { offset: inlineOffset } : {}),
        };
      }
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
    const validStatuses = new Set<Status>([
      "ready",
      "running",
      "waiting",
      "completed",
      "failed",
      "stopped",
      "unknown",
    ]);
    for (const entry of entries) {
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) {
        return original;
      }
      const record = entry as Record<string, unknown>;
      const offsetOk =
        record.offset === undefined ||
        (typeof record.offset === "number" &&
          Number.isSafeInteger(record.offset) &&
          record.offset >= 0 &&
          record.offset <= 131072);
      if (!offsetOk) return original;

      const isSessionEntry =
        record.type === "session" ||
        (typeof record.path === "string" &&
          record.path.startsWith("session://") &&
          record.type === "file");

      if (isSessionEntry) {
        const allowedKeys = new Set([
          "path",
          "type",
          "name",
          "host_id",
          "host_name",
          "project_id",
          "project_name",
          "project_path",
          "session_id",
          "status",
          "cli",
          "offset",
        ]);
        if (
          Object.keys(record).some((key) => !allowedKeys.has(key)) ||
          typeof record.path !== "string" ||
          !record.path.startsWith("session://") ||
          record.path.length > 4096 ||
          record.path.includes("\0")
        ) {
          return original;
        }
        const withoutScheme = record.path.slice("session://".length);
        const qIndex = withoutScheme.indexOf("?");
        const pathPart =
          qIndex >= 0 ? withoutScheme.slice(0, qIndex) : withoutScheme;
        const queryPart = qIndex >= 0 ? withoutScheme.slice(qIndex + 1) : "";
        const slashIdx = pathPart.indexOf("/");
        const pathHost =
          slashIdx >= 0 ? decodePart(pathPart.slice(0, slashIdx)) : "";
        const pathSession =
          slashIdx >= 0 ? decodePart(pathPart.slice(slashIdx + 1)) : "";
        const params = new URLSearchParams(queryPart);

        const hostId =
          nonEmptyStr(record.host_id, 128) ?? nonEmptyStr(pathHost, 128);
        const sessionId =
          nonEmptyStr(record.session_id, 128) ?? nonEmptyStr(pathSession, 128);
        const name = nonEmptyStr(record.name, 256);
        const rawStatus =
          nonEmptyStr(record.status, 32) ?? nonEmptyStr(params.get("st"), 32);
        if (
          !hostId ||
          !sessionId ||
          !name ||
          (record.status !== undefined &&
            (typeof record.status !== "string" ||
              !validStatuses.has(record.status as Status)))
        ) {
          return original;
        }
        const hostName =
          nonEmptyStr(record.host_name, 128) ??
          nonEmptyStr(params.get("h"), 128) ??
          (hostId === "local" ? "本机" : hostId);
        const projectId =
          nonEmptyStr(record.project_id, 128) ??
          nonEmptyStr(params.get("p"), 128) ??
          "";
        const projectName =
          nonEmptyStr(record.project_name, 256) ??
          nonEmptyStr(params.get("pn"), 256);
        const projectPath =
          nonEmptyStr(record.project_path, 4096) ??
          nonEmptyStr(params.get("pp"), 4096);
        const status =
          rawStatus && validStatuses.has(rawStatus as Status)
            ? (rawStatus as Status)
            : undefined;

        const sessionRef: SessionReferenceMeta = {
          hostId,
          hostName,
          projectId,
          sessionId,
          ...(projectName ? { projectName } : {}),
          ...(projectPath ? { projectPath } : {}),
          ...(status ? { status } : {}),
        };
        references.push({
          path: sessionReferencePath(sessionRef.hostId, sessionRef.sessionId),
          name,
          directory: false,
          sessionRef,
          ...(typeof record.offset === "number"
            ? { inlineOffset: Math.min(record.offset, bodyText.length) }
            : {}),
        });
        continue;
      }

      if (
        Object.keys(record).some(
          (key) =>
            !["path", "type", "name", "kind", "mime_type", "offset"].includes(
              key,
            ),
        ) ||
        typeof record.path !== "string" ||
        !record.path ||
        record.path.length > 4096 ||
        record.path.includes("\0") ||
        !["file", "directory"].includes(String(record.type)) ||
        (record.kind !== undefined &&
          !["image", "video", "file", "text"].includes(String(record.kind))) ||
        (record.name !== undefined &&
          (typeof record.name !== "string" ||
            !record.name ||
            record.name.length > 256)) ||
        (record.mime_type !== undefined &&
          (typeof record.mime_type !== "string" ||
            record.mime_type.length > 128))
      )
        return original;
      references.push({
        path: record.path,
        name:
          (record.name as string | undefined) ??
          record.path.split("/").at(-1) ??
          record.path,
        directory: record.type === "directory",
        attachmentKind: record.kind as ComposerReference["attachmentKind"],
        mimeType: record.mime_type as string | undefined,
        ...(typeof record.offset === "number"
          ? { inlineOffset: Math.min(record.offset, bodyText.length) }
          : {}),
      });
    }
    return { text: bodyText, references };
  } catch {
    return original;
  }
}
