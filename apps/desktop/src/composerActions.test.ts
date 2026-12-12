import { expect, it } from "vitest";
import {
  agentDisplayName,
  commandTitle,
  composerTrigger,
  recognizedComposerCommands,
} from "./composerActions";

it("uses Antigravity’s advertised slash commands", () => {
  expect(agentDisplayName("agy")).toBe("Antigravity CLI");
  const entries = recognizedComposerCommands(
    [{ name: "goal", description: "Set a goal", argument_hint: "objective" }],
    "agy",
    false,
    false,
  );
  expect(entries.get("goal")?.argumentHint).toBe("objective");
  expect(entries.has("compact")).toBe(false);
});
it.each(["", "前文 ", "前文   ", "前文\n", "前文\t", "前文　"])(
  "opens commands after the start or whitespace: %j",
  (prefix) => {
    for (const query of ["", "comp", "project:check", "压缩"]) {
      const text = `${prefix}/${query}`;
      expect(composerTrigger(text, text.length)).toEqual({
        kind: "commands",
        start: prefix.length,
        end: text.length,
        query,
      });
    }
  },
);
it.each([
  "前文/comp",
  "https://host/comp",
  "查看 https://host/comp",
  "src/comp",
  "前文 ./comp",
  "前文 /tmp/comp",
  "前文 //comp",
  "前文 /compact 参数",
])(
  "does not treat a path, URL or command arguments as a trigger: %s",
  (text) => {
    expect(composerTrigger(text, text.length)).toBeNull();
  },
);
const command = {
  name: "lark-calendar",
  description: "飞书日历：管理日历与会议",
  argument_hint: "",
};
it("prefers agent display metadata, then short skill titles and readable fallback names", () => {
  expect(commandTitle({ ...command, display_name: "日程助手" }, "claude")).toBe(
    "日程助手",
  );
  expect(commandTitle(command, "claude")).toBe("飞书日历");
  expect(commandTitle({ ...command, name: "compact" }, "claude")).toBe(
    "压缩上下文",
  );
  expect(
    commandTitle(
      {
        ...command,
        name: "compact",
        description: "Other agent's own description",
      },
      "another",
    ),
  ).toBe("Compact");
  expect(
    commandTitle(
      { ...command, description: "A long description without a short title" },
      "claude",
    ),
  ).toBe("Lark Calendar");
});
