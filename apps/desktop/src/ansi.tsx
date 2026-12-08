import type { ReactNode } from "react";
import type { JsonValue } from "./protocol";

// Matches C0 control chars except \t (0x09), \n (0x0A), and \r (0x0D), plus DEL (0x7F).
// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_TEST = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/;

// Matches OSC sequences (including truncated trailing OSC), CSI sequences, 2-byte ESC sequences, or stray control chars.
const ANSI_TOKEN_PATTERN =
  // eslint-disable-next-line no-control-regex
  /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\|$)|\x1b\[([0-?]*[ -/]*[@-~])|\x1b[@-Z\\-_]|[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;

type AnsiColor =
  | "black"
  | "red"
  | "green"
  | "yellow"
  | "blue"
  | "magenta"
  | "cyan"
  | "white"
  | "bright-black"
  | "bright-red"
  | "bright-green"
  | "bright-yellow"
  | "bright-blue"
  | "bright-magenta"
  | "bright-cyan"
  | "bright-white";

interface AnsiStyle {
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  fg: AnsiColor | null;
}

interface AnsiSegment {
  text: string;
  className: string;
}

const EMPTY_STYLE: AnsiStyle = {
  bold: false,
  dim: false,
  italic: false,
  underline: false,
  fg: null,
};

function styleClasses(style: AnsiStyle): string {
  const classes: string[] = [];
  if (style.bold) classes.push("ansi-bold");
  if (style.dim) classes.push("ansi-dim");
  if (style.italic) classes.push("ansi-italic");
  if (style.underline) classes.push("ansi-underline");
  if (style.fg) classes.push(`ansi-fg-${style.fg}`);
  return classes.join(" ");
}

function applySgrCodes(current: AnsiStyle, rawParams: string): AnsiStyle {
  if (!rawParams) return { ...EMPTY_STYLE };
  const parts = rawParams.split(";");
  const next: AnsiStyle = { ...current };

  for (let i = 0; i < parts.length; i++) {
    const raw = parts[i];
    const code = raw === "" ? 0 : Number.parseInt(raw, 10);
    if (!Number.isFinite(code)) continue;

    if (code === 0) {
      next.bold = false;
      next.dim = false;
      next.italic = false;
      next.underline = false;
      next.fg = null;
    } else if (code === 1) {
      next.bold = true;
    } else if (code === 2) {
      next.dim = true;
    } else if (code === 3) {
      next.italic = true;
    } else if (code === 4) {
      next.underline = true;
    } else if (code === 22) {
      next.bold = false;
      next.dim = false;
    } else if (code === 23) {
      next.italic = false;
    } else if (code === 24) {
      next.underline = false;
    } else if (code === 39) {
      next.fg = null;
    } else if (code === 30) {
      next.fg = "black";
    } else if (code === 31) {
      next.fg = "red";
    } else if (code === 32) {
      next.fg = "green";
    } else if (code === 33) {
      next.fg = "yellow";
    } else if (code === 34) {
      next.fg = "blue";
    } else if (code === 35) {
      next.fg = "magenta";
    } else if (code === 36) {
      next.fg = "cyan";
    } else if (code === 37) {
      next.fg = "white";
    } else if (code === 90) {
      next.fg = "bright-black";
    } else if (code === 91) {
      next.fg = "bright-red";
    } else if (code === 92) {
      next.fg = "bright-green";
    } else if (code === 93) {
      next.fg = "bright-yellow";
    } else if (code === 94) {
      next.fg = "bright-blue";
    } else if (code === 95) {
      next.fg = "bright-magenta";
    } else if (code === 96) {
      next.fg = "bright-cyan";
    } else if (code === 97) {
      next.fg = "bright-white";
    } else if (code === 38 || code === 48) {
      // Extended 256-color (38;5;n) or 24-bit truecolor (38;2;r;g;b): advance past args cleanly.
      const mode = Number.parseInt(parts[i + 1] ?? "", 10);
      if (mode === 5) {
        i += 2;
      } else if (mode === 2) {
        i += 4;
      }
      if (code === 38) next.fg = null;
    }
  }

  return next;
}

function parseAnsiSegments(text: string): AnsiSegment[] {
  const segments: AnsiSegment[] = [];
  let style: AnsiStyle = { ...EMPTY_STYLE };
  let lastIndex = 0;

  const pushSegment = (chunk: string) => {
    if (!chunk) return;
    const className = styleClasses(style);
    const prev = segments.at(-1);
    if (prev && prev.className === className) {
      prev.text += chunk;
    } else {
      segments.push({ text: chunk, className });
    }
  };

  ANSI_TOKEN_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = ANSI_TOKEN_PATTERN.exec(text)) !== null) {
    if (match.index > lastIndex) {
      pushSegment(text.slice(lastIndex, match.index));
    }
    const csiBody = match[1];
    if (csiBody !== undefined && csiBody.endsWith("m")) {
      const params = csiBody.slice(0, -1);
      if (/^[0-9;]*$/.test(params)) {
        style = applySgrCodes(style, params);
      }
    }
    lastIndex = ANSI_TOKEN_PATTERN.lastIndex;
  }

  if (lastIndex < text.length) {
    pushSegment(text.slice(lastIndex));
  }

  return segments;
}

function jsonContainsControlChars(value: JsonValue): boolean {
  if (typeof value === "string") return CONTROL_CHAR_TEST.test(value);
  if (Array.isArray(value)) return value.some(jsonContainsControlChars);
  if (value !== null && typeof value === "object") {
    return Object.entries(value).some(
      ([k, v]) =>
        v !== undefined &&
        (CONTROL_CHAR_TEST.test(k) || jsonContainsControlChars(v)),
    );
  }
  return false;
}

/** Strip all ANSI escape sequences and non-printable C0 control bytes (such as 0x1B ESC). */
export function stripAnsi(text: string): string {
  if (!CONTROL_CHAR_TEST.test(text)) return text;
  return text.replace(ANSI_TOKEN_PATTERN, "");
}

/**
 * Safely convert terminal SGR ANSI sequences into semantic spans while stripping
 * non-SGR control codes so raw 0x1B bytes never render as missing-glyph tofu boxes.
 */
export function renderAnsiText(text: string): ReactNode {
  if (!CONTROL_CHAR_TEST.test(text)) return text;
  const segments = parseAnsiSegments(text);
  if (segments.length === 0) return "";
  if (segments.length === 1 && !segments[0].className) return segments[0].text;
  return segments.map((seg, idx) =>
    seg.className ? (
      <span key={idx} className={seg.className}>
        {seg.text}
      </span>
    ) : (
      seg.text
    ),
  );
}

/**
 * Pretty-print a structured `JsonValue` (matching `JSON.stringify(value, null, 2)`)
 * while converting raw ANSI / C0 control sequences inside JSON strings BEFORE
 * serialization so `\x1b` never leaks onto screen as literal `\u001b[...` escapes.
 */
export function renderAnsiJson(value: JsonValue): ReactNode {
  if (!jsonContainsControlChars(value)) {
    return JSON.stringify(value, null, 2);
  }

  const out: ReactNode[] = [];
  let key = 0;

  const pushPlain = (str: string) => {
    if (!str) return;
    if (out.length > 0 && typeof out[out.length - 1] === "string") {
      out[out.length - 1] = (out[out.length - 1] as string) + str;
    } else {
      out.push(str);
    }
  };

  const emitJsonString = (raw: string) => {
    pushPlain('"');
    if (!CONTROL_CHAR_TEST.test(raw)) {
      pushPlain(JSON.stringify(raw).slice(1, -1));
    } else {
      for (const seg of parseAnsiSegments(raw)) {
        const escaped = JSON.stringify(seg.text).slice(1, -1);
        if (!escaped) continue;
        if (seg.className) {
          out.push(
            <span key={key++} className={seg.className}>
              {escaped}
            </span>,
          );
        } else {
          pushPlain(escaped);
        }
      }
    }
    pushPlain('"');
  };

  const emitValue = (val: JsonValue, depth: number) => {
    if (val === null || typeof val === "boolean") {
      pushPlain(String(val));
      return;
    }
    if (typeof val === "number") {
      pushPlain(Number.isFinite(val) ? String(val) : "null");
      return;
    }
    if (typeof val === "string") {
      emitJsonString(val);
      return;
    }
    if (Array.isArray(val)) {
      if (val.length === 0) {
        pushPlain("[]");
        return;
      }
      pushPlain("[\n");
      for (let i = 0; i < val.length; i++) {
        pushPlain("  ".repeat(depth + 1));
        emitValue(val[i] ?? null, depth + 1);
        if (i < val.length - 1) pushPlain(",");
        pushPlain("\n");
      }
      pushPlain(`${"  ".repeat(depth)}]`);
      return;
    }
    const entries = Object.entries(val).filter(
      (entry): entry is [string, JsonValue] => entry[1] !== undefined,
    );
    if (entries.length === 0) {
      pushPlain("{}");
      return;
    }
    pushPlain("{\n");
    for (let i = 0; i < entries.length; i++) {
      const [k, v] = entries[i];
      pushPlain("  ".repeat(depth + 1));
      emitJsonString(k);
      pushPlain(": ");
      emitValue(v, depth + 1);
      if (i < entries.length - 1) pushPlain(",");
      pushPlain("\n");
    }
    pushPlain(`${"  ".repeat(depth)}}`);
  };

  emitValue(value, 0);
  if (out.length === 1 && typeof out[0] === "string") return out[0];
  return out;
}

/** Render either plain-text or structured JSON tool output with ANSI SGR handling. */
export function renderAnsiOutput(value: JsonValue): ReactNode {
  return typeof value === "string"
    ? renderAnsiText(value)
    : renderAnsiJson(value);
}
