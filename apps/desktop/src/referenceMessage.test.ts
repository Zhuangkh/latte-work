import { expect, it } from "vitest";
import type { ComposerReference } from "./pasteAttachments";
import {
  legacyReferenceMarker,
  referenceMarker,
  referencePrompt,
  referenceMessage,
} from "./referenceMessage";

const image = {
  name: "image.png",
  path: '/host/cache/uuid-image "新".png',
  directory: false,
  attachmentKind: "image" as const,
  mimeType: "image/png",
};
it("round-trips a compact manifest with host paths, directories, original upload names and escaped characters", () => {
  const references: ComposerReference[] = [
    image,
    { name: "src", path: "src", directory: true },
    { name: "code.ts", path: "src/code.ts", directory: false },
  ];
  const prompt = referencePrompt("  看看这些文件  ", references);
  expect(prompt.split("\n")).toHaveLength(4);
  expect(prompt).toContain("按现有权限读取");
  expect(prompt).not.toContain("mime_type");
  expect(prompt).not.toContain('"name":"code.ts"');
  const content = referenceMessage(prompt);
  expect(content.text).toBe("看看这些文件");
  expect(content.references).toMatchObject(
    references.map(({ mimeType, ...value }) => value),
  );
  expect(referencePrompt(" x ", [])).toBe("x");
});

it("recognizes legacy image messages and retains their path and MIME without exposing the metadata as prose", () => {
  const prompt = `之前的问题${legacyReferenceMarker}${JSON.stringify([{ name: "image.png", path: "/remote/image.png", type: "file", kind: "image", mime_type: "image/png" }], null, 2)}`;
  expect(referenceMessage(prompt)).toEqual({
    text: "之前的问题",
    references: [
      {
        name: "image.png",
        path: "/remote/image.png",
        directory: false,
        attachmentKind: "image",
        mimeType: "image/png",
      },
    ],
  });
  const compact = referencePrompt("之前的问题", [
    { ...image, path: "/remote/image.png" },
  ]);
  expect(compact.length).toBeLessThan(prompt.length * 0.6);
});

it.each([
  "not JSON",
  "[]",
  '[{"path":"/x","type":"other"}]',
  '[{"path":"","type":"file"}]',
  '[{"path":"/x","type":"file","extra":"important prose"}]',
  '[{"path":"/x","type":"file","offset":-1}]',
  '[{"path":"/x","type":"file","offset":1.5}]',
  JSON.stringify(Array(21).fill({ path: "/x", type: "file" })),
  '[{"path":"/x","type":"file"}]\n后面的真实内容',
])("keeps invalid, oversized or incomplete metadata visible: %s", (raw) => {
  const text = `这是一段普通文本${referenceMarker}${raw}`;
  expect(referenceMessage(text)).toEqual({ text, references: [] });
});

it("does not turn arbitrary prose or file URLs into attachments", () => {
  const text =
    '图片 /private/image.png\n[{"path":"/private/image.png","type":"file"}]';
  expect(referenceMessage(text)).toEqual({ text, references: [] });
});

it("preserves inline reference offsets across outer trimming and leading chip newlines", () => {
  const dirPrompt = referencePrompt(
    "\n现在需要对 gemini genai stream 协议的实现做一轮真实的测试。",
    [
      {
        name: "game-policy-bench",
        path: "game-policy-bench",
        directory: true,
        inlineOffset: 0,
      },
    ],
  );
  expect(referenceMessage(dirPrompt)).toEqual({
    text: "\n现在需要对 gemini genai stream 协议的实现做一轮真实的测试。",
    references: [
      {
        name: "game-policy-bench",
        path: "game-policy-bench",
        directory: true,
        inlineOffset: 0,
      },
    ],
  });

  const trimmedPrompt = referencePrompt("  1. 检查 ", [
    {
      name: "app.ts",
      path: "src/app.ts",
      directory: false,
      inlineOffset: 8,
    },
  ]);
  expect(referenceMessage(trimmedPrompt)).toEqual({
    text: "1. 检查",
    references: [
      {
        name: "app.ts",
        path: "src/app.ts",
        directory: false,
        inlineOffset: 5,
      },
    ],
  });
});

it("round-trips cross-host session references with CLI pointer and mixed file offsets", () => {
  const references: ComposerReference[] = [
    {
      name: "深度评审 dot-bench MR 1",
      path: "session://devbox/sess-42",
      directory: false,
      inlineOffset: 3,
      sessionRef: {
        hostId: "devbox",
        hostName: "devbox",
        projectId: "proj-bench",
        projectName: "dot-bench",
        projectPath: "/workspace/dot-bench",
        sessionId: "sess-42",
        status: "completed",
      },
    },
    {
      name: "README.md",
      path: "README.md",
      directory: false,
      inlineOffset: 8,
    },
  ];
  const prompt = referencePrompt("结合  对比一下 ", references);
  expect(prompt).toContain('"type":"file"');
  expect(prompt).toContain("session://devbox/sess-42?");
  expect(prompt).toContain("cli=latte-continue+show+devbox%2Fsess-42");
  expect(referenceMessage(prompt)).toEqual({
    text: "结合  对比一下",
    references: [
      {
        name: "深度评审 dot-bench MR 1",
        path: "session://devbox/sess-42",
        directory: false,
        inlineOffset: 3,
        sessionRef: {
          hostId: "devbox",
          hostName: "devbox",
          projectId: "proj-bench",
          projectName: "dot-bench",
          projectPath: "/workspace/dot-bench",
          sessionId: "sess-42",
          status: "completed",
        },
      },
      {
        name: "README.md",
        path: "README.md",
        directory: false,
        inlineOffset: 8,
      },
    ],
  });

  // Also preserves backward compatibility with explicit `type: "session"` manifests
  const explicitSessionManifest = `这会对话在做什么${referenceMarker}[{"path":"session://91015fb1-6189-4377-beb1-c0fc6f3d0cb4/67e42273-fa04-4f31-92a2-68f382289186","type":"session","name":"RA2 RTS 游戏Task","host_id":"91015fb1-6189-4377-beb1-c0fc6f3d0cb4","host_name":"Devbox","project_id":"8e3e613f-784b-4c07-a455-4ff809666c44","project_name":"Evaluation","project_path":"/data00/projects/evaluation","session_id":"67e42273-fa04-4f31-92a2-68f382289186","status":"running","cli":"latte-continue show 91015fb1-6189-4377-beb1-c0fc6f3d0cb4/67e42273-fa04-4f31-92a2-68f382289186","offset":0}]`;
  expect(referenceMessage(explicitSessionManifest)).toEqual({
    text: "这会对话在做什么",
    references: [
      {
        name: "RA2 RTS 游戏Task",
        path: "session://91015fb1-6189-4377-beb1-c0fc6f3d0cb4/67e42273-fa04-4f31-92a2-68f382289186",
        directory: false,
        inlineOffset: 0,
        sessionRef: {
          hostId: "91015fb1-6189-4377-beb1-c0fc6f3d0cb4",
          hostName: "Devbox",
          projectId: "8e3e613f-784b-4c07-a455-4ff809666c44",
          projectName: "Evaluation",
          projectPath: "/data00/projects/evaluation",
          sessionId: "67e42273-fa04-4f31-92a2-68f382289186",
          status: "running",
        },
      },
    ],
  });

  const sessionOnlyEmpty = referencePrompt("   ", [references[0]]);
  expect(referenceMessage(sessionOnlyEmpty).text).toBe(
    "请结合所引用的对话上下文处理。",
  );
});

it.each([
  '[{"path":"/not-session","type":"session","name":"a","host_id":"local","host_name":"本机","project_id":"p","session_id":"s"}]',
  '[{"path":"session://local/s","type":"session","name":"","host_id":"local","host_name":"本机","project_id":"p","session_id":"s"}]',
  '[{"path":"session://local/s","type":"session","name":"a","host_id":"local","host_name":"本机","project_id":"p","session_id":"s","status":"bogus"}]',
  '[{"path":"session://local/s","type":"session","name":"a","host_id":"local","host_name":"本机","project_id":"p","session_id":"s","extra":1}]',
])("rejects malformed session manifests as plain prose: %s", (raw) => {
  const text = `普通文本${referenceMarker}${raw}`;
  expect(referenceMessage(text)).toEqual({ text, references: [] });
});
