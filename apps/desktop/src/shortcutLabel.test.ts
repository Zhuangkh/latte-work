import { expect, it } from "vitest";
import { shortcutLabel } from "./shortcutLabel";
it("uses local Windows key labels in settings, tooltips, and shortcut search", () => {
  expect(shortcutLabel("⌘ N · Command · ⌥ · Option", "Win32")).toBe(
    "Ctrl N · Ctrl · Alt · Alt",
  );
  expect(shortcutLabel("⌘ N · Command", "MacIntel")).toBe("⌘ N · Command");
});
