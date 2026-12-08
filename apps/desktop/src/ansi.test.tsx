// @vitest-environment jsdom
import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  renderAnsiJson,
  renderAnsiOutput,
  renderAnsiText,
  stripAnsi,
} from "./ansi";

describe("ansi terminal sanitizer and SGR renderer", () => {
  it("returns plain strings untouched without extra wrapper nodes", () => {
    const plain = "Exit code 255\n---SOURCE---\nnormal output";
    expect(stripAnsi(plain)).toBe(plain);
    expect(renderAnsiText(plain)).toBe(plain);
  });

  it("renders SGR color and bold codes from CLI tools without leaking 0x1B tofu characters", () => {
    const raw =
      "\x1b[32;1mInfo:\x1b[0m Use TOS Bucket doas-user-binary for updates\n" +
      "\x1b[31mError:\x1b[m failed";
    expect(stripAnsi(raw)).toBe(
      "Info: Use TOS Bucket doas-user-binary for updates\nError: failed",
    );

    const { container } = render(<pre>{renderAnsiText(raw)}</pre>);
    expect(container.textContent).toBe(
      "Info: Use TOS Bucket doas-user-binary for updates\nError: failed",
    );
    expect(container.textContent).not.toContain("\x1b");

    const infoSpan = container.querySelector(".ansi-bold.ansi-fg-green");
    expect(infoSpan?.textContent).toBe("Info:");
    const errSpan = container.querySelector(".ansi-fg-red");
    expect(errSpan?.textContent).toBe("Error:");
  });

  it("strips non-SGR CSI cursor codes, OSC hyperlinks, extended 256/truecolor sequences, and stray ESC bytes", () => {
    const noisy =
      "\x1b[?25l\x1b]0;window-title\x07\x1b[38;5;208mWarn:\x1b[38;2;10;20;30m ok\x1b[2K\x1b[?25h\x1b";
    expect(stripAnsi(noisy)).toBe("Warn: ok");
    const { container } = render(<pre>{renderAnsiText(noisy)}</pre>);
    expect(container.textContent).toBe("Warn: ok");
  });

  it("renders ANSI sequences inside structured JSON outputs without leaking \\u001b escapes while preserving literal \\\\u001b text", () => {
    const structured = {
      stdout: '\x1b[32;1mInfo:\x1b[0m line1\n"quoted"',
      items: ["\x1b[31mError:\x1b[0m failed", "plain"],
      literalEscape: "\\u001b[31m",
      code: 255,
    };
    const { container } = render(<pre>{renderAnsiOutput(structured)}</pre>);
    const text = container.textContent ?? "";
    expect(text).not.toContain("\x1b");
    expect(text).toContain('"stdout": "Info: line1\\n\\"quoted\\""');
    expect(text).toContain('"Error: failed"');
    // A literal "\\u001b[31m" string (not an ESC byte) remains serialized as JSON "\\\\u001b[31m".
    expect(text).toContain('"literalEscape": "\\\\u001b[31m"');
    expect(
      container.querySelector(".ansi-bold.ansi-fg-green")?.textContent,
    ).toBe("Info:");
    expect(container.querySelector(".ansi-fg-red")?.textContent).toBe("Error:");

    // Plain JSON without control characters fast-paths to identical JSON.stringify output.
    const plainObj = { ok: true, count: 2 };
    expect(renderAnsiJson(plainObj)).toBe(JSON.stringify(plainObj, null, 2));
  });

  it("distinguishes normal (30-37) and bright (90-97) SGR foreground colors", () => {
    const sample =
      "\x1b[30mn0\x1b[31mn1\x1b[32mn2\x1b[33mn3\x1b[34mn4\x1b[35mn5\x1b[36mn6\x1b[37mn7" +
      "\x1b[90mb0\x1b[91mb1\x1b[92mb2\x1b[93mb3\x1b[94mb4\x1b[95mb5\x1b[96mb6\x1b[97mb7\x1b[0m";
    const { container } = render(<pre>{renderAnsiText(sample)}</pre>);
    const expected: Array<[string, string]> = [
      [".ansi-fg-black", "n0"],
      [".ansi-fg-red", "n1"],
      [".ansi-fg-green", "n2"],
      [".ansi-fg-yellow", "n3"],
      [".ansi-fg-blue", "n4"],
      [".ansi-fg-magenta", "n5"],
      [".ansi-fg-cyan", "n6"],
      [".ansi-fg-white", "n7"],
      [".ansi-fg-bright-black", "b0"],
      [".ansi-fg-bright-red", "b1"],
      [".ansi-fg-bright-green", "b2"],
      [".ansi-fg-bright-yellow", "b3"],
      [".ansi-fg-bright-blue", "b4"],
      [".ansi-fg-bright-magenta", "b5"],
      [".ansi-fg-bright-cyan", "b6"],
      [".ansi-fg-bright-white", "b7"],
    ];
    for (const [selector, text] of expected) {
      expect(container.querySelector(selector)?.textContent).toBe(text);
    }
  });
});
