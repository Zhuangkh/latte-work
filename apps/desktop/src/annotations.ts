import type { ComposerReference } from "./pasteAttachments";
import { referenceMessage } from "./referenceMessage";

export type ForwardedQuoteSource = "main" | "side";

export interface ForwardedQuoteManifest {
  count: number;
  placement: "leading" | "trailing";
}

export const forwardedQuoteMarker = "\n\n<!-- continue-quotes:v1 ";
const legacyForwardedQuoteMarker = "\n\n<!-- latte-work-quotes:v1 ";
const forwardedQuoteSuffix = " -->";

export interface Annotation {
  id: string;
  quote: string;
  comment: string;
  /** Offsets in the rendered message's textContent, never a fuzzy text match. */
  source: { message: number; start: number; end: number };
}

export const MAX_ANNOTATIONS = 20;
export const MAX_QUOTE = 8000;
export const MAX_COMMENT = 4000;
const MAX_MANIFEST = 96 * 1024;
export const annotationMarker = "\n\n会话注释（所选原文与用户评论）：\n";

function validAnnotation(value: unknown): value is Annotation {
  if (!value || typeof value !== "object") return false;
  const a = value as Annotation;
  return (
    Object.keys(a).every((key) =>
      ["id", "quote", "comment", "source"].includes(key),
    ) &&
    typeof a.id === "string" &&
    a.id.length > 0 &&
    a.id.length <= 128 &&
    typeof a.quote === "string" &&
    !!a.quote.trim() &&
    a.quote.length <= MAX_QUOTE &&
    typeof a.comment === "string" &&
    a.comment.length <= MAX_COMMENT &&
    !!a.source &&
    typeof a.source === "object" &&
    Object.keys(a.source).every((key) =>
      ["message", "start", "end"].includes(key),
    ) &&
    Number.isSafeInteger(a.source.message) &&
    a.source.message >= 0 &&
    Number.isSafeInteger(a.source.start) &&
    a.source.start >= 0 &&
    Number.isSafeInteger(a.source.end) &&
    a.source.end > a.source.start &&
    a.source.end - a.source.start === a.quote.length
  );
}

export function annotationError(entries: Annotation[]): string | null {
  if (entries.length > MAX_ANNOTATIONS)
    return `最多添加 ${MAX_ANNOTATIONS} 条注释`;
  if (!entries.every(validAnnotation))
    return "请选择有效原文，并缩短过长的原文或评论。";
  if (new Set(entries.map((entry) => entry.id)).size !== entries.length)
    return "注释标识重复，请重新添加。";
  if (
    new TextEncoder().encode(
      JSON.stringify({ version: 1, annotations: entries }),
    ).length > MAX_MANIFEST
  )
    return "注释总内容过长，请减少后再保存。";
  return null;
}

/** Travels through the existing durable Send/queue ledger on every Agent and host. */
export function annotationPrompt(text: string, entries: Annotation[]) {
  if (!entries.length) return text;
  const error = annotationError(entries);
  if (error) throw new Error(error);
  const cleaned = text.trim()
    ? text.replace(/^[ \t\r]+|[ \t\r]+$/g, "")
    : "请逐条回应以下注释。";
  return `${cleaned}${annotationMarker}${JSON.stringify({ version: 1, annotations: entries })}`;
}

/** Only collapse a complete, bounded, versioned manifest. Preserve unknown prose. */
export function annotationMessage(text: string): {
  text: string;
  annotations: Annotation[];
} {
  const original = { text, annotations: [] };
  const index = text.lastIndexOf(annotationMarker);
  if (index < 0) return original;
  const raw = text.slice(index + annotationMarker.length);
  if (
    raw.length > MAX_MANIFEST ||
    new TextEncoder().encode(raw).length > MAX_MANIFEST
  )
    return original;
  try {
    const value = JSON.parse(raw);
    if (
      !value ||
      value.version !== 1 ||
      Object.keys(value).some(
        (key) => !["version", "annotations"].includes(key),
      ) ||
      !Array.isArray(value.annotations) ||
      !value.annotations.length ||
      annotationError(value.annotations)
    )
      return original;
    return { text: text.slice(0, index), annotations: value.annotations };
  } catch {
    return original;
  }
}

function validForwardedQuoteManifest(
  value: unknown,
): value is ForwardedQuoteManifest {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const m = value as Record<string, unknown>;
  return (
    Object.keys(m).every((key) => ["count", "placement"].includes(key)) &&
    typeof m.count === "number" &&
    Number.isSafeInteger(m.count) &&
    m.count >= 1 &&
    m.count <= 20 &&
    (m.placement === "leading" || m.placement === "trailing")
  );
}

/** Attach explicit provenance metadata so only genuine cross-chat quotes collapse. */
export function forwardedQuotePrompt(
  text: string,
  manifest: ForwardedQuoteManifest,
): string {
  if (!validForwardedQuoteManifest(manifest)) return text;
  return `${text}${forwardedQuoteMarker}${JSON.stringify({
    count: manifest.count,
    placement: manifest.placement,
  })}${forwardedQuoteSuffix}`;
}

export function forwardedQuoteMessage(text: string): {
  text: string;
  manifest?: ForwardedQuoteManifest;
} {
  if (!text.endsWith(forwardedQuoteSuffix)) return { text };
  const currentIndex = text.lastIndexOf(forwardedQuoteMarker);
  const legacyIndex = text.lastIndexOf(legacyForwardedQuoteMarker);
  const [index, markerLength] =
    currentIndex >= legacyIndex
      ? [currentIndex, forwardedQuoteMarker.length]
      : [legacyIndex, legacyForwardedQuoteMarker.length];
  if (index < 0) return { text };
  const rawJson = text.slice(
    index + markerLength,
    text.length - forwardedQuoteSuffix.length,
  );
  if (rawJson.length > 256) return { text };
  try {
    const parsed: unknown = JSON.parse(rawJson);
    if (!validForwardedQuoteManifest(parsed)) return { text };
    return { text: text.slice(0, index), manifest: parsed };
  } catch {
    return { text };
  }
}

export function userMessageContent(text: string) {
  const content = referenceMessage(text);
  const annotated = annotationMessage(content.text);
  const quoteParsed = forwardedQuoteMessage(annotated.text);
  const strippedManifests =
    annotated.annotations.length > 0 || quoteParsed.manifest !== undefined;
  const references = strippedManifests
    ? content.references.map((entry) =>
        entry.inlineOffset !== undefined
          ? {
              ...entry,
              inlineOffset: Math.min(
                entry.inlineOffset,
                quoteParsed.text.length,
              ),
            }
          : entry,
      )
    : content.references;
  return {
    ...content,
    text: quoteParsed.text,
    annotations: annotated.annotations,
    references,
    ...(quoteParsed.manifest
      ? { forwardedQuoteManifest: quoteParsed.manifest }
      : {}),
  };
}

function parseQuoteParagraph(block: string): string | null {
  const lines = block.split("\n");
  if (!lines.length) return null;
  const unquoted: string[] = [];
  for (const line of lines) {
    const match = line.match(/^>(?: ?(.*))?$/);
    if (!match) return null;
    unquoted.push(match[1] ?? "");
  }
  const joined = unquoted.join("\n");
  return joined.trim() ? joined : null;
}

/**
 * Extracts cross-conversation `> ` quote blocks only when accompanied by an explicit
 * `forwardedQuoteMarker` manifest, adjusting inline `@` reference offsets while
 * leaving all user-authored Markdown blockquotes untouched.
 */
export function extractForwardedQuotes(
  text: string,
  references: ComposerReference[] = [],
  manifest?: ForwardedQuoteManifest,
): {
  text: string;
  quotes: string[];
  references: ComposerReference[];
} {
  if (!manifest || !validForwardedQuoteManifest(manifest)) {
    return { text, quotes: [], references };
  }

  const blocks: {
    raw: string;
    start: number;
    end: number;
    quote: string | null;
  }[] = [];
  let cursor = 0;
  const separator = /\n{2,}/g;
  for (let match = separator.exec(text); match; match = separator.exec(text)) {
    const raw = text.slice(cursor, match.index);
    blocks.push({
      raw,
      start: cursor,
      end: match.index,
      quote: parseQuoteParagraph(raw),
    });
    cursor = match.index + match[0].length;
  }
  const tail = text.slice(cursor);
  if (tail.length > 0 || blocks.length > 0) {
    blocks.push({
      raw: tail,
      start: cursor,
      end: text.length,
      quote: parseQuoteParagraph(tail),
    });
  }
  if (blocks.length < manifest.count) {
    return { text, quotes: [], references };
  }

  if (manifest.placement === "leading") {
    const targetBlocks = blocks.slice(0, manifest.count);
    if (targetBlocks.some((b) => b.quote === null)) {
      return { text, quotes: [], references };
    }
    const quotes = targetBlocks.map((b) => b.quote!);
    if (manifest.count < blocks.length) {
      const bodyStart = blocks[manifest.count].start;
      if (
        references.some(
          (ref) =>
            !ref.attachmentKind &&
            ref.inlineOffset !== undefined &&
            ref.inlineOffset < bodyStart,
        )
      ) {
        return { text, quotes: [], references };
      }
      const remaining = text.slice(bodyStart);
      return {
        text: remaining,
        quotes,
        references: references.map((ref) =>
          ref.inlineOffset !== undefined
            ? {
                ...ref,
                inlineOffset: Math.max(
                  0,
                  Math.min(remaining.length, ref.inlineOffset - bodyStart),
                ),
              }
            : ref,
        ),
      };
    }
    if (
      references.some(
        (ref) =>
          !ref.attachmentKind &&
          ref.inlineOffset !== undefined &&
          ref.inlineOffset < text.length,
      )
    ) {
      return { text, quotes: [], references };
    }
    return {
      text: "",
      quotes,
      references: references.map((ref) =>
        ref.inlineOffset !== undefined ? { ...ref, inlineOffset: 0 } : ref,
      ),
    };
  }

  if (blocks.length > manifest.count) {
    const trailingStart = blocks.length - manifest.count;
    const targetBlocks = blocks.slice(trailingStart);
    if (targetBlocks.some((b) => b.quote === null)) {
      return { text, quotes: [], references };
    }
    const quotes = targetBlocks.map((b) => b.quote!);
    const remaining = text.slice(0, blocks[trailingStart - 1].end);
    if (
      references.some(
        (ref) =>
          !ref.attachmentKind &&
          ref.inlineOffset !== undefined &&
          ref.inlineOffset > remaining.length,
      )
    ) {
      return { text, quotes: [], references };
    }
    return {
      text: remaining,
      quotes,
      references: references.map((ref) =>
        ref.inlineOffset !== undefined
          ? {
              ...ref,
              inlineOffset: Math.min(remaining.length, ref.inlineOffset),
            }
          : ref,
      ),
    };
  }

  return { text, quotes: [], references };
}

export function annotationRange(
  root: HTMLElement,
  entry: Annotation,
): Range | null {
  const { start, end } = entry.source;
  if (root.textContent?.slice(start, end) !== entry.quote) return null;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  let offset = 0;
  let started = false;
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const length = node.textContent?.length ?? 0;
    if (!started && start < offset + length) {
      range.setStart(node, start - offset);
      started = true;
    }
    if (started && end <= offset + length) {
      range.setEnd(node, end - offset);
      return range;
    }
    offset += length;
  }
  return null;
}

export function selectedAnnotation(
  root: HTMLElement,
  message: number,
): Annotation | null {
  const selection = window.getSelection();
  if (!selection || selection.rangeCount !== 1 || selection.isCollapsed)
    return null;
  const range = selection.getRangeAt(0);
  if (
    !root.contains(range.startContainer) ||
    !root.contains(range.endContainer)
  )
    return null;
  // Copy headings, diagram whiteboards, image controls and menus are UI, not reply text.
  if (
    Array.from(
      root.querySelectorAll(
        ".code-block-heading, .copy-action, .diagram-board-stage, .diagram-fallback-banner, img, [role=dialog], [aria-hidden=true]",
      ),
    ).some((node) => range.intersectsNode(node))
  )
    return null;
  const raw = range.toString();
  const quote = raw.trim();
  if (!quote || quote.length > MAX_QUOTE) return null;
  const before = range.cloneRange();
  before.selectNodeContents(root);
  before.setEnd(range.startContainer, range.startOffset);
  const start = before.toString().length + raw.length - raw.trimStart().length;
  return {
    id: crypto.randomUUID(),
    quote,
    comment: "",
    source: { message, start, end: start + quote.length },
  };
}
