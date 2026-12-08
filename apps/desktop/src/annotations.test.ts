// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import {
  annotationError,
  annotationMarker,
  annotationMessage,
  annotationPrompt,
  annotationRange,
  extractForwardedQuotes,
  forwardedQuotePrompt,
  selectedAnnotation,
  userMessageContent,
  type Annotation,
  MAX_QUOTE,
} from "./annotations";
import { referencePrompt } from "./referenceMessage";

const entry: Annotation = {
  id: "one",
  quote: "相同文字😀",
  comment: "请解释",
  source: { message: 3, start: 0, end: 6 },
};
const commentlessEntry: Annotation = {
  id: "two",
  quote: "仅标注原文",
  comment: "",
  source: { message: 3, start: 6, end: 11 },
};
afterEach(() => {
  window.getSelection()?.removeAllRanges();
  document.body.innerHTML = "";
});
it("round-trips annotations with optional comments and attachments while preserving the visible user message", () => {
  const refs = [{ name: "note.md", path: "note.md", directory: false }];
  const prompt = referencePrompt(
    annotationPrompt("请看这些问题", [entry, commentlessEntry]),
    refs,
  );
  expect(userMessageContent(prompt)).toEqual({
    text: "请看这些问题",
    annotations: [entry, commentlessEntry],
    references: refs.map((r) => ({
      ...r,
      attachmentKind: undefined,
      mimeType: undefined,
    })),
  });
  expect(annotationMessage(annotationPrompt("", [commentlessEntry])).text).toBe(
    "请逐条回应以下注释。",
  );
  expect(annotationError([commentlessEntry])).toBeNull();
  expect(annotationPrompt("ordinary", [])).toBe("ordinary");
});
it.each([
  "{broken",
  JSON.stringify({ version: 2, annotations: [entry] }),
  JSON.stringify({
    version: 1,
    annotations: [{ ...entry, source: { message: 3, start: 0, end: 5 } }],
  }),
  JSON.stringify({ version: 1, annotations: [entry, entry] }),
  JSON.stringify({
    version: 1,
    annotations: [{ ...entry, quote: "", comment: "" }],
  }),
  JSON.stringify({
    version: 1,
    annotations: [
      { ...entry, quote: "   ", source: { message: 3, start: 0, end: 3 } },
    ],
  }),
  JSON.stringify({ version: 1, annotations: [entry], extra: true }),
  JSON.stringify({
    version: 1,
    annotations: Array.from({ length: 21 }, (_, i) => ({
      ...entry,
      id: String(i),
    })),
  }),
  "x".repeat(128 * 1024 + 1),
])("preserves unknown or malformed manifests verbatim", (manifest) => {
  const text = "用户原文" + annotationMarker + manifest;
  expect(annotationMessage(text)).toEqual({ text, annotations: [] });
});
it("bounds individual and aggregate context before sending", () => {
  expect(annotationError([entry])).toBeNull();
  expect(() =>
    annotationPrompt("", [{ ...entry, comment: "x".repeat(4001) }]),
  ).toThrow();
  const large = {
    ...entry,
    quote: "q".repeat(MAX_QUOTE),
    comment: "c".repeat(4000),
    source: { message: 3, start: 0, end: MAX_QUOTE },
  };
  expect(
    annotationError(
      Array.from({ length: 20 }, (_, i) => ({ ...large, id: String(i) })),
    ),
  ).toContain("总内容过长");
});

it("counts multibyte context against the UTF-8 budget instead of character count", () => {
  const large = {
    ...entry,
    quote: "中".repeat(8000),
    comment: "评".repeat(4000),
    source: { message: 3, start: 0, end: 8000 },
  };
  expect(annotationError([large])).toBeNull();
  expect(
    annotationError(
      Array.from({ length: 3 }, (_, i) => ({ ...large, id: String(i) })),
    ),
  ).toContain("总内容过长");
});
it("captures across rich-text nodes, retaining the exact occurrence and Unicode offsets", () => {
  const root = document.createElement("div");
  root.innerHTML =
    "<p>相同文字😀</p><p>前缀<strong>相同</strong><code>文字😀</code> 后缀</p>";
  document.body.append(root);
  const range = document.createRange();
  range.setStart(root.querySelector("strong")!.firstChild!, 0);
  range.setEnd(root.querySelector("code")!.firstChild!, 4);
  window.getSelection()!.addRange(range);
  const selected = selectedAnnotation(root, 7)!;
  expect(selected.quote).toBe(entry.quote);
  expect(selected.source).toEqual({ message: 7, start: 8, end: 14 });
  const restored = annotationRange(root, selected)!;
  expect(restored.startContainer).toBe(
    root.querySelector("strong")!.firstChild,
  );
  expect(restored.toString()).toBe(entry.quote);
  root.querySelector("strong")!.textContent = "不同";
  expect(annotationRange(root, selected)).toBeNull();
});
it("rejects collapsed, cross-message, UI controls and oversized selections", () => {
  const root = document.createElement("div");
  root.innerHTML = '<p>hello</p><div class="code-block-heading">复制代码</div>';
  const other = document.createElement("p");
  other.textContent = "other";
  document.body.append(root, other);
  const selection = window.getSelection()!;
  expect(selectedAnnotation(root, 1)).toBeNull();
  const range = document.createRange();
  range.selectNodeContents(root);
  selection.addRange(range);
  expect(selectedAnnotation(root, 1)).toBeNull();
  range.setEnd(other.firstChild!, 3);
  expect(selectedAnnotation(root, 1)).toBeNull();
  root.textContent = "x".repeat(MAX_QUOTE + 1);
  selection.removeAllRanges();
  range.selectNodeContents(root);
  selection.addRange(range);
  expect(selectedAnnotation(root, 1)).toBeNull();
});

it("extracts multi-paragraph and multi-item cross-conversation quotes while realigning inline @ offsets and preserving standalone quotes", () => {
  const multiParagraphQuote = [
    "上轮的同一行冒号反例已修复；还剩 1 个 Must fix。",
    "",
    "上期：",
    "沿用 BOD-DISC-2026Q3-OK 发布。",
    "",
    "准入建议: Request changes，仅针对上述本地补丁。",
  ].join("\n");
  const serialized = forwardedQuotePrompt(
    `${multiParagraphQuote
      .split("\n")
      .map((line) => `> ${line}`)
      .join("\n")}\n\n继续修复`,
    { count: 1, placement: "leading" },
  );
  const parsedSingle = userMessageContent(serialized);
  expect(
    extractForwardedQuotes(
      parsedSingle.text,
      parsedSingle.references,
      parsedSingle.forwardedQuoteManifest,
    ),
  ).toEqual({
    text: "继续修复",
    quotes: [multiParagraphQuote],
    references: [],
  });

  // Multiple forwarded quotes + inline @file offset adjustment
  const multiPrompt = referencePrompt(
    forwardedQuotePrompt("> 第一段\n\n> 第二段\n\n请检查  逻辑", {
      count: 2,
      placement: "leading",
    }),
    [
      {
        name: "app.ts",
        path: "src/app.ts",
        directory: false,
        inlineOffset: "> 第一段\n\n> 第二段\n\n请检查 ".length,
      },
    ],
  );
  const parsedMulti = userMessageContent(multiPrompt);
  const withRefs = extractForwardedQuotes(
    parsedMulti.text,
    parsedMulti.references,
    parsedMulti.forwardedQuoteManifest,
  );
  expect(withRefs).toEqual({
    text: "请检查  逻辑",
    quotes: ["第一段", "第二段"],
    references: [
      {
        name: "app.ts",
        path: "src/app.ts",
        directory: false,
        inlineOffset: "请检查 ".length,
      },
    ],
  });

  // Leading /skill with trailing quote block
  const skillPrompt = userMessageContent(
    forwardedQuotePrompt("/review-code-changes 评审下\n\n> MR 编号与链接：!3", {
      count: 1,
      placement: "trailing",
    }),
  );
  expect(
    extractForwardedQuotes(
      skillPrompt.text,
      skillPrompt.references,
      skillPrompt.forwardedQuoteManifest,
    ),
  ).toEqual({
    text: "/review-code-changes 评审下",
    quotes: ["MR 编号与链接：!3"],
    references: [],
  });

  // User-typed Markdown blockquotes without a forwarded-quote manifest are NEVER misclassified as forwarded
  expect(
    extractForwardedQuotes("> 手写报错引用\n\n为什么这段日志会失败？"),
  ).toEqual({
    text: "> 手写报错引用\n\n为什么这段日志会失败？",
    quotes: [],
    references: [],
  });
  expect(
    extractForwardedQuotes("/review-code-changes 评审下\n\n> 用户手写补充引用"),
  ).toEqual({
    text: "/review-code-changes 评审下\n\n> 用户手写补充引用",
    quotes: [],
    references: [],
  });

  // Standalone or mid-message user-typed blockquotes stay untouched
  expect(extractForwardedQuotes("> 用户自己单独输入的引用")).toEqual({
    text: "> 用户自己单独输入的引用",
    quotes: [],
    references: [],
  });
  expect(extractForwardedQuotes("前文说明：\n\n> 中间引用段落")).toEqual({
    text: "前文说明：\n\n> 中间引用段落",
    quotes: [],
    references: [],
  });

  // User-authored blockquote containing an inline @file reference keeps prose and offsets untouched
  const inlineInsideQuote = [
    {
      name: "README.md",
      path: "README.md",
      directory: false,
      inlineOffset: "> 请核对 ".length,
    },
  ];
  expect(
    extractForwardedQuotes(
      "> 请核对  里的配置\n\n再补充说明",
      inlineInsideQuote,
    ),
  ).toEqual({
    text: "> 请核对  里的配置\n\n再补充说明",
    quotes: [],
    references: inlineInsideQuote,
  });

  // Historical messages persisted before the rename still parse as forwarded quotes
  const legacySerialized =
    '> 历史侧聊引用\n\n请基于旧版本记录继续\n\n<!-- latte-work-quotes:v1 {"count":1,"placement":"leading"} -->';
  const parsedLegacy = userMessageContent(legacySerialized);
  expect(
    extractForwardedQuotes(
      parsedLegacy.text,
      parsedLegacy.references,
      parsedLegacy.forwardedQuoteManifest,
    ),
  ).toEqual({
    text: "请基于旧版本记录继续",
    quotes: ["历史侧聊引用"],
    references: [],
  });
});
