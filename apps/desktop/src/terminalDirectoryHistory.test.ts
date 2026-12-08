// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import {
  clearTerminalDirectoryHistory,
  formatTerminalDirectorySubtitle,
  MAX_TERMINAL_RECENT_DIRS,
  normalizeTerminalPath,
  pathBasename,
  readTerminalRecentDirectories,
  recordTerminalDirectory,
  shellCdCommand,
  shellCdPreviousCommand,
} from "./terminalDirectoryHistory";

describe("terminalDirectoryHistory", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("retains up to 12 deduplicated MRU recent directories per host/project even alongside pinned anchors and supports clearing", () => {
    const root = "/work/evaluation";
    const agent = "/work/evaluation/.oh-my-code/worktree/repo/feat-a";

    recordTerminalDirectory("devbox", "proj-1", root);
    recordTerminalDirectory("devbox", "proj-1", agent);
    for (let i = 1; i <= 14; i++) {
      recordTerminalDirectory("devbox", "proj-1", `/work/custom-${i}/`);
    }
    // Re-visit custom-3 so it moves to the MRU front; also re-visit root/agent
    recordTerminalDirectory("devbox", "proj-1", `${root}/`);
    recordTerminalDirectory("devbox", "proj-1", `${agent}/`);
    recordTerminalDirectory("devbox", "proj-1", "/work/custom-3");

    // Isolate other projects
    recordTerminalDirectory("devbox", "proj-2", "/other/dir");

    const recents = readTerminalRecentDirectories("devbox", "proj-1", [
      root,
      agent,
    ]);
    expect(recents).toHaveLength(MAX_TERMINAL_RECENT_DIRS);
    expect(recents[0]).toBe("/work/custom-3");
    expect(recents).not.toContain(root);
    expect(recents).not.toContain(agent);
    // Oldest entries (custom-1, custom-2) were evicted beyond the 12-item MRU window
    expect(recents).not.toContain("/work/custom-1");
    expect(recents).not.toContain("/work/custom-2");

    clearTerminalDirectoryHistory("devbox", "proj-1");
    expect(readTerminalRecentDirectories("devbox", "proj-1")).toEqual([]);
    expect(readTerminalRecentDirectories("devbox", "proj-2")).toEqual([
      "/other/dir",
    ]);
  });

  it.each(["\x00", "\x03", "\r", "\n", "\x7f"])(
    "rejects control characters before trimming or recording paths (%j)",
    (control) => {
      for (const path of [
        control + "/dir",
        "/wo" + control + "rk",
        "C:\\dir" + control,
      ]) {
        expect(normalizeTerminalPath(path)).toBeNull();
        expect(recordTerminalDirectory("local", "project", path)).toBe(false);
      }
    },
  );

  it("uses the host syntax even when a path resembles the other platform", () => {
    expect(shellCdCommand("C:\\work", "posix")).toBe(
      "\x05\x15cd -- 'C:\\work'\r",
    );
    expect(shellCdCommand("/work", "windows")).toBe(
      "Set-Location -LiteralPath '/work'\r",
    );
  });

  it("escapes POSIX single quotes and clears half-typed prompt input before cd", () => {
    expect(shellCdCommand("/work/dir with 'quotes' and spaces/", "posix")).toBe(
      "\x05\x15cd -- '/work/dir with '\\''quotes'\\'' and spaces'\r",
    );
    expect(shellCdPreviousCommand()).toBe("\x05\x15cd -\r");
    expect(
      formatTerminalDirectorySubtitle(
        "/work/evaluation",
        "/work/evaluation/benchmarks/game-policy-bench",
      ),
    ).toBe("benchmarks/game-policy-bench");
  });

  it("normalizes, records, and formats Windows drive and verbatim paths", () => {
    const root = "C:\\Users\\dev\\project";
    const sub = "C:\\Users\\dev\\project\\packages\\app\\";
    expect(normalizeTerminalPath("\\\\?\\C:\\Users\\dev\\project\\")).toBe(
      root,
    );
    expect(normalizeTerminalPath("C:\\")).toBe("C:\\");
    expect(pathBasename("C:\\")).toBe("C:\\");
    expect(pathBasename(sub)).toBe("app");
    expect(formatTerminalDirectorySubtitle(root, sub)).toBe("packages/app");
    expect(recordTerminalDirectory("local", "win-proj", sub)).toBe(true);
    expect(readTerminalRecentDirectories("local", "win-proj", [root])).toEqual([
      "C:\\Users\\dev\\project\\packages\\app",
    ]);
    expect(shellCdCommand("C:\\Work\\dir 'a'\\", "windows")).toBe(
      "Set-Location -LiteralPath 'C:\\Work\\dir ''a'''\r",
    );
  });
});
